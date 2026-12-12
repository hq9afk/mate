//! Whole-body stances: their base poses, the point of each that meets an edge, and the sway while she is held.

use std::collections::HashSet;

use glam::{Affine3A, Quat, Vec2, Vec3};

use crate::{
    avatar::model::Model,
    avatar::skeleton::{Pose, Skeleton, skin_vertices},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// View-space `X` sign of this side of the screen.
    pub fn sign(self) -> f32 {
        match self {
            Side::Left => -1.0,
            Side::Right => 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stance {
    Stand,
    /// Held by the waist while dragged.
    Lifted,
    /// On a bottom edge, legs over it.
    Sit,
    /// Holding a side edge.
    Cling(Side),
    /// Hanging from a top edge by both hands.
    Hang,
    /// Walking along a bottom edge towards a side.
    Walk(Side),
    /// Climbing a side edge.
    Climb(Side),
}

impl Stance {
    pub const ALL: [Stance; 10] = [
        Stance::Stand,
        Stance::Lifted,
        Stance::Sit,
        Stance::Cling(Side::Left),
        Stance::Cling(Side::Right),
        Stance::Hang,
        Stance::Walk(Side::Left),
        Stance::Walk(Side::Right),
        Stance::Climb(Side::Left),
        Stance::Climb(Side::Right),
    ];

    pub fn index(self) -> usize {
        Stance::ALL.iter().position(|&s| s == self).unwrap()
    }

    /// Whether her feet are on the ground, so the legs counter the hip sway.
    pub fn planted(self) -> bool {
        matches!(self, Stance::Stand | Stance::Walk(_))
    }

    /// Whether the stance has a leg and arm cycle.
    pub fn cycles(self) -> bool {
        matches!(self, Stance::Walk(_) | Stance::Climb(_))
    }
}

/// How far her body turns towards where she walks, in degrees.
pub const WALK_YAW: f32 = 60.0;
/// Thigh swing either way while walking, in degrees.
const WALK_THIGH: f32 = 25.0;
/// Most the swinging knee bends while walking, in degrees.
const WALK_KNEE: f32 = 40.0;
/// Arm swing either way while walking, in degrees.
const WALK_ARM: f32 = 15.0;
/// How far each hand reaches up and down along the edge while climbing, in metres.
pub const CLIMB_REACH: f32 = 0.15;
/// Leg kick either way while climbing, in degrees.
const CLIMB_KICK: f32 = 15.0;

/// Knee bend while the legs dangle, in degrees.
const DANGLE_KNEE: f32 = 15.0;
/// Thighs forward of vertical while the legs dangle, in degrees.
const DANGLE_THIGH: f32 = 10.0;
/// Feet pointed down while the legs dangle, in degrees.
const DANGLE_FOOT: f32 = 40.0;
/// Extra arm opening while lifted, in degrees.
const LIFTED_ARMS: f32 = 10.0;

/// Unit vector from degrees off straight down (`-Y`) towards `+Z`, spread `out` towards side `sx`.
fn leg_dir(sx: f32, forward: f32, out: f32) -> Vec3 {
    let (s, c) = forward.to_radians().sin_cos();
    Vec3::new(sx * out, -c, s).normalize()
}

struct Aim<'a> {
    sk: &'a Skeleton,
    rest: Pose,
}

impl Aim<'_> {
    /// Turns `bone` so it points at `child` along view-space `dir`, under a parent turned by `parent`; returns
    /// the bone's own turn, which its children are under.
    fn aim(&self, pose: &mut Pose, bone: usize, child: usize, parent: Quat, dir: Vec3) -> Quat {
        let along = (self.sk.position(&self.rest, child) - self.sk.position(&self.rest, bone)).normalize();
        let q = Quat::from_rotation_arc(along, (parent.inverse() * dir).normalize());
        pose.rotate(bone, q);
        parent * q
    }

    /// Turns `bone` by `w` in view space, under a parent turned by `parent`.
    fn turn(&self, pose: &mut Pose, bone: usize, parent: Quat, w: Quat) {
        pose.rotate(bone, parent.inverse() * w * parent);
    }

    /// `(upper, lower, end)` bones of a limb and its view-space `X` sign at rest.
    fn limb(&self, side: &str, names: [&str; 3]) -> Option<([usize; 3], f32)> {
        let b = |n: &str| self.sk.bone(&format!("{side}{n}"));
        let bones = [b(names[0])?, b(names[1])?, b(names[2])?];
        Some((bones, self.sk.position(&self.rest, bones[0]).x.signum()))
    }
}

/// Legs hanging free: thighs a little forward, knees a little bent, feet pointing down.
fn dangle_legs(a: &Aim, pose: &mut Pose) {
    for side in ["left", "right"] {
        let Some(([upper, lower, foot], sx)) = a.limb(side, ["UpperLeg", "LowerLeg", "Foot"]) else { continue };
        let t = a.aim(pose, upper, lower, Quat::IDENTITY, leg_dir(sx, DANGLE_THIGH, 0.05));
        let k = a.aim(pose, lower, foot, t, leg_dir(sx, DANGLE_THIGH - DANGLE_KNEE, 0.03));
        a.turn(pose, foot, k, Quat::from_rotation_x(DANGLE_FOOT.to_radians()));
    }
}

/// The base pose of `stance`, built on `base` (arms lowered, as `animation::base_pose`).
pub fn stance_pose(sk: &Skeleton, base: &Pose, stance: Stance) -> Pose {
    let a = Aim { sk, rest: Pose::default() };
    let mut pose = base.clone();
    match stance {
        Stance::Stand => {}
        Stance::Walk(side) => {
            let waist = sk.bone("spine").map_or(Vec3::ZERO, |s| sk.position(&pose, s));
            pose.turn_about(waist, Quat::from_rotation_y(side.sign() * WALK_YAW.to_radians()));
        }
        Stance::Lifted => {
            dangle_legs(&a, &mut pose);
            for side in ["left", "right"] {
                let Some(([upper, ..], sx)) = a.limb(side, ["UpperArm", "LowerArm", "Hand"]) else { continue };
                pose.rotate(upper, Quat::from_rotation_z(sx * LIFTED_ARMS.to_radians()));
            }
        }
        Stance::Sit => {
            for side in ["left", "right"] {
                let Some(([upper, lower, foot], sx)) = a.limb(side, ["UpperLeg", "LowerLeg", "Foot"]) else { continue };
                let t = a.aim(&mut pose, upper, lower, Quat::IDENTITY, Vec3::new(sx * 0.1, -0.05, 1.0));
                let k = a.aim(&mut pose, lower, foot, t, Vec3::new(sx * 0.04, -1.0, -0.08));
                a.turn(&mut pose, foot, k, Quat::from_rotation_x(20f32.to_radians()));
            }
        }
        Stance::Hang | Stance::Cling(_) | Stance::Climb(_) => {
            // Arms start from the T-pose rather than the lowered base.
            pose = Pose::default();
            dangle_legs(&a, &mut pose);
            for side in ["left", "right"] {
                let Some(([upper, lower, hand], sx)) = a.limb(side, ["UpperArm", "LowerArm", "Hand"]) else { continue };
                let (up, fore) = match stance {
                    // Overhead, hands together above the head.
                    Stance::Hang => (Vec3::new(sx * 0.26, 1.0, 0.0), Vec3::new(-sx * 0.05, 1.0, 0.05)),
                    // The arm on the edge's side reaches up and out to it; the other reaches across in front.
                    Stance::Cling(edge) if edge.sign() == sx => (Vec3::new(sx, 0.85, 0.0), Vec3::new(sx, 1.2, 0.0)),
                    // Climbing, that arm's elbow bends, so the hand can reach up and down along the edge.
                    Stance::Climb(edge) if edge.sign() == sx => (Vec3::new(sx, 0.4, 0.2), Vec3::new(sx * 0.35, 1.0, 0.0)),
                    Stance::Cling(edge) | Stance::Climb(edge) => {
                        let e = edge.sign();
                        (Vec3::new(e * 0.4, 0.2, 0.9), Vec3::new(e, 0.35, 0.3))
                    }
                    _ => unreachable!(),
                };
                let t = a.aim(&mut pose, upper, lower, Quat::IDENTITY, up);
                a.aim(&mut pose, lower, hand, t, fore);
            }
        }
    }
    pose
}

/// Whether `node` is `ancestor` or below it.
fn under(sk: &Skeleton, mut node: usize, ancestor: usize) -> bool {
    loop {
        if node == ancestor {
            return true;
        }
        match sk.parent(node) {
            Some(p) => node = p,
            None => return false,
        }
    }
}

/// The view-space point of `pose` that meets the edge in `stance`: soles for `Stand`, seat for `Sit`, the top of
/// the hands for `Hang`, the outer hand for `Cling`, and the waist the pointer holds for `Lifted`.
pub fn contact(model: &Model, sk: &Skeleton, pose: &Pose, stance: Stance) -> Vec3 {
    if stance == Stance::Lifted {
        return sk.bone("spine").map_or(Vec3::ZERO, |s| sk.position(pose, s));
    }
    let points = skin_vertices(model, &sk.joint_matrices(pose), None);
    // Each vertex's most weighted node.
    let owners = model.meshes.iter().flat_map(|m| {
        m.vertices.iter().map(|v| {
            let k = (0..4).max_by(|&a, &b| v.weights[a].total_cmp(&v.weights[b])).unwrap();
            model.joints[v.joints[k] as usize].node
        })
    });
    let springs: HashSet<usize> = model.springs.iter().flat_map(|c| c.joints.iter().map(|j| j.node)).collect();
    let bones = |names: &[&str]| -> Vec<usize> { names.iter().filter_map(|n| sk.bone(n)).collect() };
    let hands = bones(&["leftHand", "rightHand"]);
    let seat = bones(&["hips", "leftUpperLeg", "rightUpperLeg"]);
    let on_hand = |n: usize| hands.iter().any(|&h| under(sk, n, h));
    // Seat: hips and thighs with their helper bones, not the skirt or anything below the knees.
    let on_seat = |n: usize| {
        let mut m = n;
        while !seat.contains(&m) {
            if springs.contains(&m) || sk.humanoid.values().any(|&b| b == m) {
                return false;
            }
            match sk.parent(m) {
                Some(p) => m = p,
                None => return false,
            }
        }
        true
    };
    let pick = |keep: &dyn Fn(usize) -> bool, key: &dyn Fn(Vec3) -> f32| {
        points.iter().zip(owners.clone()).filter(|&(_, n)| keep(n)).map(|(&p, _)| p).min_by(|a, b| key(*a).total_cmp(&key(*b)))
    };
    let found = match stance {
        Stance::Stand | Stance::Walk(_) => pick(&|_| true, &|p| p.y),
        Stance::Sit => pick(&on_seat, &|p| p.y),
        Stance::Hang => pick(&on_hand, &|p| -p.y),
        Stance::Cling(side) | Stance::Climb(side) => pick(&on_hand, &|p| -side.sign() * p.x),
        Stance::Lifted => unreachable!(),
    };
    found.unwrap_or(Vec3::ZERO)
}

/// What the walking and climbing cycles need from the rig, measured once.
#[derive(Clone)]
pub struct Gait {
    /// Hip joint to soles while standing, in metres.
    leg: f32,
    /// `(thigh, knee)` of each leg, and each upper arm.
    legs: Vec<(usize, usize)>,
    arms: Vec<usize>,
    /// Per edge side, `Side::Left` first: how each arm reaches along the edge while climbing.
    climb: [Vec<Reach>; 2],
}

/// One arm's climbing reach, linearised about the climb pose.
#[derive(Clone, Copy)]
struct Reach {
    upper: usize,
    /// The upper arm turns about view-space `axis` by `per_m` radians per metre the hand moves up.
    axis: Vec3,
    per_m: f32,
    /// The elbow and its turn about view-space `Z` per metre. With it, the hand on the edge moves along the edge
    /// rather than off it.
    elbow: Option<(usize, f32)>,
    /// Hands alternate: +1 for the hand on the edge.
    sign: f32,
}

impl Gait {
    /// Measures the rig in its standing `base` pose, with soles at height `soles`.
    pub fn new(sk: &Skeleton, base: &Pose, soles: f32) -> Gait {
        let a = Aim { sk, rest: Pose::default() };
        let arm = ["UpperArm", "LowerArm", "Hand"];
        let (mut legs, mut arms) = (Vec::new(), Vec::new());
        for side in ["left", "right"] {
            if let Some(([upper, lower, _], _)) = a.limb(side, ["UpperLeg", "LowerLeg", "Foot"]) {
                legs.push((upper, lower));
            }
            if let Some(([upper, ..], _)) = a.limb(side, arm) {
                arms.push(upper);
            }
        }
        let leg = legs.first().map_or(0.8, |&(thigh, _)| sk.position(base, thigh).y - soles);
        let climb = [Side::Left, Side::Right].map(|edge| {
            let pose = stance_pose(sk, base, Stance::Climb(edge));
            let world = sk.world(&pose);
            let mut out = Vec::new();
            for side in ["left", "right"] {
                let Some(([upper, lower, hand], sx)) = a.limb(side, arm) else { continue };
                let h = world.position(hand);
                let (from_shoulder, from_elbow) = (h - world.position(upper), h - world.position(lower));
                if sx == edge.sign() {
                    // Small turns `u` of the upper arm and `e` of the elbow about `Z` move the hand by
                    // `u Z×from_shoulder + e Z×from_elbow`: solve for one metre up and none across.
                    let (s, e) = (from_shoulder, from_elbow);
                    let det = s.x * e.y - s.y * e.x;
                    out.push(Reach {
                        upper,
                        axis: Vec3::Z,
                        per_m: e.y / det,
                        elbow: Some((lower, -s.y / det)),
                        sign: 1.0,
                    });
                } else {
                    // Reaching across in front: a turn about `X` moves the hand up by `-turn × z`.
                    out.push(Reach { upper, axis: Vec3::X, per_m: -1.0 / from_shoulder.z, elbow: None, sign: -1.0 });
                }
            }
            out
        });
        Gait { leg, legs, arms, climb }
    }

    /// How far, in metres, her surface moves per full cycle of `stance`: with this, planted feet and hands keep
    /// still against the edge.
    pub fn stride(&self, stance: Stance) -> f32 {
        match stance {
            // Each foot moves back twice its reach during its half of the cycle, seen turned away by the yaw.
            Stance::Walk(_) => 4.0 * self.leg * WALK_THIGH.to_radians().sin() * WALK_YAW.to_radians().sin(),
            _ => 4.0 * CLIMB_REACH,
        }
    }
}

/// Adds the moving part of `stance` at cycle `phase` (radians), scaled by `amount` (0 to 1): stepping legs and
/// swinging arms for `Walk`, reaching arms and kicking legs for `Climb`. Turns are in her own, possibly turned,
/// frame.
pub fn cycle(pose: &mut Pose, stance: Stance, phase: f32, amount: f32, gait: &Gait) {
    if amount < 1e-4 {
        return;
    }
    let (s, c) = phase.sin_cos();
    // Left and right alternate.
    let alternate = |k: usize| if k == 0 { 1.0 } else { -1.0 };
    match stance {
        Stance::Walk(_) => {
            for (k, &(thigh, knee)) in gait.legs.iter().enumerate() {
                let forward = alternate(k) * s * WALK_THIGH * amount;
                // The leg swinging forwards bends its knee.
                let bend = (alternate(k) * c).max(0.0) * WALK_KNEE * amount;
                pose.rotate(thigh, Quat::from_rotation_x(-forward.to_radians()));
                pose.rotate(knee, Quat::from_rotation_x(bend.to_radians()));
            }
            for (k, &arm) in gait.arms.iter().enumerate() {
                pose.rotate(arm, Quat::from_rotation_x((alternate(k) * s * WALK_ARM * amount).to_radians()));
            }
            // Straight legs spread apart lower the hips; drop her so the planted sole stays on the ground.
            let drop = gait.leg * (1.0 - (WALK_THIGH * s * amount).to_radians().cos());
            pose.root = Affine3A::from_translation(Vec3::NEG_Y * drop) * pose.root;
        }
        Stance::Climb(edge) => {
            for r in &gait.climb[(edge == Side::Right) as usize] {
                let up = r.sign * s * CLIMB_REACH * amount;
                let turn = Quat::from_axis_angle(r.axis, r.per_m * up);
                // The elbow turns in view space, under the upper arm's whole turn: the base pose's, which may be
                // mid-transition, then this one.
                let parent = turn * pose.rotation(r.upper);
                pose.rotate(r.upper, turn);
                if let Some((elbow, per_m)) = r.elbow {
                    pose.rotate(elbow, parent.inverse() * Quat::from_rotation_z(per_m * up) * parent);
                }
            }
            for (k, &(thigh, _)) in gait.legs.iter().enumerate() {
                pose.rotate(thigh, Quat::from_rotation_x((alternate(k) * s * CLIMB_KICK * amount).to_radians()));
            }
        }
        _ => {}
    }
}

/// Sway while held, after Mate Engine's `AvatarSwayController`: velocity leans the body about the waist through
/// an underdamped spring, and arms and legs lag the other way.
#[derive(Debug, Clone, Default)]
pub struct Sway {
    /// Side lean (about `Z`) and forward lean (about `X`), in degrees, and their rates.
    lean: Vec2,
    rate: Vec2,
    filtered: Vec2,
    limbs: Vec2,
    weight: f32,
}

/// Mate Engine's constants, per pixel of motion per frame at 60 Hz.
const LEAN_PER_PX: Vec2 = Vec2::new(0.25, 0.15);
pub const LEAN_LIMIT: Vec2 = Vec2::new(25.0, 12.0);
const SPRING_HZ: f32 = 2.6;
const DAMPING: f32 = 0.35;
const FILTER_RATE: f32 = 12.0;
const LIMB_RATE: f32 = 6.0;
/// Share of the lag arms and legs take, and their limits in degrees.
const LIMB_SHARE: f32 = 0.5;
pub const ARM_LIMIT: Vec2 = Vec2::new(18.0, 8.0);
pub const LEG_LIMIT: Vec2 = Vec2::new(12.0, 6.0);
const FADE_IN: f32 = 8.0;
const FADE_OUT: f32 = 16.0;
/// Integration step; the spring is stiff enough to need more than one per slow frame.
const SUBSTEP: f32 = 1.0 / 120.0;

impl Sway {
    /// Advances by `dt` seconds with the surface moving at `velocity` logical pixels per second (`y` down).
    /// `active` while she is held.
    pub fn update(&mut self, dt: f32, velocity: Vec2, active: bool) {
        let n = (dt / SUBSTEP).ceil().max(1.0) as u32;
        let h = dt / n as f32;
        let per_frame = if active { velocity / 60.0 } else { Vec2::ZERO };
        let w = SPRING_HZ * std::f32::consts::TAU;
        for _ in 0..n {
            self.filtered += (per_frame - self.filtered) * (1.0 - (-FILTER_RATE * h).exp());
            // Moving right leans her top right and trails her legs left; moving down pitches her back.
            let target = if active {
                Vec2::new(-self.filtered.x * LEAN_PER_PX.x, self.filtered.y * LEAN_PER_PX.y).clamp(-LEAN_LIMIT, LEAN_LIMIT)
            } else {
                Vec2::ZERO
            };
            let accel = w * w * (target - self.lean) - 2.0 * DAMPING * w * self.rate;
            self.rate += accel * h;
            self.lean += self.rate * h;
            self.limbs += (-self.lean - self.limbs) * (1.0 - (-LIMB_RATE * h).exp());
            let (speed, goal) = if active { (FADE_IN, 1.0) } else { (FADE_OUT, 0.0) };
            self.weight += (goal - self.weight).clamp(-speed * h, speed * h);
        }
    }

    /// Whether the sway still shows or still moves.
    pub fn moving(&self) -> bool {
        self.weight > 1e-3 && (self.rate.abs().max_element() > 0.05 || self.lean.abs().max_element() > 0.05)
            || self.weight > 1e-3 && self.weight < 1.0 - 1e-3
    }

    /// Adds the sway, scaled by `share`, to `pose`, turning her about view-space `waist`.
    pub fn apply(&self, sk: &Skeleton, pose: &mut Pose, waist: Vec3, share: f32) {
        let w = self.weight * share;
        if w > 1e-4 {
            apply_lean(sk, pose, waist, self.lean.clamp(-LEAN_LIMIT, LEAN_LIMIT) * w, self.limbs * w);
        }
    }
}

/// Turns the body about `waist` by `lean` degrees (side, forward), and arms and legs by their share of `limbs`.
pub fn apply_lean(sk: &Skeleton, pose: &mut Pose, waist: Vec3, lean: Vec2, limbs: Vec2) {
    let turn = |d: Vec2| Quat::from_rotation_z(d.x.to_radians()) * Quat::from_rotation_x(d.y.to_radians());
    for (names, limit) in [(["leftUpperArm", "rightUpperArm"], ARM_LIMIT), (["leftUpperLeg", "rightUpperLeg"], LEG_LIMIT)] {
        let q = turn((limbs * LIMB_SHARE).clamp(-limit, limit));
        for n in names.iter().filter_map(|n| sk.bone(n)) {
            pose.rotate(n, q);
        }
    }
    pose.turn_about(waist, turn(lean));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{motion::animation::base_pose, avatar::model::keqing};

    fn setup() -> (Model, Skeleton, Pose) {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let base = base_pose(&sk);
        (m, sk, base)
    }

    #[test]
    fn stand_contact_is_lowest_vertex() {
        let (m, sk, base) = setup();
        let low = skin_vertices(&m, &sk.joint_matrices(&base), None).iter().map(|p| p.y).fold(f32::MAX, f32::min);
        assert_eq!(contact(&m, &sk, &base, Stance::Stand).y, low);
    }

    #[test]
    fn stance_shapes() {
        let (m, sk, base) = setup();
        let at = |pose: &Pose, b: &str| sk.position(pose, sk.bone(b).unwrap());
        let sit = stance_pose(&sk, &base, Stance::Sit);
        for s in ["left", "right"] {
            let (hips, knee, foot) = (at(&sit, "hips"), at(&sit, &format!("{s}LowerLeg")), at(&sit, &format!("{s}Foot")));
            assert!(knee.z > hips.z + 0.25, "{s} knee {knee} hips {hips}");
            assert!(foot.y < hips.y - 0.25, "{s} foot {foot} hips {hips}");
        }
        let seat = contact(&m, &sk, &sit, Stance::Sit);
        assert!(seat.y < at(&sit, "hips").y && seat.y > at(&sit, "leftFoot").y, "seat {seat}");

        let hang = stance_pose(&sk, &base, Stance::Hang);
        let head = at(&hang, "head");
        for s in ["left", "right"] {
            assert!(at(&hang, &format!("{s}Hand")).y > head.y + 0.1, "{s} hand");
        }
        assert!(contact(&m, &sk, &hang, Stance::Hang).y > head.y + 0.1);

        let left = stance_pose(&sk, &base, Stance::Cling(Side::Left));
        let right = stance_pose(&sk, &base, Stance::Cling(Side::Right));
        let head = at(&left, "head");
        for s in ["left", "right"] {
            assert!(at(&left, &format!("{s}Hand")).x < head.x, "{s} hand");
        }
        let (cl, cr) = (contact(&m, &sk, &left, Stance::Cling(Side::Left)), contact(&m, &sk, &right, Stance::Cling(Side::Right)));
        assert!(cl.x < head.x - 0.3 && cr.x > head.x + 0.3, "{cl} {cr}");
        // The rig is close to symmetric, so the two clings mirror each other.
        assert!((cl.x + cr.x - 2.0 * head.x).abs() < 0.02 && (cl.y - cr.y).abs() < 0.02, "{cl} {cr}");

        let lifted = stance_pose(&sk, &base, Stance::Lifted);
        assert_eq!(contact(&m, &sk, &lifted, Stance::Lifted), at(&lifted, "spine"));
    }

    #[test]
    fn walk_cycle() {
        let (m, sk, base) = setup();
        let gait = Gait::new(&sk, &base, contact(&m, &sk, &base, Stance::Stand).y);
        let head = sk.bone("head").unwrap();
        let walk = stance_pose(&sk, &base, Stance::Walk(Side::Right));
        // Her face points right of the viewer.
        let turn = sk.world(&walk).rotations[head] * sk.world(&base).rotations[head].inverse();
        assert!((turn * Vec3::Z).x > 0.8, "{}", turn * Vec3::Z);
        let forward = Quat::from_rotation_y(WALK_YAW.to_radians()) * Vec3::Z;
        let mut ahead = Vec::new();
        for i in 0..16 {
            let phase = i as f32 / 16.0 * std::f32::consts::TAU;
            let mut p = walk.clone();
            cycle(&mut p, Stance::Walk(Side::Right), phase, 1.0, &gait);
            let w = sk.world(&p);
            let at = |n: &str| w.position(sk.bone(n).unwrap());
            for s in ["left", "right"] {
                assert!(at(&format!("{s}Foot")).y < at(&format!("{s}LowerLeg")).y - 0.2, "{s} foot above knee at {phase}");
            }
            ahead.push((at("leftFoot") - at("rightFoot")).dot(forward));
        }
        // A quarter cycle in, one foot is in front; three quarters in, the other.
        assert!(ahead[4] > 0.2 && ahead[12] < -0.2, "{ahead:?}");
        assert!(gait.stride(Stance::Walk(Side::Right)) > 0.5, "{}", gait.stride(Stance::Walk(Side::Left)));
    }

    #[test]
    fn climb_cycle() {
        let (m, sk, base) = setup();
        let gait = Gait::new(&sk, &base, contact(&m, &sk, &base, Stance::Stand).y);
        let climb = stance_pose(&sk, &base, Stance::Climb(Side::Left));
        let hands = |phase: f32| {
            let mut p = climb.clone();
            cycle(&mut p, Stance::Climb(Side::Left), phase, 1.0, &gait);
            let w = sk.world(&p);
            let at = |n: &str| w.position(sk.bone(n).unwrap());
            let (l, r, head) = (at("leftHand"), at("rightHand"), at("head"));
            assert!(l.x < head.x && r.x < head.x, "{l} {r} {head}");
            // The hand on the edge is the outer one.
            if l.x < r.x { (l, r) } else { (r, l) }
        };
        let (up, down) = (hands(std::f32::consts::FRAC_PI_2), hands(3.0 * std::f32::consts::FRAC_PI_2));
        // The hand on the edge reaches up while the other comes down, and stays on the edge.
        assert!(up.0.y - down.0.y > 1.5 * CLIMB_REACH, "{} {}", up.0, down.0);
        assert!(down.1.y - up.1.y > 1.5 * CLIMB_REACH, "{} {}", up.1, down.1);
        assert!((up.0.x - down.0.x).abs() < 0.03, "{} {}", up.0, down.0);
    }

    #[test]
    fn sway_leans_away_and_settles() {
        let mut s = Sway::default();
        // Fast drag to the right at 3000 px/s for 1 s.
        let mut peak = Vec2::ZERO;
        for _ in 0..120 {
            s.update(1.0 / 120.0, Vec2::new(3000.0, 3000.0), true);
            peak = peak.max(s.lean.abs());
        }
        assert!(s.lean.x < -10.0, "{}", s.lean);
        assert!(peak.x <= LEAN_LIMIT.x * 1.6 && peak.y <= LEAN_LIMIT.y * 1.6, "{peak}");
        assert!(s.limbs.x > 0.0);
        for _ in 0..360 {
            s.update(1.0 / 120.0, Vec2::ZERO, false);
        }
        assert!(!s.moving(), "{s:?}");
    }
}

