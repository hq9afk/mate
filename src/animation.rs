use std::f32::consts::TAU;

use glam::{Quat, Vec2, Vec3};

use crate::{
    expression::morph_weights,
    model::Model,
    physics::Physics,
    skeleton::{Pose, Skeleton, skin_vertex, skin_vertices},
};

const HEAD_YAW_LIMIT: f32 = 45.0;
const HEAD_PITCH_LIMIT: f32 = 30.0;
/// Matches the 10° range of `keqing.vrm`'s bone look-at curves.
const EYE_LIMIT: f32 = 10.0;
/// Share of a head turn taken by the neck; the head takes the rest.
const NECK_SHARE: f32 = 0.4;
/// Exponential easing rate per second for head and eyes, as in Mate Engine.
const EASE_RATE: f32 = 10.0;
/// Head and eyes count as settled within this many degrees of their target.
const SETTLED: f32 = 0.1;

const BREATH_PERIOD: f32 = 4.0;
const CHEST_BREATH: f32 = 1.5;
const SPINE_BREATH: f32 = 0.5;
const SWAY_PERIOD: f32 = 7.0;
const HIP_SWAY: f32 = 1.0;

const ARM_OUT: f32 = 15.0;
const ELBOW_BEND: f32 = 10.0;

/// Padding around the reachable bounds, as a share of each side's length.
const FRAME_PAD: f32 = 0.02;

/// Arms lowered from the T-pose, elbows slightly bent. Spring chains are left to the physics.
pub fn base_pose(sk: &Skeleton) -> Pose {
    let rest = Pose::default();
    let mut pose = Pose::default();
    for side in ["left", "right"] {
        let (Some(upper), Some(lower)) = (sk.bone(&format!("{side}UpperArm")), sk.bone(&format!("{side}LowerArm"))) else {
            continue;
        };
        let along = (sk.position(&rest, lower) - sk.position(&rest, upper)).normalize();
        let (out, down) = ARM_OUT.to_radians().sin_cos();
        let arm = Quat::from_rotation_arc(along, Vec3::new(out * along.x.signum(), -down, 0.0));
        pose.rotate(upper, arm);
        // Bend about the axis that the arm turn carries onto view-space X, so forearms come forwards.
        pose.rotate(lower, Quat::from_axis_angle(arm.inverse() * Vec3::X, -ELBOW_BEND.to_radians()));
    }
    pose
}

/// Rotation that turns a bone `yaw` degrees towards the viewer's right and `pitch` degrees up.
fn look(yaw: f32, pitch: f32) -> Quat {
    Quat::from_rotation_y(yaw.to_radians()) * Quat::from_rotation_x(-pitch.to_radians())
}

/// `base` plus breathing and sway (each in `-1..=1`) and head and eye angles in degrees.
fn compose(sk: &Skeleton, base: &Pose, breath: f32, sway: f32, head: Vec2, eyes: Vec2) -> Pose {
    let mut p = base.clone();
    let mut turn = |bone: &str, q: Quat| {
        if let Some(n) = sk.bone(bone) {
            p.rotate(n, q);
        }
    };
    turn("chest", Quat::from_rotation_x(-(CHEST_BREATH * breath).to_radians()));
    turn("spine", Quat::from_rotation_x(-(SPINE_BREATH * breath).to_radians()));
    // Hips roll; spine and legs roll back so the head stays level and the feet stay planted.
    let roll = (HIP_SWAY * sway).to_radians();
    turn("hips", Quat::from_rotation_z(roll));
    turn("spine", Quat::from_rotation_z(-roll));
    turn("leftUpperLeg", Quat::from_rotation_z(-roll));
    turn("rightUpperLeg", Quat::from_rotation_z(-roll));
    turn("neck", look(head.x * NECK_SHARE, head.y * NECK_SHARE));
    turn("head", look(head.x * (1.0 - NECK_SHARE), head.y * (1.0 - NECK_SHARE)));
    turn("leftEye", look(eyes.x, eyes.y));
    turn("rightEye", look(eyes.x, eyes.y));
    p
}

/// Directions spring joints can lean furthest along: each way along each axis.
pub const LEANS: [Vec3; 6] = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z];

/// Every pose the animator and physics can reach at their limits: each animation extreme with spring joints at
/// rest, then with every joint leaning as far as the physics allows along each of `leans`.
pub fn extreme_poses(sk: &Skeleton, base: &Pose, physics: &Physics, leans: &[Vec3]) -> Vec<Pose> {
    let looks = [(0.0, 0.0), (1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)];
    let mut poses = Vec::new();
    for breath in [-1.0, 1.0] {
        for sway in [-1.0, 1.0] {
            for (x, y) in looks {
                let head = Vec2::new(x * HEAD_YAW_LIMIT, y * HEAD_PITCH_LIMIT);
                let pose = compose(sk, base, breath, sway, head, Vec2::new(x, y) * EYE_LIMIT);
                for &toward in [Vec3::ZERO].iter().chain(leans) {
                    let mut p = pose.clone();
                    for (node, q) in physics.leaning(toward) {
                        p.set_world(node, q);
                    }
                    poses.push(p);
                }
            }
        }
    }
    poses
}

/// View-space vertices of every extreme pose together, and of every expression at full weight. With no `leans`,
/// spring joints stay at rest.
pub fn reachable_points(model: &Model, sk: &Skeleton, base: &Pose, physics: &Physics, leans: &[Vec3]) -> Vec<Vec3> {
    let poses = extreme_poses(sk, base, physics, leans);
    let mut points: Vec<Vec3> = poses.iter().flat_map(|p| skin_vertices(model, &sk.joint_matrices(p), None)).collect();
    // Expressions move only vertices of the face, which spring joints don't move: check the extremes at rest,
    // and only the vertices an expression moves.
    let untilted: Vec<_> = poses.iter().step_by(leans.len() + 1).map(|p| sk.joint_matrices(p)).collect();
    for e in &model.expressions {
        let w = morph_weights(model.meshes.len(), [(e, 1.0)]);
        for (mesh, list) in model.meshes.iter().zip(&w).filter(|(_, l)| !l.is_empty()) {
            let moved: Vec<usize> =
                (0..mesh.vertices.len()).filter(|&i| list.iter().any(|&(t, _)| mesh.targets[t][i] != Vec3::ZERO)).collect();
            for joints in &untilted {
                points.extend(moved.iter().map(|&i| skin_vertex(mesh, i, joints, list)));
            }
        }
    }
    points
}

/// Bounds of `points`, padded on every side.
pub fn padded_bounds(points: &[Vec3]) -> (Vec3, Vec3) {
    let (lo, hi) = points.iter().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    let pad = (hi - lo) * FRAME_PAD;
    (lo - pad, hi + pad)
}

pub struct Animator {
    base: Pose,
    head_position: Vec3,
    head: Vec2,
    eyes: Vec2,
    head_target: Vec2,
    eyes_target: Vec2,
}

impl Animator {
    pub fn new(sk: &Skeleton, base: Pose) -> Animator {
        let head_position = sk.bone("head").map_or(Vec3::ZERO, |h| sk.position(&base, h));
        Animator { base, head_position, head: Vec2::ZERO, eyes: Vec2::ZERO, head_target: Vec2::ZERO, eyes_target: Vec2::ZERO }
    }

    pub fn head_position(&self) -> Vec3 {
        self.head_position
    }

    /// Aims head and eyes at a view-space point, or straight ahead for `None`.
    pub fn look_at(&mut self, point: Option<Vec3>) {
        let total = point.map_or(Vec2::ZERO, |p| {
            let d = p - self.head_position;
            Vec2::new(d.x.atan2(d.z).to_degrees(), d.y.atan2(d.x.hypot(d.z)).to_degrees())
        });
        self.head_target = total.clamp(Vec2::new(-HEAD_YAW_LIMIT, -HEAD_PITCH_LIMIT), Vec2::new(HEAD_YAW_LIMIT, HEAD_PITCH_LIMIT));
        self.eyes_target = (total - self.head_target).clamp(Vec2::splat(-EYE_LIMIT), Vec2::splat(EYE_LIMIT));
    }

    /// Eases head and eyes towards their targets over `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        let k = 1.0 - (-EASE_RATE * dt).exp();
        self.head += (self.head_target - self.head) * k;
        self.eyes += (self.eyes_target - self.eyes) * k;
    }

    pub fn settled(&self) -> bool {
        (self.head_target - self.head).abs().max_element() < SETTLED && (self.eyes_target - self.eyes).abs().max_element() < SETTLED
    }

    /// The pose at `t` seconds since start.
    pub fn pose(&self, sk: &Skeleton, t: f32) -> Pose {
        let breath = (TAU * t / BREATH_PERIOD).sin();
        let sway = (TAU * t / SWAY_PERIOD).sin();
        compose(sk, &self.base, breath, sway, self.head, self.eyes)
    }

    #[cfg(test)]
    fn set_look(&mut self, head: Vec2, eyes: Vec2) {
        (self.head, self.eyes) = (head, eyes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{colliders, model::keqing, physics::Physics};

    #[test]
    fn look_at_clamps() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let mut a = Animator::new(&sk, base_pose(&sk));
        let head = a.head_position();
        a.look_at(Some(head + Vec3::new(100.0, 0.0, 0.6)));
        assert_eq!(a.head_target, Vec2::new(45.0, 0.0));
        assert!((a.eyes_target.x - 10.0).abs() < 1e-4);
        a.look_at(Some(head + Vec3::new(0.0, 0.0, 0.6)));
        assert_eq!(a.head_target, Vec2::ZERO);
        assert_eq!(a.eyes_target, Vec2::ZERO);
    }

    #[test]
    fn easing_approaches_without_overshoot() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let mut a = Animator::new(&sk, base_pose(&sk));
        a.look_at(Some(a.head_position() + Vec3::new(100.0, 0.0, 0.6)));
        let mut last = 0.0;
        for _ in 0..120 {
            a.update(1.0 / 60.0);
            assert!(a.head.x >= last && a.head.x <= 45.0, "{}", a.head.x);
            last = a.head.x;
        }
        assert!(a.settled());
    }

    #[test]
    fn sampled_poses_stay_inside_frame() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let base = base_pose(&sk);
        let mut physics = Physics::new(&m, &sk, &base, colliders::build(&m, &sk, &base));
        let (lo, hi) = padded_bounds(&reachable_points(&m, &sk, &base, &physics, &LEANS));
        physics.pre_roll(1.0, &sk.world(&base));
        let mut a = Animator::new(&sk, base);
        let inside = |pose: &Pose, morphs: Option<&[Vec<(usize, f32)>]>, what: &str| {
            for v in skin_vertices(&m, &sk.joint_matrices(pose), morphs) {
                assert!(v.cmpge(lo).all() && v.cmple(hi).all(), "{what}: {v} outside {lo}..{hi}");
            }
        };
        let looks = [(0.0, 0.0), (45.0, 0.0), (-45.0, 0.0), (0.0, 30.0), (0.0, -30.0), (30.0, 20.0), (-45.0, 30.0)];
        let drags = [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y];
        for (i, (yaw, pitch)) in looks.into_iter().enumerate() {
            a.set_look(Vec2::new(yaw, pitch), Vec2::new(yaw, pitch).clamp(Vec2::splat(-10.0), Vec2::splat(10.0)));
            // Spread sample times over a full 28 s breathing and sway cycle.
            let t0 = i as f32 * 4.1;
            // One second at 60 frames per second, dragged at 2 m/s for the first half, sampled every 10 frames.
            let mut pose = Pose::default();
            for f in 0..60 {
                let t = t0 + f as f32 / 60.0;
                pose = a.pose(&sk, t);
                if f < 30 {
                    physics.shift(drags[i % drags.len()] * (2.0 / 60.0));
                }
                physics.step(1.0 / 60.0, &sk.world(&pose));
                physics.apply(&mut pose);
                if f % 10 == 9 {
                    inside(&pose, None, &format!("look ({yaw}, {pitch}) t {t}"));
                }
            }
            for e in &m.expressions {
                let w = morph_weights(m.meshes.len(), [(e, 1.0)]);
                inside(&pose, Some(&w), &format!("look ({yaw}, {pitch}) expression {}", e.name));
            }
        }
    }
}
