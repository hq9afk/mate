use glam::{Quat, Vec3};

use crate::{
    motion::colliders::{Collider, anchor_bone, closest, closest_between},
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
/// Gravity for joints whose file sets none (all of `keqing.vrm`'s), so a sleeve droops from a raised arm. In the
/// file's units (added per second like stiffness): equal to her stiffness of 1, cloth held level sags 45°, which
/// the cone stops at 30°. Calibration knob: raise it for heavier cloth.
const GRAVITY: Vec3 = Vec3::new(0.0, -1.0, 0.0);
/// Chains hanging from these bones follow them every step (sleeves); others keep their standing world direction.
const CARRIED_BY: [&str; 8] =
    ["leftShoulder", "leftUpperArm", "leftLowerArm", "leftHand", "rightShoulder", "rightUpperArm", "rightLowerArm", "rightHand"];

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
    /// The humanoid bone that carries its base every step: the one its chain hangs from, for a chain hanging from
    /// an arm (`CARRIED_BY`) or a joint embedded in a limb (its tail inside a collider other than that bone's in
    /// the T-pose, as arm twist bones are). Free cloth has none and keeps hanging the way it does standing.
    anchor: Option<usize>,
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
    /// World rotation in the base pose; relative to the anchor's world rotation for a joint with one.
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

impl Joint {
    /// World rotation of the base in `world`, carried by the anchor for a joint with one.
    fn base_in(&self, world: &World) -> Quat {
        self.anchor.map_or(self.base, |a| world.rotations[a] * self.base)
    }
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
        let carried: Vec<usize> = CARRIED_BY.iter().filter_map(|b| sk.bone(b)).collect();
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
                let anchor = anchor.filter(|a| embedded || carried.contains(a));
                let parent_rotation = parent_node.map_or(Quat::IDENTITY, |q| bw.rotations[q]);
                let base_rotation = bw.rotations[j.node];
                joints.push(Joint {
                    node: j.node,
                    anchor,
                    parent,
                    anchored: i == 0 || parent.is_none(),
                    offset: parent_node.map_or(Vec3::ZERO, |q| parent_rotation.inverse() * (p - bw.position(q))),
                    axis: base_rotation.inverse() * (tail - p).normalize_or(Vec3::NEG_Y),
                    length: tail.distance(p).max(1e-4),
                    rest_relative: parent_rotation.inverse() * base_rotation,
                    base: anchor.map_or(base_rotation, |a| bw.rotations[a].inverse() * base_rotation),
                    stiffness: j.stiffness,
                    drag: j.drag,
                    radius: j.radius,
                    gravity: if j.gravity == Vec3::ZERO && anchor.is_some() { GRAVITY } else { j.gravity },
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

    /// Every joint's base-pose rotation (`Joint::base`), which anchoring, the cone and `leaning` measure from.
    pub fn bases(&self) -> Vec<Quat> {
        self.joints.iter().map(|j| j.base).collect()
    }

    /// Replaces every joint's base-pose rotation, keeping the tails where they are.
    pub fn rebase(&mut self, bases: &[Quat]) {
        for (j, &b) in self.joints.iter_mut().zip(bases) {
            j.base = b;
        }
    }

    /// The bases for a stance whose base pose has world `world`: the standing bases (carried along by their arm
    /// for anchored joints), settled for 2 s against the colliders with no cone, so the skirt comes to rest over
    /// seated thighs and sleeves droop from raised arms.
    pub fn stance_bases(&self, world: &World) -> Vec<Quat> {
        let mut p = self.clone();
        p.cone = std::f32::consts::PI;
        p.pre_roll(2.0, world);
        p.joints.iter().map(|j| j.anchor.map_or(j.rotation, |a| world.rotations[a].inverse() * j.rotation)).collect()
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
    /// direction in `world` (the pose they go into, which carries anchored joints): the furthest the physics can
    /// carry each joint along that direction. `Vec3::ZERO` gives the base.
    pub fn leaning<'a>(&'a self, toward: Vec3, world: &'a World) -> impl Iterator<Item = (usize, Quat)> + 'a {
        self.joints.iter().map(move |j| {
            let base = j.base_in(world);
            let d = base * j.axis;
            let turn = d.cross(toward).try_normalize().map_or(Quat::IDENTITY, |axis| {
                Quat::from_axis_angle(axis, d.angle_between(toward).min(CONE.to_radians()))
            });
            (j.node, turn * base)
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
            let base = j.base_in(world);
            let rest = match parent {
                Some((_, pr)) if !j.anchored => pr * j.rest_relative,
                _ => base,
            };
            let rest_dir = rest * j.axis;
            let base_dir = base * j.axis;
            // Her surface moved, so in her space the tails move the other way.
            j.tail -= shift;
            j.prev_tail -= shift;

            let mut next =
                j.tail + (j.tail - j.prev_tail) * (1.0 - j.drag) + rest_dir * (j.stiffness * STEP) + j.gravity * STEP;
            next = position + (next - position).normalize_or(rest_dir) * j.length;
            let dir = (next - position) / j.length;
            if base_dir.angle_between(dir) > cone {
                let axis = base_dir.cross(dir).try_normalize().unwrap_or_else(|| base_dir.any_orthonormal_vector());
                next = position + Quat::from_axis_angle(axis, cone) * base_dir * j.length;
            }
            // After the cone, so a limb swinging into the hair pushes it past its cone rather than through. The whole
            // segment is tested, not just the tail, so a thigh can't pass between joint and tail; two passes, so a
            // push out of one collider into its neighbour is resolved.
            for _ in 0..2 {
                for (ci, (c, &(a, b))) in self.colliders.iter().zip(&ends).enumerate() {
                    if j.ignore.contains(&ci) {
                        continue;
                    }
                    if let Some((s, q, _)) = overlap(position, next, c.radius + j.radius, a, b) {
                        // Turn the segment about the joint so its nearest point clears the collider.
                        let pushed = q + (s - q).normalize_or(base_dir) * (c.radius + j.radius);
                        next = position + (pushed - position).normalize_or(rest_dir) * j.length;
                    }
                }
            }
            // Caught between two colliders (a skirt panel between the thighs), the pushes alternate every step:
            // stay put instead, unless that sinks deeper.
            let held = position + (j.tail - position).normalize_or(rest_dir) * j.length;
            let sink = |tail| sink(&self.colliders, &ends, &j.ignore, j.radius, position, tail);
            let sunk = sink(next);
            if sunk > 1e-3 && sink(held) < sunk {
                next = held;
            }
            let dir = (next - position) / j.length;

            // Measured against the joint, so being carried along by her breathing doesn't count as moving.
            self.moved = self.moved.max((next - position).distance(j.tail - j.position));
            j.prev_tail = j.tail;
            j.tail = next;
            j.position = position;
            j.rotation = Quat::from_rotation_arc(rest_dir, dir) * rest;
        }
    }
}

/// Where segment `position..tail` sinks into a capsule of hit radius `r` around `a..b`, if it does and turning the
/// segment about `position` can get it out: the segment's nearest point, the capsule axis's, and the depth.
/// Nearest at the joint, it tests the tail alone, as UniVRM does; a joint itself inside the capsule (a back
/// ornament on the spine as the chest bends over it) can't be helped and isn't reported.
fn overlap(position: Vec3, tail: Vec3, r: f32, a: Vec3, b: Vec3) -> Option<(Vec3, Vec3, f32)> {
    if position.distance_squared(closest(a, b, position)) < r * r {
        return None;
    }
    let (mut s, mut q) = closest_between(position, tail, a, b);
    if s.distance_squared(position) < 1e-8 {
        (s, q) = (tail, closest(a, b, tail));
    }
    let d = s.distance(q);
    (d < r).then_some((s, q, r - d))
}

/// How deep segment `position..tail`, of hit radius `radius`, sinks at worst into the colliders (with view-space
/// `ends`) it doesn't `ignore`, as far as turning it could help (`overlap`).
fn sink(colliders: &[Collider], ends: &[(Vec3, Vec3)], ignore: &[usize], radius: f32, position: Vec3, tail: Vec3) -> f32 {
    colliders
        .iter()
        .zip(ends)
        .enumerate()
        .filter(|(ci, _)| !ignore.contains(ci))
        .filter_map(|(_, (c, &(a, b)))| overlap(position, tail, c.radius + radius, a, b))
        .map(|(_, _, d)| d)
        .fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{motion::animation::base_pose, motion::colliders, avatar::model::keqing};

    /// Most a segment may sink into a collider: two passes don't always clear neighbouring colliders at once.
    const SINK: f32 = 0.01;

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

    /// How far any segment sinks into a collider it doesn't ignore, at worst, in metres, measured as `substep`
    /// pushes (from the joint, the tail).
    fn sinking(ph: &Physics, world: &World) -> f32 {
        let ends: Vec<_> = ph.colliders.iter().map(|c| c.ends(world)).collect();
        ph.joints.iter().map(|j| sink(&ph.colliders, &ends, &j.ignore, j.radius, j.position, j.tail)).fold(0.0, f32::max)
    }

    /// Every joint within its cone, unless a collider pushed it out.
    fn assert_in_cones(ph: &Physics, world: &World) {
        let ends: Vec<_> = ph.colliders.iter().map(|c| c.ends(world)).collect();
        for j in &ph.joints {
            let angle = (j.base_in(world) * j.axis).angle_between((j.tail - j.position) / j.length).to_degrees();
            let touching = ph.colliders.iter().zip(&ends).enumerate().any(|(ci, (c, &(a, b)))| {
                !j.ignore.contains(&ci) && {
                    let (s, q) = closest_between(j.position, j.tail, a, b);
                    s.distance(q) < c.radius + j.radius + 2e-3
                }
            });
            assert!(angle <= CONE + 0.01 || touching, "joint {} at {angle}°", j.node);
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
    fn clips_keep_segments_outside_colliders() {
        let (_, sk, _, ph0) = setup();
        let clips = crate::motion::clip::baked(&sk);
        let mut all = Vec::new();
        for clip in clips.idles.iter().chain(&clips.dragging) {
            let mut ph = ph0.clone();
            let mut worst = 0.0f32;
            // Twice through at 60 Hz, from the standing rest: the jump into the first frame is not her fault.
            for f in 0..(clip.length * 120.0) as usize {
                let world = sk.world(&clip.sample(f as f32 / 60.0));
                ph.step(STEP, &world);
                if f >= 60 {
                    worst = worst.max(sinking(&ph, &world));
                }
            }
            all.push(worst);
        }
        // Cloth caught between two limbs (the back ornament between the arm and thigh, a sleeve pressed on the thigh
        // by its own arm) can't clear both, and is squeezed for a few frames; all of it sank up to 8 cm before.
        assert!(all.iter().all(|&w| w < 0.04), "{all:?}");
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
            assert_in_cones(&ph, &world);
        }
        assert!(swung > 0.005, "{swung}");
        let sunk = sinking(&ph, &world);
        assert!(sunk < SINK, "{sunk}");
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
        assert_in_cones(&ph, &world);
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
        assert_in_cones(&ph, &world);
        let sunk = sinking(&ph, &world);
        assert!(sunk < SINK, "{sunk}");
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
        let world = sk.world(&base);
        ph.step(STEP, &world);
        assert_in_cones(&ph, &world);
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
