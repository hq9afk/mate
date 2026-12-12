use glam::{Quat, Vec3};

use crate::{
    motion::colliders::{Collider, anchor_bone, closest, closest_between},
    avatar::model::Model,
    avatar::skeleton::{Pose, Skeleton, World, skin_vertices},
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
/**
A step that moves no tail further than this relative to its joint, in metres, counts as at rest. Above the
idle sway, where her forearms and thighs nudge the skirt up to about 2.9 mm per step, so idle frames stay at
30 per second.
*/
const MOVING: f32 = 3e-3;
/**
`gravity` for arm-carried joints the file gives none (all of `keqing.vrm`'s), so sleeves droop.
Equal to her `stiffness` of 1, level cloth sags 45°, capped by `CONE`. Tuning knob: raise for heavier cloth.
*/
const GRAVITY: Vec3 = Vec3::new(0.0, -1.0, 0.0);
/// A joint's hit radius covers this percentile of its vertices' distances from its segment.
const PANEL_PERCENTILE: usize = 90;
/// Room a widened joint leaves to the body in the base pose, in metres.
const REST_CLEARANCE: f32 = 0.005;
/// Most of a thigh's swing a skirt chain next to it takes. Tuning knob: lower for stiffer cloth.
const FOLLOW: f32 = 0.8;
/// How far past a thigh's surface a skirt chain still follows it, fading to nothing, in metres.
const FOLLOW_RANGE: f32 = 0.15;
/// Chains hanging from these bones get an `anchor` and follow them every step (sleeves).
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
    /**
    The bone its chain hangs from, carrying `base` every step: set for chains on an arm (`CARRIED_BY`) and joints
    embedded in a limb (arm twist bones). Free cloth has none.
    */
    anchor: Option<usize>,
    parent: Option<Parent>,
    /**
    Chain roots are pulled towards their base-pose world direction, other joints towards their rest relative
    to their parent.
    */
    anchored: bool,
    /// From the parent joint, in the parent's world rotation (for `Parent::Joint`).
    offset: Vec3,
    /// Towards the tail, in the joint's own world rotation.
    axis: Vec3,
    length: f32,
    /// How far along the axis the mesh it moves reaches, at least `length`: the segment that collides.
    reach: f32,
    /// World rotation relative to the parent's in the base pose.
    rest_relative: Quat,
    /// World rotation in the base pose, relative to the `anchor`'s if there is one.
    base: Quat,
    stiffness: f32,
    drag: f32,
    radius: f32,
    gravity: Vec3,
    /**
    Indices into `Physics::colliders` this joint starts inside, so ignores: those on the bone its chain hangs
    from, and any its tail is inside in the T-pose (an arm twist bone's tail runs down the forearm).
    */
    ignore: Vec<usize>,
    /// Set for skirt chains (hanging from the hips): the thighs turn their base.
    follow: Option<Follow>,
    tail: Vec3,
    prev_tail: Vec3,
    position: Vec3,
    rotation: Quat,
}

/// Where a skirt chain sits: its root node, and the horizontal direction from the hips to it in the base pose.
#[derive(Clone, Copy)]
struct Follow {
    root: usize,
    out: Vec3,
}

/// A thigh that skirt chains follow.
#[derive(Clone, Copy)]
struct Leg {
    hip: usize,
    knee: usize,
    /// Hip to knee in the base pose.
    base_dir: Vec3,
    radius: f32,
}

impl Leg {
    /**
    The turn this thigh gives a skirt chain: its swing since the base pose, taken in full by `FOLLOW` when the
    knee moves towards the chain's side and the thigh is at the chain's root, fading with distance. Swing only,
    so twisting the thigh doesn't spin the cloth.
    */
    fn turn(&self, world: &World, f: &Follow) -> Quat {
        let (hip, knee) = (world.position(self.hip), world.position(self.knee));
        let dir = (knee - hip).normalize_or(self.base_dir);
        let moved = dir - self.base_dir;
        let towards = Vec3::new(moved.x, 0.0, moved.z).normalize_or_zero().dot(f.out).max(0.0);
        let root = world.position(f.root);
        let near = (1.0 - (root.distance(closest(hip, knee, root)) - self.radius) / FOLLOW_RANGE).clamp(0.0, 1.0);
        Quat::IDENTITY.slerp(Quat::from_rotation_arc(self.base_dir, dir), FOLLOW * towards * near)
    }
}

impl Joint {
    /// `base` as a world rotation in `world`, turned by the thighs for skirt chains.
    fn base_in(&self, world: &World, legs: &[Leg]) -> Quat {
        let base = self.anchor.map_or(self.base, |a| world.rotations[a] * self.base);
        match &self.follow {
            Some(f) => legs.iter().fold(Quat::IDENTITY, |q, l| l.turn(world, f) * q) * base,
            None => base,
        }
    }

    /// The end of the colliding segment for a tail at `tail`.
    fn far(&self, position: Vec3, tail: Vec3) -> Vec3 {
        position + (tail - position) * (self.reach / self.length)
    }
}

/**
VRM spring bones (the UniVRM 0.x algorithm) in view space that moves with her surface, with chain roots
anchored to the base pose, a cone limit and body colliders.
*/
#[derive(Clone)]
pub struct Physics {
    joints: Vec<Joint>,
    colliders: Vec<Collider>,
    legs: Vec<Leg>,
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
        let hips = sk.bone("hips");
        for chain in &model.springs {
            let anchor = anchor_bone(sk, chain.joints[0].node);
            let root = chain.joints[0].node;
            let follow = (anchor.is_some() && anchor == hips).then(|| {
                let d = bw.position(root) - bw.position(hips.unwrap());
                Follow { root, out: Vec3::new(d.x, 0.0, d.z).normalize_or(Vec3::Z) }
            });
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
                    reach: 0.0,
                    rest_relative: parent_rotation.inverse() * base_rotation,
                    base: anchor.map_or(base_rotation, |a| bw.rotations[a].inverse() * base_rotation),
                    stiffness: j.stiffness,
                    drag: j.drag,
                    radius: j.radius,
                    gravity: if j.gravity == Vec3::ZERO && anchor.is_some() { GRAVITY } else { j.gravity },
                    ignore,
                    follow,
                    tail,
                    prev_tail: tail,
                    position: p,
                    rotation: base_rotation,
                });
            }
        }
        set_reach(&mut joints, model, sk, base, &colliders);
        let legs = [("leftUpperLeg", "leftLowerLeg"), ("rightUpperLeg", "rightLowerLeg")]
            .iter()
            .filter_map(|(h, k)| {
                let (hip, knee) = (sk.bone(h)?, sk.bone(k)?);
                let radius = colliders.iter().find(|c| c.node == hip).map_or(0.0, |c| c.radius);
                Some(Leg { hip, knee, base_dir: (bw.position(knee) - bw.position(hip)).normalize_or(Vec3::NEG_Y), radius })
            })
            .collect();
        Physics { joints, colliders, legs, time: 0.0, pending: Vec3::ZERO, moved: 0.0, cone: CONE.to_radians() }
    }

    /// Every joint's `Joint::base`.
    pub fn bases(&self) -> Vec<Quat> {
        self.joints.iter().map(|j| j.base).collect()
    }

    /// Replaces every joint's base-pose rotation, keeping the tails where they are.
    pub fn rebase(&mut self, bases: &[Quat]) {
        for (j, &b) in self.joints.iter_mut().zip(bases) {
            j.base = b;
        }
    }

    /**
    The bases for a stance with base pose `world`: the current ones settled 2 s against the colliders with no
    `cone`, so sleeves droop from raised arms. Skirt chains keep theirs, since the thighs already turn them.
    */
    pub fn stance_bases(&self, world: &World) -> Vec<Quat> {
        let mut p = self.clone();
        p.cone = std::f32::consts::PI;
        p.pre_roll(2.0, world);
        p.joints
            .iter()
            .zip(&self.joints)
            .map(|(j, own)| match (own.follow, j.anchor) {
                (Some(_), _) => own.base,
                (None, a) => a.map_or(j.rotation, |a| world.rotations[a].inverse() * j.rotation),
            })
            .collect()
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

    /**
    World rotations turning every joint as far towards `toward` as `CONE` allows from its base in `world`, the
    pose they go into. `Vec3::ZERO` gives the base.
    */
    pub fn leaning<'a>(&'a self, toward: Vec3, world: &'a World) -> impl Iterator<Item = (usize, Quat)> + 'a {
        self.joints.iter().map(move |j| {
            let base = j.base_in(world, &self.legs);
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
            let base = j.base_in(world, &self.legs);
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
            /*
            After the `cone`, so limbs push cloth past it instead of through. The whole segment is tested, so a
            thigh can't slip between joint and tail; a second pass fixes pushes into a neighbouring collider.
            */
            for _ in 0..2 {
                for (ci, (c, &(a, b))) in self.colliders.iter().zip(&ends).enumerate() {
                    if j.ignore.contains(&ci) {
                        continue;
                    }
                    if let Some((s, q, _)) = overlap(position, j.far(position, next), c.radius + j.radius, a, b) {
                        // Turn the segment about the joint until its nearest point clears.
                        let pushed = q + (s - q).normalize_or(base_dir) * (c.radius + j.radius);
                        next = position + (pushed - position).normalize_or(rest_dir) * j.length;
                    }
                }
            }
            // Caught between two colliders, pushes alternate every step: keep the old tail if it sinks less.
            let held = position + (j.tail - position).normalize_or(rest_dir) * j.length;
            let sink = |tail| sink(&self.colliders, &ends, &j.ignore, j.radius, position, j.far(position, tail));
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

/**
Sets each joint's `reach`: a joint can move mesh well past its tail (`keqing.vrm`'s skirt hem hangs from the
upper joints, its end joints move no vertices), so collision tests as far as that mesh goes.
*/
fn set_reach(joints: &mut [Joint], model: &Model, sk: &Skeleton, base: &Pose, colliders: &[Collider]) {
    let world = sk.world(base);
    let ends: Vec<(Vec3, Vec3)> = colliders.iter().map(|c| c.ends(&world)).collect();
    let points = skin_vertices(model, &sk.joint_matrices(base), None);
    let dominant: Vec<usize> = model
        .meshes
        .iter()
        .flat_map(|m| &m.vertices)
        .map(|v| {
            let k = (0..4).max_by(|&a, &b| v.weights[a].total_cmp(&v.weights[b])).unwrap();
            model.joints[v.joints[k] as usize].node
        })
        .collect();
    for j in joints.iter_mut() {
        let owned: Vec<Vec3> = points.iter().zip(&dominant).filter(|(_, n)| **n == j.node).map(|(p, _)| *p).collect();
        let dir = j.rotation * j.axis;
        j.reach = owned.iter().map(|p| (*p - j.position).dot(dir)).fold(j.length, f32::max);
        let far = j.position + dir * j.reach;
        let mut wide: Vec<f32> = owned.iter().map(|p| p.distance(closest(j.position, far, *p))).collect();
        wide.sort_by(f32::total_cmp);
        // Never so wide that it touches the body at rest, where pushes would make it jitter.
        let clearance = colliders
            .iter()
            .zip(&ends)
            .enumerate()
            .filter(|(ci, _)| !j.ignore.contains(ci))
            .map(|(_, (c, &(a, b)))| {
                let (s, q) = closest_between(j.position, far, a, b);
                s.distance(q) - c.radius - REST_CLEARANCE
            })
            .fold(f32::MAX, f32::min);
        if let Some(&w) = wide.get((wide.len().max(1) - 1) * PANEL_PERCENTILE / 100) {
            j.radius = j.radius.max(w.min(clearance));
        }
    }
}

/**
Where segment `position..tail` sinks into capsule `a..b` of hit radius `r`: nearest points and depth. `None`
when the joint itself is inside, since turning can't fix that. Nearest at the joint, the tail alone is tested.
*/
fn overlap(position: Vec3, tail: Vec3, r: f32, a: Vec3, b: Vec3) -> Option<(Vec3, Vec3, f32)> {
    let (mut s, mut q) = closest_between(position, tail, a, b);
    // With the joint inside (a thigh raised into the waistband), only the far end can still swing out.
    if position.distance_squared(closest(a, b, position)) < r * r || s.distance_squared(position) < 1e-8 {
        (s, q) = (tail, closest(a, b, tail));
    }
    let d = s.distance(q);
    (d < r).then_some((s, q, r - d))
}

/// Deepest `overlap` of segment `position..tail` with the colliders it doesn't `ignore`.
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

    /// Most a segment may sink, since two passes don't always clear neighbouring colliders.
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

    /// Deepest `sink` of any joint, in metres.
    fn sinking(ph: &Physics, world: &World) -> f32 {
        let ends: Vec<_> = ph.colliders.iter().map(|c| c.ends(world)).collect();
        ph.joints.iter().map(|j| sink(&ph.colliders, &ends, &j.ignore, j.radius, j.position, j.far(j.position, j.tail))).fold(0.0, f32::max)
    }

    /// Every joint within `CONE`, unless touching a collider.
    fn assert_in_cones(ph: &Physics, world: &World) {
        let ends: Vec<_> = ph.colliders.iter().map(|c| c.ends(world)).collect();
        for j in &ph.joints {
            let angle = (j.base_in(world, &ph.legs) * j.axis).angle_between((j.tail - j.position) / j.length).to_degrees();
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

    /**
    How deep the skirt's mesh goes into the legs: skirt vertices (mostly weighted to chains hanging from the
    hips) against each leg bone's capsule at the 90th-percentile radius of its own vertices, the leg's real
    surface. Measured beyond each vertex's depth in the standing rest, where the waistband overlaps the thigh roots.
    */
    struct SkirtProbe {
        skirt: Vec<usize>,
        legs: Vec<(usize, Vec3, f32)>,
        rest: Vec<f32>,
    }

    impl SkirtProbe {
        fn new(m: &Model, sk: &Skeleton, base: &Pose) -> SkirtProbe {
            let hips = sk.bone("hips").unwrap();
            let skirt_nodes: Vec<usize> =
                m.springs.iter().filter(|c| anchor_bone(sk, c.joints[0].node) == Some(hips)).flat_map(|c| c.joints.iter().map(|j| j.node)).collect();
            let springs: Vec<usize> = m.springs.iter().flat_map(|c| c.joints.iter().map(|j| j.node)).collect();
            let dominant: Vec<usize> = m
                .meshes
                .iter()
                .flat_map(|mesh| &mesh.vertices)
                .map(|v| m.joints[v.joints[(0..4).max_by(|&a, &b| v.weights[a].total_cmp(&v.weights[b])).unwrap()] as usize].node)
                .collect();
            let skirt = (0..dominant.len()).filter(|&i| skirt_nodes.contains(&dominant[i])).collect();
            let world = sk.world(base);
            let points = crate::avatar::skeleton::skin_vertices(m, &sk.joint_matrices(base), None);
            let mut legs = Vec::new();
            for (from, to) in [("leftUpperLeg", "leftLowerLeg"), ("leftLowerLeg", "leftFoot"), ("rightUpperLeg", "rightLowerLeg"), ("rightLowerLeg", "rightFoot")] {
                let (f, t) = (sk.bone(from).unwrap(), sk.bone(to).unwrap());
                let (a, b) = (world.position(f), world.position(t));
                let owned = |mut n: usize| loop {
                    if springs.contains(&n) {
                        return false;
                    }
                    if n == f {
                        return true;
                    }
                    if sk.humanoid.values().any(|&h| h == n) {
                        return false;
                    }
                    match sk.parent(n) {
                        Some(p) => n = p,
                        None => return false,
                    }
                };
                let mut d: Vec<f32> = (0..points.len()).filter(|&i| owned(dominant[i])).map(|i| points[i].distance(closest(a, b, points[i]))).collect();
                d.sort_by(f32::total_cmp);
                legs.push((f, world.rotations[f].inverse() * (b - a), d[(d.len() - 1) * 9 / 10]));
            }
            let mut probe = SkirtProbe { skirt, legs, rest: Vec::new() };
            probe.rest = probe.depths(sk, &world, &points);
            probe
        }

        fn depths(&self, sk: &Skeleton, world: &World, points: &[Vec3]) -> Vec<f32> {
            let _ = sk;
            self.skirt
                .iter()
                .map(|&i| {
                    self.legs
                        .iter()
                        .map(|&(n, off, r)| {
                            let a = world.position(n);
                            r - points[i].distance(closest(a, a + world.rotations[n] * off, points[i]))
                        })
                        .fold(0.0, f32::max)
                })
                .collect()
        }

        /// Deepest skirt vertex past its rest depth in `pose`, in metres.
        fn worst(&self, m: &Model, sk: &Skeleton, pose: &Pose) -> f32 {
            let points = crate::avatar::skeleton::skin_vertices(m, &sk.joint_matrices(pose), None);
            self.depths(sk, &sk.world(pose), &points).iter().zip(&self.rest).map(|(d, r)| d - r).fold(0.0, f32::max)
        }
    }

    #[test]
    fn skirt_mesh_stays_outside_legs() {
        use crate::motion::{animation::{Animator, Stances}, stance::{Side, Stance}};
        let (m, sk, base, ph0) = setup();
        let probe = SkirtProbe::new(&m, &sk, &base);
        println!("skirt vertices {}, leg radii {:?}", probe.skirt.len(), probe.legs.iter().map(|l| l.2).collect::<Vec<_>>());
        let clips = crate::motion::clip::baked(&sk);
        let mut report = Vec::new();
        for clip in clips.idles.iter().chain(&clips.dragging).chain(&clips.sits) {
            let mut ph = ph0.clone();
            let mut worst = 0.0f32;
            for f in 0..(clip.length * 120.0) as usize {
                let mut pose = clip.sample(f as f32 / 60.0);
                ph.step(STEP, &sk.world(&pose));
                if f >= 60 && f % 3 == 0 {
                    ph.apply(&mut pose);
                    worst = worst.max(probe.worst(&m, &sk, &pose));
                }
            }
            report.push((clip.name.clone(), worst));
        }
        let stances = Stances::build(&m, &sk, &base, &ph0, crate::motion::clip::baked(&sk), 64);
        for stance in [Stance::Walk(Side::Left), Stance::Sit] {
            let mut ph = ph0.clone();
            let mut a = Animator::new(&sk, &stances, Stance::Stand);
            a.set_stance(stance, 0.25);
            let mut worst = 0.0f32;
            for f in 0..360 {
                a.update(STEP, glam::Vec2::ZERO, if matches!(stance, Stance::Walk(_)) { 0.01 } else { 0.0 });
                ph.rebase(&a.physics_bases());
                let mut pose = a.pose(&sk, f as f32 * STEP);
                ph.step(STEP, &sk.world(&pose));
                if f >= 60 && f % 3 == 0 {
                    ph.apply(&mut pose);
                    worst = worst.max(probe.worst(&m, &sk, &pose));
                }
            }
            report.push((format!("{stance:?}"), worst));
        }
        for (n, w) in &report {
            println!("{n:24} {:.1} cm", w * 100.0);
        }
        // Worst 2.6 cm (`PET_IDLE_9`) with the roots at `Skirt_2`, 7.9 cm before step 11.
        assert!(report.iter().all(|r| r.1 < 0.03), "{report:?}");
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
        // How deep the skirt sinks is `skirt_mesh_stays_outside_legs`'s job.
        assert_in_cones(&ph, &world);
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
