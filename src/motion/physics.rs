use glam::{Quat, Vec3};

use crate::{
    motion::colliders::{Collider, anchor_bone, closest},
    avatar::model::Model,
    avatar::skeleton::{Pose, Skeleton, World},
};

/// Most a joint may turn away from its base-pose direction, in degrees. `extreme_poses` tilts chains this far.
pub const CONE: f32 = 30.0;
const STEP: f32 = 1.0 / 60.0;
/// Most steps per frame; a longer stall is dropped rather than caught up.
const MAX_STEPS: u32 = 6;
/// A surface jump longer than this, in metres, carries the hair along instead of swinging it.
const TELEPORT: f32 = 0.3;
/// VRM 0.x tail length past a leaf joint, in metres.
const VIRTUAL_TAIL: f32 = 0.07;
/// A step that moves no tail further than this relative to its joint, in metres, counts as at rest. Above the
/// idle sway from breathing (about 0.7 mm per step), so idle frames stay at 30 per second.
const MOVING: f32 = 1e-3;

#[derive(Debug, Clone, Copy)]
enum Parent {
    /// A node the animation moves.
    Node(usize),
    /// Index into `Physics::joints`.
    Joint(usize),
}

#[derive(Clone)]
struct Joint {
    node: usize,
    /// The humanoid bone that carries its base into other stances: the one its chain hangs from, for a joint
    /// embedded in a limb (its tail inside a collider other than that bone's in the T-pose, as arm twist bones
    /// are). Free cloth has none and keeps hanging the way it does standing.
    anchor: Option<usize>,
    /// World rotation in the standing base pose, and the anchor's there.
    stand_base: Quat,
    stand_anchor: Quat,
    parent: Option<Parent>,
    /// Chain roots are pulled towards their base-pose world direction, other joints towards their rest relative
    /// to their parent.
    anchored: bool,
    /// From the parent joint, in the parent's world rotation (for `Parent::Joint`).
    offset: Vec3,
    /// Towards the tail, in the joint's own world rotation.
    axis: Vec3,
    length: f32,
    /// World rotation relative to the parent's in the base pose.
    rest_relative: Quat,
    /// World rotation in the base pose.
    base: Quat,
    stiffness: f32,
    drag: f32,
    radius: f32,
    gravity: Vec3,
    /// Indices into `Physics::colliders` this joint starts inside, so ignores: those on the bone its chain hangs
    /// from, and any its tail is inside in the T-pose (an arm twist bone's tail runs down the forearm).
    ignore: Vec<usize>,
    tail: Vec3,
    prev_tail: Vec3,
    position: Vec3,
    rotation: Quat,
}

/// VRM spring bones (the UniVRM 0.x algorithm) in view space that moves with her surface, with chain roots
/// anchored to the base pose, a cone limit and body colliders.
#[derive(Clone)]
pub struct Physics {
    joints: Vec<Joint>,
    colliders: Vec<Collider>,
    /// Unsimulated time, below one step.
    time: f32,
    /// How far her surface moved, in metres, since the last step.
    pending: Vec3,
    /// Furthest a tail moved in the last step.
    moved: f32,
    /// Most a joint may turn from its base direction, in radians.
    cone: f32,
}

impl Physics {
    pub fn new(model: &Model, sk: &Skeleton, base: &Pose, colliders: Vec<Collider>) -> Physics {
        let bw = sk.world(base);
        let t_pose = sk.world(&Pose::default());
        let t_ends: Vec<(Vec3, Vec3)> = colliders.iter().map(|c| c.ends(&t_pose)).collect();
        let mut joints: Vec<Joint> = Vec::new();
        for chain in &model.springs {
            let anchor = anchor_bone(sk, chain.joints[0].node);
            for (i, j) in chain.joints.iter().enumerate() {
                let parent_node = sk.parent(j.node);
                let parent = parent_node.map(|p| joints.iter().position(|x| x.node == p).map_or(Parent::Node(p), Parent::Joint));
                let tail_in = |w: &World| {
                    let p = w.position(j.node);
                    match chain.joints.get(i + 1) {
                        Some(next) => w.position(next.node),
                        None => p + parent_node.map_or(Vec3::NEG_Y, |q| (p - w.position(q)).normalize_or(Vec3::NEG_Y)) * VIRTUAL_TAIL,
                    }
                };
                let (p, tail, t_tail) = (bw.position(j.node), tail_in(&bw), tail_in(&t_pose));
                let ignore = (0..colliders.len())
                    .filter(|&c| {
                        let (a, b) = t_ends[c];
                        Some(colliders[c].node) == anchor || t_tail.distance(closest(a, b, t_tail)) < colliders[c].radius + j.radius
                    })
                    .collect::<Vec<usize>>();
                let embedded = ignore.iter().any(|&c| Some(colliders[c].node) != anchor);
                let anchor = anchor.filter(|_| embedded);
                let parent_rotation = parent_node.map_or(Quat::IDENTITY, |q| bw.rotations[q]);
                let base_rotation = bw.rotations[j.node];
                joints.push(Joint {
                    node: j.node,
                    anchor,
                    stand_base: base_rotation,
                    stand_anchor: anchor.map_or(Quat::IDENTITY, |a| bw.rotations[a]),
                    parent,
                    anchored: i == 0 || parent.is_none(),
                    offset: parent_node.map_or(Vec3::ZERO, |q| parent_rotation.inverse() * (p - bw.position(q))),
                    axis: base_rotation.inverse() * (tail - p).normalize_or(Vec3::NEG_Y),
                    length: tail.distance(p).max(1e-4),
                    rest_relative: parent_rotation.inverse() * base_rotation,
                    base: base_rotation,
                    stiffness: j.stiffness,
                    drag: j.drag,
                    radius: j.radius,
                    gravity: j.gravity,
                    ignore,
                    tail,
                    prev_tail: tail,
                    position: p,
                    rotation: base_rotation,
                });
            }
        }
        Physics { joints, colliders, time: 0.0, pending: Vec3::ZERO, moved: 0.0, cone: CONE.to_radians() }
    }

    /// Every joint's base-pose world rotation, which anchoring, the cone and `leaning` measure from.
    pub fn bases(&self) -> Vec<Quat> {
        self.joints.iter().map(|j| j.base).collect()
    }

    /// Replaces every joint's base-pose world rotation, keeping the tails where they are.
    pub fn rebase(&mut self, bases: &[Quat]) {
        for (j, &b) in self.joints.iter_mut().zip(bases) {
            j.base = b;
        }
    }

    /// The bases for a stance whose base pose has world `world`: the standing bases, carried along by their limb
    /// for joints embedded in one, then settled for 2 s against the colliders with no cone, so the skirt comes to
    /// rest over seated thighs and sleeves droop from raised arms.
    pub fn stance_bases(&self, world: &World) -> Vec<Quat> {
        let mut p = self.clone();
        let carried: Vec<Quat> = p
            .joints
            .iter()
            .map(|j| j.anchor.map_or(j.stand_base, |a| world.rotations[a] * j.stand_anchor.inverse() * j.stand_base))
            .collect();
        p.rebase(&carried);
        p.cone = std::f32::consts::PI;
        p.pre_roll(2.0, world);
        p.joints.iter().map(|j| j.rotation).collect()
    }

    /// Her surface moved by `d` metres in view space.
    pub fn shift(&mut self, d: Vec3) {
        self.pending += d;
    }

    /// Advances by `dt` seconds of frame time with the animated (unsimulated) pose's `world`.
    pub fn step(&mut self, dt: f32, world: &World) {
        if self.pending.length() > TELEPORT {
            self.pending = Vec3::ZERO;
        }
        self.time += dt;
        let due = (self.time / STEP) as u32;
        let n = due.min(MAX_STEPS);
        self.time = if due > MAX_STEPS { 0.0 } else { self.time - n as f32 * STEP };
        if n == 0 {
            return;
        }
        let shift = self.pending / n as f32;
        self.pending = Vec3::ZERO;
        for _ in 0..n {
            self.substep(world, shift);
        }
    }

    /// Settles from the current state for `seconds` with nothing moving.
    pub fn pre_roll(&mut self, seconds: f32, world: &World) {
        for _ in 0..(seconds / STEP) as u32 {
            self.substep(world, Vec3::ZERO);
        }
    }

    pub fn moving(&self) -> bool {
        self.moved > MOVING
    }

    /// World rotations that turn every joint as far towards `toward` as its cone allows, from its base-pose
    /// direction: the furthest the physics can carry each joint along that direction. `Vec3::ZERO` gives the base.
    pub fn leaning(&self, toward: Vec3) -> impl Iterator<Item = (usize, Quat)> + '_ {
        self.joints.iter().map(move |j| {
            let d = j.base * j.axis;
            let turn = d.cross(toward).try_normalize().map_or(Quat::IDENTITY, |axis| {
                Quat::from_axis_angle(axis, d.angle_between(toward).min(CONE.to_radians()))
            });
            (j.node, turn * j.base)
        })
    }

    /// Puts the simulated rotations into `pose`.
    pub fn apply(&self, pose: &mut Pose) {
        for j in &self.joints {
            pose.set_world(j.node, j.rotation);
        }
    }

    fn substep(&mut self, world: &World, shift: Vec3) {
        let ends: Vec<(Vec3, Vec3)> = self.colliders.iter().map(|c| c.ends(world)).collect();
        let cone = self.cone;
        self.moved = 0.0;
        for i in 0..self.joints.len() {
            let parent = self.joints[i].parent.map(|p| match p {
                Parent::Node(n) => (world.position(n), world.rotations[n]),
                Parent::Joint(k) => (self.joints[k].position, self.joints[k].rotation),
            });
            let j = &mut self.joints[i];
            let position = match (j.parent, parent) {
                (Some(Parent::Joint(_)), Some((pp, pr))) => pp + pr * j.offset,
                _ => world.position(j.node),
            };
            let rest = match parent {
                Some((_, pr)) if !j.anchored => pr * j.rest_relative,
                _ => j.base,
            };
            let rest_dir = rest * j.axis;
            let base_dir = j.base * j.axis;
            // Her surface moved, so in her space the tails move the other way.
            j.tail -= shift;
            j.prev_tail -= shift;

            let mut next =
                j.tail + (j.tail - j.prev_tail) * (1.0 - j.drag) + rest_dir * (j.stiffness * STEP) + j.gravity * STEP;
            next = position + (next - position).normalize_or(rest_dir) * j.length;
            for (ci, (c, &(a, b))) in self.colliders.iter().zip(&ends).enumerate() {
                if j.ignore.contains(&ci) {
                    continue;
                }
                let q = closest(a, b, next);
                let r = c.radius + j.radius;
                if next.distance_squared(q) < r * r {
                    next = q + (next - q).normalize_or(base_dir) * r;
                    next = position + (next - position).normalize_or(rest_dir) * j.length;
                }
            }
            let mut dir = (next - position) / j.length;
            if base_dir.angle_between(dir) > cone {
                let axis = base_dir.cross(dir).try_normalize().unwrap_or_else(|| base_dir.any_orthonormal_vector());
                dir = Quat::from_axis_angle(axis, cone) * base_dir;
                next = position + dir * j.length;
            }

            // Measured against the joint, so being carried along by her breathing doesn't count as moving.
            self.moved = self.moved.max((next - position).distance(j.tail - j.position));
            j.prev_tail = j.tail;
            j.tail = next;
            j.position = position;
            j.rotation = Quat::from_rotation_arc(rest_dir, dir) * rest;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{motion::animation::base_pose, motion::colliders, avatar::model::keqing};

    fn setup() -> (Model, Skeleton, Pose, Physics) {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let base = base_pose(&sk);
        let mut ph = Physics::new(&m, &sk, &base, colliders::build(&m, &sk, &base));
        ph.pre_roll(1.0, &sk.world(&base));
        (m, sk, base, ph)
    }

    fn tails(ph: &Physics) -> Vec<Vec3> {
        ph.joints.iter().map(|j| j.tail).collect()
    }

    fn assert_in_cones(ph: &Physics) {
        for j in &ph.joints {
            let angle = (j.base * j.axis).angle_between((j.tail - j.position) / j.length).to_degrees();
            assert!(angle <= CONE + 0.01, "joint {} at {angle}°", j.node);
        }
    }

    #[test]
    fn idle_sway_is_not_moving() {
        let (m, sk, base, mut ph) = setup();
        let stances = crate::motion::animation::Stances::build(&m, &sk, &base, &ph, crate::motion::clip::baked(&sk), 64);
        let a = crate::motion::animation::Animator::new(&sk, &stances, crate::motion::stance::Stance::Stand);
        // Ten seconds of breathing and sway at 60 frames per second: the hair sways, but idle frames suffice.
        for f in 0..600 {
            ph.step(STEP, &sk.world(&a.pose(&sk, f as f32 / 60.0)));
            assert!(f < 120 || !ph.moving(), "frame {f}: {}", ph.moved);
        }
    }

    #[test]
    fn rest_stays_still() {
        let (_, sk, base, mut ph) = setup();
        let world = sk.world(&base);
        let before = tails(&ph);
        for _ in 0..300 {
            ph.step(STEP, &world);
        }
        let drift = before.iter().zip(tails(&ph)).map(|(a, b)| a.distance(b)).fold(0.0, f32::max);
        assert!(drift < 1e-3, "{drift}");
        assert!(!ph.moving());
    }

    #[test]
    fn head_turn_keeps_hair_hanging_outside_colliders() {
        let (_, sk, base, mut ph) = setup();
        let mut pose = base.clone();
        pose.rotate(sk.bone("head").unwrap(), Quat::from_rotation_y(45f32.to_radians()));
        let world = sk.world(&pose);
        let mut swung = 0.0f32;
        let before = tails(&ph);
        for _ in 0..180 {
            ph.step(STEP, &world);
            swung = swung.max(before.iter().zip(tails(&ph)).map(|(a, b)| a.distance(b)).fold(0.0, f32::max));
            assert_in_cones(&ph);
        }
        assert!(swung > 0.005, "{swung}");
        let ends: Vec<_> = ph.colliders.iter().map(|c| c.ends(&world)).collect();
        for j in &ph.joints {
            for (ci, (c, &(a, b))) in ph.colliders.iter().zip(&ends).enumerate().filter(|(ci, _)| !j.ignore.contains(ci)) {
                let d = j.tail.distance(closest(a, b, j.tail));
                // Restoring the bone length after a push can leave a tail a little inside.
                assert!(d >= c.radius + j.radius - 2e-3, "joint {} tail {d} from collider {ci} {c:?}", j.node);
            }
        }
    }

    #[test]
    fn drag_swings_then_settles() {
        let (_, sk, base, mut ph) = setup();
        let world = sk.world(&base);
        let before = tails(&ph);
        let dt = 1.0 / 120.0;
        for _ in 0..120 {
            ph.shift(Vec3::new(2.0 * dt, 0.0, 0.0));
            ph.step(dt, &world);
        }
        let lag = before.iter().zip(tails(&ph)).map(|(a, b)| a.distance(b)).fold(0.0, f32::max);
        assert!(lag > 0.01, "{lag}");
        assert_in_cones(&ph);
        for _ in 0..360 {
            ph.step(dt, &world);
        }
        assert!(!ph.moving(), "{}", ph.moved);
    }

    #[test]
    fn sitting_skirt_rests_on_thighs() {
        let (_, sk, base, mut ph) = setup();
        let sit = crate::motion::stance::stance_pose(&sk, &base, crate::motion::stance::Stance::Sit);
        let world = sk.world(&sit);
        let bases = ph.stance_bases(&world);
        ph.rebase(&bases);
        for _ in 0..120 {
            ph.step(STEP, &world);
        }
        assert_in_cones(&ph);
        let thighs: Vec<usize> = ["leftUpperLeg", "rightUpperLeg"].iter().filter_map(|b| sk.bone(b)).collect();
        for j in &ph.joints {
            for (ci, c) in ph.colliders.iter().enumerate().filter(|(ci, c)| thighs.contains(&c.node) && !j.ignore.contains(ci)) {
                let (a, b) = c.ends(&world);
                let d = j.tail.distance(closest(a, b, j.tail));
                assert!(d >= c.radius + j.radius - 2e-3, "joint {} tail {d} inside collider {ci}", j.node);
            }
        }
        // Rebasing to the same bases changes nothing.
        let before = tails(&ph);
        ph.rebase(&bases);
        ph.step(STEP, &world);
        let drift = before.iter().zip(tails(&ph)).map(|(a, b)| a.distance(b)).fold(0.0, f32::max);
        assert!(drift < 1e-3, "{drift}");
    }

    #[test]
    fn teleport_stays_in_cones() {
        let (_, sk, base, mut ph) = setup();
        ph.shift(Vec3::new(1.0, 0.0, 0.0));
        ph.step(STEP, &sk.world(&base));
        assert_in_cones(&ph);
    }

    #[test]
    fn frame_rate_independent() {
        let (m, sk, base, slow) = setup();
        let mut pose = base.clone();
        pose.rotate(sk.bone("head").unwrap(), Quat::from_rotation_y(45f32.to_radians()));
        let world = sk.world(&pose);
        let mut fast = Physics::new(&m, &sk, &base, slow.colliders.clone());
        fast.pre_roll(1.0, &sk.world(&base));
        let mut slow = slow;
        for i in 0..240 {
            if i % 4 == 0 {
                slow.step(1.0 / 30.0, &world);
            }
            fast.step(1.0 / 120.0, &world);
        }
        let gap = tails(&slow).iter().zip(tails(&fast)).map(|(a, b)| a.distance(b)).fold(0.0, f32::max);
        assert!(gap < 0.01, "{gap}");
    }
}
