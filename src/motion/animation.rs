use std::{f32::consts::TAU, rc::Rc};

use glam::{Quat, Vec2, Vec3};

use crate::{
    avatar::expression::morph_weights,
    avatar::model::Model,
    avatar::skeleton::{Pose, Skeleton, skin_vertex, skin_vertices},
    desktop::geometry::Silhouette,
    motion::clip::{Clip, Clips},
    motion::physics::Physics,
    motion::stance::{ARM_LIMIT, Gait, LEAN_LIMIT, LEG_LIMIT, Stance, Sway, apply_lean, contact, cycle, stance_pose},
};

const HEAD_YAW_LIMIT: f32 = 45.0;
const HEAD_PITCH_LIMIT: f32 = 30.0;
const EYE_LIMIT: f32 = 10.0; // °, as `keqing.vrm`'s curves
const NECK_SHARE: f32 = 0.4; // neck share of a head turn
const EASE_RATE: f32 = 10.0; // head and eye easing, 1/s
const SETTLED: f32 = 0.1; // ° from target

const BREATH_PERIOD: f32 = 4.0;
const CHEST_BREATH: f32 = 1.5;
const SPINE_BREATH: f32 = 0.5;
const SWAY_PERIOD: f32 = 7.0;
const HIP_SWAY: f32 = 1.0;

const ARM_OUT: f32 = 15.0;
const ELBOW_BEND: f32 = 10.0;

const FRAME_PAD: f32 = 0.02; // share of each side
pub const TRANSITION: f32 = 0.25; // s per stance change
pub const ACTION_FADE: f32 = 1.0; // s; ME's `IDLE_TRANSITION_TIME`
const CLIP_FRAMING: f32 = 1.0; // clip samples/s with every look and lean
const CLIP_BARE: usize = 10; // bare clip samples per framing sample

/// Arms lowered from the T-pose, elbows slightly bent. Spring chains are left to the physics.
pub fn base_pose(sk: &Skeleton) -> Pose {
    let rest = Pose::default();
    let mut pose = Pose::default();
    for side in ["left", "right"] {
        let (Some(upper), Some(lower)) = (sk.bone(&format!("{side}UpperArm")), sk.bone(&format!("{side}LowerArm")))
        else {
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

/// The standing pose: the stand clip's first frame, else `base_pose`.
pub fn stand_pose(sk: &Skeleton, clips: &Clips) -> Pose {
    clips.stand.as_ref().map_or_else(|| base_pose(sk), |c| c.sample(0.0))
}

/// Rotation that turns a bone `yaw` degrees towards the viewer's right and `pitch` degrees up.
fn look(yaw: f32, pitch: f32) -> Quat {
    Quat::from_rotation_y(yaw.to_radians()) * Quat::from_rotation_x(-pitch.to_radians())
}

/**
`base` plus breathing and sway (each in `-1..=1`) and head and eye angles in degrees. `planted` (0 to 1) is how
much the legs counter the hip sway, which keeps standing feet still.
*/
fn compose(sk: &Skeleton, base: &Pose, breath: f32, sway: f32, head: Vec2, eyes: Vec2, planted: f32) -> Pose {
    let mut p = base.clone();
    let mut turn = |bone: &str, q: Quat| {
        if let Some(n) = sk.bone(bone) {
            p.rotate(n, q);
        }
    };
    turn("chest", Quat::from_rotation_x(-(CHEST_BREATH * breath).to_radians()));
    turn("spine", Quat::from_rotation_x(-(SPINE_BREATH * breath).to_radians()));
    // Hips roll; the spine rolls back so the head stays level, and planted legs so the feet stay put.
    let roll = (HIP_SWAY * sway).to_radians();
    turn("hips", Quat::from_rotation_z(roll));
    turn("spine", Quat::from_rotation_z(-roll));
    turn("leftUpperLeg", Quat::from_rotation_z(-roll * planted));
    turn("rightUpperLeg", Quat::from_rotation_z(-roll * planted));
    turn("neck", look(head.x * NECK_SHARE, head.y * NECK_SHARE));
    turn("head", look(head.x * (1.0 - NECK_SHARE), head.y * (1.0 - NECK_SHARE)));
    turn("leftEye", look(eyes.x, eyes.y));
    turn("rightEye", look(eyes.x, eyes.y));
    p
}

pub const LEANS: [Vec3; 6] = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z]; // lean axes

/// Body leans and limb lags `(lean, limbs)` at the sway's limits, for `Lifted` when `moving`; else just none.
fn sway_extremes(stance: Stance, moving: bool) -> Vec<(Vec2, Vec2)> {
    if stance != Stance::Lifted || !moving {
        return vec![(Vec2::ZERO, Vec2::ZERO)];
    }
    let limbs = ARM_LIMIT.max(LEG_LIMIT) * 4.0; // past limits; clamped
    let mut out = vec![(Vec2::ZERO, Vec2::ZERO)];
    for (x, y) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
        let lean = LEAN_LIMIT * Vec2::new(x, y);
        out.push((lean, -limbs * Vec2::new(x, y)));
        out.push((lean, limbs * Vec2::new(x, y)));
    }
    out
}

// Phases bounding a walk; eighths, since on some legs the foot peaks between quarters.
const CYCLE_EXTREMES: [f32; 8] =
    [0.0, 0.125 * TAU, 0.25 * TAU, 0.375 * TAU, 0.5 * TAU, 0.625 * TAU, 0.75 * TAU, 0.875 * TAU];

/**
Every pose the animator and physics can reach in `stance` at their limits: each animation extreme (and sway
extreme while lifted, and cycle extreme while walking) with spring joints at rest, then with every
joint leaning as far as the physics allows along each of `leans`. With no `leans`, the sway stays at rest too.
`base` is the stance's base pose and `physics` is based on it; `waist` is the sway's pivot.
*/
#[allow(clippy::too_many_arguments)]
pub fn extreme_poses(
    sk: &Skeleton,
    base: &Pose,
    physics: &Physics,
    leans: &[Vec3],
    stance: Stance,
    waist: Vec3,
    gait: &Gait,
) -> Vec<Pose> {
    let planted = if stance.planted() { 1.0 } else { 0.0 };
    let phases: &[f32] = if stance.cycles() { &CYCLE_EXTREMES } else { &[0.0] };
    let looks = [(0.0, 0.0), (1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)];
    let mut poses = Vec::new();
    for breath in [-1.0, 1.0] {
        for sway in [-1.0, 1.0] {
            for (x, y) in looks {
                let head = Vec2::new(x * HEAD_YAW_LIMIT, y * HEAD_PITCH_LIMIT);
                let composed = compose(sk, base, breath, sway, head, Vec2::new(x, y) * EYE_LIMIT, planted);
                for &phase in phases {
                    let mut pose = composed.clone();
                    cycle(&mut pose, stance, phase, 1.0, gait);
                    for (lean, limbs) in sway_extremes(stance, !leans.is_empty()) {
                        let mut swayed = pose.clone();
                        if lean != Vec2::ZERO {
                            apply_lean(sk, &mut swayed, waist, lean, limbs);
                        }
                        let world = sk.world(&swayed);
                        for &toward in [Vec3::ZERO].iter().chain(leans) {
                            let mut p = swayed.clone();
                            for (node, q) in physics.leaning(toward, &world) {
                                p.set_world(node, q);
                            }
                            poses.push(p);
                        }
                    }
                }
            }
        }
    }
    poses
}

/**
Calls `visit` with the view-space vertices of every extreme pose of `stance`, and of every expression at full
weight, one pose at a time so the points of hundreds of poses are never held together. With no `leans`, spring
joints and the sway stay at rest.
*/
#[allow(clippy::too_many_arguments)]
pub fn visit_reach(
    model: &Model,
    sk: &Skeleton,
    base: &Pose,
    physics: &Physics,
    leans: &[Vec3],
    stance: Stance,
    waist: Vec3,
    gait: &Gait,
    mut visit: impl FnMut(&[Vec3]),
) {
    let poses = extreme_poses(sk, base, physics, leans, stance, waist, gait);
    for p in &poses {
        visit(&skin_vertices(model, &sk.joint_matrices(p), None));
    }
    /*
    Expressions move only vertices of the face, which spring joints don't move: check the extremes at rest,
    and only the vertices an expression moves.
    */
    let untilted: Vec<_> = poses.iter().step_by(leans.len() + 1).map(|p| sk.joint_matrices(p)).collect();
    for e in &model.expressions {
        let w = morph_weights(model.meshes.len(), [(e, 1.0)]);
        for (mesh, list) in model.meshes.iter().zip(&w).filter(|(_, l)| !l.is_empty()) {
            let moved: Vec<usize> = (0..mesh.vertices.len())
                .filter(|&i| list.iter().any(|&(t, _)| mesh.targets[t][i] != Vec3::ZERO))
                .collect();
            for joints in &untilted {
                visit(&moved.iter().map(|&i| skin_vertex(mesh, i, joints, list)).collect::<Vec<_>>());
            }
        }
    }
}

/**
A clip's pose with head and eyes at each look-at limit, each with spring joints at rest and leaning along each of
`LEANS`; only the pose looking ahead at rest unless `full`. Breathing and sway are left out, as the frame's
padding covers them.
*/
fn clip_extremes(sk: &Skeleton, clip: &Pose, physics: &Physics, stance: Stance, full: bool) -> Vec<Pose> {
    let planted = if stance.planted() { 1.0 } else { 0.0 };
    let looks = [(0.0, 0.0), (1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)];
    let (looks, leans) = if full { (&looks[..], &LEANS[..]) } else { (&looks[..1], &[][..]) };
    let mut poses = Vec::new();
    for &(x, y) in looks {
        let head = Vec2::new(x * HEAD_YAW_LIMIT, y * HEAD_PITCH_LIMIT);
        let pose = compose(sk, clip, 0.0, 0.0, head, Vec2::new(x, y) * EYE_LIMIT, planted);
        let world = sk.world(&pose);
        for &toward in [Vec3::ZERO].iter().chain(leans) {
            let mut p = pose.clone();
            for (node, q) in physics.leaning(toward, &world) {
                p.set_world(node, q);
            }
            poses.push(p);
        }
    }
    poses
}

/// `(lo, hi)` grown to take in `more`.
pub fn bounds((lo, hi): (Vec3, Vec3), more: &[Vec3]) -> (Vec3, Vec3) {
    more.iter().fold((lo, hi), |(lo, hi), &p| (lo.min(p), hi.max(p)))
}

/// `(lo, hi)` padded on every side.
pub fn padded((lo, hi): (Vec3, Vec3)) -> (Vec3, Vec3) {
    let pad = (hi - lo) * FRAME_PAD;
    (lo - pad, hi + pad)
}

const EMPTY: (Vec3, Vec3) = (Vec3::MAX, Vec3::MIN);

/// What every stance needs, indexed by `Stance::index`.
pub struct Stances {
    pub poses: Vec<Pose>,
    pub bases: Vec<Vec<Quat>>,                     // `Physics::rebase`
    pub frames: Vec<(Vec3, Vec3)>,                 // view box of all reach
    pub acting: (Vec3, Vec3),                      // `Stand` frame with idle actions
    pub outlines: Vec<(Silhouette, (Vec3, Vec3))>, // click outline at rest, its box
    pub contacts: Vec<Vec3>,                       // `stance::contact`
    pub waist: Vec3,                               // grab point, sway pivot
    pub lifted_seat: Vec3,                         // decides sitting
    pub lifted_feet: Vec3,                         // decides landing
    pub gait: Gait,
    pub clips: Rc<Clips>,
}

impl Stances {
    /**
    Frames every stance, with outlines of `bands` bands. `physics` must be based on the standing `base`. Held,
    the model takes the dragging clip's pose if there is one, and seated the sit's; standing, its frame covers the
    idle actions too, whose soles this measures, and seated the sit, whose seat this measures.
    */
    pub fn build(
        model: &Model,
        sk: &Skeleton,
        base: &Pose,
        physics: &Physics,
        mut clips: Clips,
        bands: usize,
    ) -> Stances {
        let mut poses: Vec<Pose> = Stance::ALL.iter().map(|&s| stance_pose(sk, base, s)).collect();
        if let Some(d) = &clips.dragging {
            poses[Stance::Lifted.index()] = d.sample(0.0);
        }
        if let Some(c) = &clips.sit {
            poses[Stance::Sit.index()] = c.sample(0.0);
        }
        let waist = contact(model, sk, &poses[Stance::Lifted.index()], Stance::Lifted);
        let soles = contact(model, sk, base, Stance::Stand).y;
        clips.measure_soles(sk, base, soles);
        clips.measure_seat(sk, |p| contact(model, sk, p, Stance::Sit).y);
        let gait = Gait::new(sk, base, soles);
        /*
        One stance after another: threads would be faster, but their allocator arenas keep about 30 MB of the
        freed skinning buffers for good.
        */
        let built: Vec<_> = Stance::ALL
            .iter()
            .zip(&poses)
            .map(|(&s, pose)| {
                // Settled in every stance, so cloth with gravity rests where it hangs, not at the cone's edge.
                let bases = physics.stance_bases(&sk.world(pose));
                let mut ph = physics.clone();
                ph.rebase(&bases);
                let mut frame = EMPTY;
                visit_reach(model, sk, pose, &ph, &LEANS, s, waist, &gait, |p| frame = bounds(frame, p));
                let without_clips = frame;
                let played: Vec<&Clip> = match s {
                    Stance::Stand => clips.idles.iter().collect(),
                    Stance::Lifted => clips.dragging.iter().collect(),
                    Stance::Sit => clips.sit.iter().collect(),
                    _ => Vec::new(),
                };
                for clip in played {
                    // Bare samples between full ones catch hands that peak between seconds.
                    let rate = CLIP_FRAMING * CLIP_BARE as f32;
                    for i in 0..(clip.length * rate).ceil() as usize {
                        for p in clip_extremes(sk, &clip.sample(i as f32 / rate), &ph, s, i % CLIP_BARE == 0) {
                            frame = bounds(frame, &skin_vertices(model, &sk.joint_matrices(&p), None));
                        }
                    }
                }
                // Two passes over the rest poses: bounds, then the outline normalised to them.
                let mut rest = EMPTY;
                visit_reach(model, sk, pose, &ph, &[], s, waist, &gait, |p| rest = bounds(rest, p));
                let (min, max) = rest;
                let extent = max - min;
                let mut bands_of = vec![None; bands];
                visit_reach(model, sk, pose, &ph, &[], s, waist, &gait, |points| {
                    let normalised =
                        points.iter().map(|p| (((p.x - min.x) / extent.x) as f64, ((max.y - p.y) / extent.y) as f64));
                    Silhouette::add(&mut bands_of, normalised);
                });
                let outline = (Silhouette::from_bands(bands_of), rest);
                // Standing, the idle actions get a frame of their own, so the model isn't drawn bigger than it is.
                let (frame, acting) = if s == Stance::Stand { (without_clips, frame) } else { (frame, EMPTY) };
                (bases, padded(frame), outline, contact(model, sk, pose, s), padded(acting))
            })
            .collect();
        let lifted = &poses[Stance::Lifted.index()];
        let lifted_seat = contact(model, sk, lifted, Stance::Sit);
        let lifted_feet = contact(model, sk, lifted, Stance::Stand);
        let mut s = Stances {
            poses,
            bases: Vec::new(),
            frames: Vec::new(),
            acting: EMPTY,
            outlines: Vec::new(),
            contacts: Vec::new(),
            waist,
            lifted_seat,
            lifted_feet,
            gait,
            clips: Rc::new(clips),
        };
        s.acting = built[Stance::Stand.index()].4;
        for (bases, frame, outline, contact, _) in built {
            s.bases.push(bases);
            s.frames.push(frame);
            s.outlines.push(outline);
            s.contacts.push(contact);
        }
        s
    }

    /// The frame covering all of `stances`.
    pub fn frame(&self, stances: &[Stance]) -> (Vec3, Vec3) {
        stances
            .iter()
            .map(|s| self.frames[s.index()])
            .fold((Vec3::MAX, Vec3::MIN), |(lo, hi), (a, b)| (lo.min(a), hi.max(b)))
    }

    /// The frame covering every stance and the idle actions.
    pub fn surface_frame(&self) -> (Vec3, Vec3) {
        let (lo, hi) = self.frame(&Stance::ALL);
        (lo.min(self.acting.0), hi.max(self.acting.1))
    }
}

pub struct Animator {
    poses: Vec<Pose>,
    bases: Vec<Vec<Quat>>,
    contacts: Vec<Vec3>,
    gait: Gait,
    waist: Vec3,
    stance: Stance,
    from: Pose, // transition start
    from_bases: Vec<Quat>,
    from_contact: Vec3,
    from_share: Vec3,
    progress: f32,        // 0 to 1
    duration: f32,        // s
    covered: Vec<Stance>, // stances the frame must cover
    cycling: Stance,      // last cycling stance, easing out
    phase: f32,           // rad
    clips: Rc<Clips>,
    clock: f32,        // s of animation
    lifted_since: f32, // drag loop start
    sat_since: f32,    // sit clip start
    action: Option<Action>,
    sway: Sway,
    head_position: Vec3,
    head: Vec2,
    eyes: Vec2,
    head_target: Vec2,
    eyes_target: Vec2,
}

/// An idle action: which of `Clips::idles`, when it started, how far it has faded in, and whether it is wanted.
struct Action {
    clip: usize,
    start: f32,
    weight: f32,
    on: bool,
}

pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Animator {
    pub fn new(sk: &Skeleton, stances: &Stances, stance: Stance) -> Animator {
        let base = &stances.poses[Stance::Stand.index()];
        let head_position = sk.bone("head").map_or(Vec3::ZERO, |h| sk.position(base, h));
        Animator {
            poses: stances.poses.clone(),
            bases: stances.bases.clone(),
            contacts: stances.contacts.clone(),
            gait: stances.gait.clone(),
            waist: stances.waist,
            stance,
            from: stances.poses[stance.index()].clone(),
            from_bases: stances.bases[stance.index()].clone(),
            from_contact: stances.contacts[stance.index()],
            from_share: Self::share_of(stance),
            progress: 1.0,
            duration: TRANSITION,
            covered: vec![stance],
            cycling: stance,
            phase: 0.0,
            clips: stances.clips.clone(),
            clock: 0.0,
            lifted_since: 0.0,
            sat_since: 0.0,
            action: None,
            sway: Sway::default(),
            head_position,
            head: Vec2::ZERO,
            eyes: Vec2::ZERO,
            head_target: Vec2::ZERO,
            eyes_target: Vec2::ZERO,
        }
    }

    /// How planted (legs countering the hip sway), how lifted (swaying) and how much in its cycle a stance is.
    fn share_of(stance: Stance) -> Vec3 {
        Vec3::new(stance.planted() as u8 as f32, (stance == Stance::Lifted) as u8 as f32, stance.cycles() as u8 as f32)
    }

    pub fn head_position(&self) -> Vec3 {
        self.head_position
    }

    pub fn stance(&self) -> Stance {
        self.stance
    }

    /// Stances the frame must cover now: the current one, plus those a running transition comes from.
    pub fn covered(&self) -> &[Stance] {
        &self.covered
    }

    /// Eases into `stance` over `duration` seconds, from wherever the model is, even mid-transition.
    pub fn set_stance(&mut self, stance: Stance, duration: f32) {
        if stance == self.stance {
            return;
        }
        (self.from, self.from_bases, self.from_contact, self.from_share) =
            (self.base(), self.physics_bases(), self.contact(), self.share());
        if !self.covered.contains(&stance) {
            self.covered.push(stance);
        }
        if stance.cycles() {
            self.cycling = stance;
        }
        if stance == Stance::Lifted {
            self.lifted_since = self.clock;
        }
        if stance == Stance::Sit {
            self.sat_since = self.clock;
        }
        self.stance = stance;
        self.progress = 0.0;
        self.duration = duration;
    }

    /// The eased transition progress, 0 to 1.
    pub fn eased(&self) -> f32 {
        smoothstep(self.progress)
    }

    /**
    Plays idle action `clip` (an index into `Clips::idles`), fading it in over `ACTION_FADE`, or fades out the one
    playing for `None`.
    */
    pub fn act(&mut self, clip: Option<usize>) {
        match (clip, &mut self.action) {
            (Some(c), Some(a)) if a.clip == c => a.on = true,
            (Some(c), _) if c < self.clips.idles.len() => {
                self.action = Some(Action { clip: c, start: self.clock, weight: 0.0, on: true });
            }
            (None, Some(a)) => a.on = false,
            _ => {}
        }
    }

    /// Whether an idle action is wanted now.
    pub fn acting(&self) -> bool {
        self.action.as_ref().is_some_and(|a| a.on)
    }

    /// Whether an idle action shows at all, fading included, so the frame must cover it.
    pub fn action_shown(&self) -> bool {
        self.action.is_some()
    }

    /**
    How much of the pose is a clip, 0 to 1: the idle action's weight, or how lifted the model is when held plays the
    dragging loop.
    */
    fn mocap(&self, share: Vec3) -> f32 {
        let lifted = if self.clips.dragging.is_some() { share.y } else { 0.0 };
        self.playing().map_or(0.0, |(_, _, w)| w).max(lifted)
    }

    /// The idle action playing, its clip time and its eased weight.
    fn playing(&self) -> Option<(&Clip, f32, f32)> {
        let a = self.action.as_ref().filter(|a| a.weight > 0.0)?;
        Some((&self.clips.idles[a.clip], self.clock - a.start, smoothstep(a.weight)))
    }

    /// `stance`'s base pose now: held, the dragging loop where it has got to; seated, the sit clip.
    fn stance_base(&self, stance: Stance) -> Pose {
        match (&self.clips.dragging, self.sitting()) {
            (Some(d), _) if stance == Stance::Lifted => d.sample(self.clock - self.lifted_since),
            (_, Some((c, t))) if stance == Stance::Sit => c.sample(t),
            _ => self.poses[stance.index()].clone(),
        }
    }

    /// The sit clip and its time since the model sat, if there is one.
    fn sitting(&self) -> Option<(&Clip, f32)> {
        self.clips.sit.as_ref().map(|c| (c, self.clock - self.sat_since))
    }

    fn base(&self) -> Pose {
        let to = self.stance_base(self.stance);
        let base = if self.progress >= 1.0 { to } else { Pose::blend(&self.from, &to, self.eased()) };
        match self.playing() {
            Some((clip, t, w)) => Pose::blend(&base, &clip.sample(t), w),
            None => base,
        }
    }

    fn share(&self) -> Vec3 {
        self.from_share.lerp(Self::share_of(self.stance), self.eased())
    }

    /**
    The view-space point that meets the edge now, eased from the last stance's during a transition. An idle
    action moves the soles, so its own sole height is eased in with it; seated, the sit clip's seat leads.
    */
    pub fn contact(&self) -> Vec3 {
        let mut to = self.contacts[self.stance.index()];
        if let Some((clip, t)) = self.sitting().filter(|_| self.stance == Stance::Sit) {
            to.y = clip.low(t);
        }
        let mut c = self.from_contact.lerp(to, self.eased());
        if let Some((clip, t, w)) = self.playing() {
            c.y += (clip.low(t) - c.y) * w;
        }
        c
    }

    /// Puts the contact at the current stance's at once, for a stance a drag placed the model in.
    pub fn snap_contact(&mut self) {
        self.from_contact = self.contacts[self.stance.index()];
    }

    /// The physics bases for this moment (`Physics::rebase`).
    pub fn physics_bases(&self) -> Vec<Quat> {
        let (to, t) = (&self.bases[self.stance.index()], self.eased());
        self.from_bases.iter().zip(to).map(|(a, b)| a.slerp(*b, t)).collect()
    }

    /// Aims head and eyes at a view-space point, or straight ahead for `None`.
    pub fn look_at(&mut self, point: Option<Vec3>) {
        let total = point.map_or(Vec2::ZERO, |p| {
            let d = p - self.head_position;
            Vec2::new(d.x.atan2(d.z).to_degrees(), d.y.atan2(d.x.hypot(d.z)).to_degrees())
        });
        self.head_target =
            total.clamp(Vec2::new(-HEAD_YAW_LIMIT, -HEAD_PITCH_LIMIT), Vec2::new(HEAD_YAW_LIMIT, HEAD_PITCH_LIMIT));
        self.eyes_target = (total - self.head_target).clamp(Vec2::splat(-EYE_LIMIT), Vec2::splat(EYE_LIMIT));
    }

    /**
    Advances `dt` seconds: eases head and eyes, runs the transition, and sways with the surface moving at
    `velocity` logical pixels per second. `moved` is how far, in metres, the model walked, which advances
    the cycle.
    */
    pub fn update(&mut self, dt: f32, velocity: Vec2, moved: f32) {
        let k = 1.0 - (-EASE_RATE * dt).exp();
        self.head += (self.head_target - self.head) * k;
        self.eyes += (self.eyes_target - self.eyes) * k;
        if self.progress < 1.0 {
            self.progress = (self.progress + dt / self.duration).min(1.0);
            if self.progress >= 1.0 {
                self.covered = vec![self.stance];
            }
        }
        self.phase = (self.phase + moved.abs() / self.gait.stride() * TAU) % TAU;
        self.clock += dt;
        // Fades with the stance change when walking, sitting or a press ends it.
        let step = dt / if self.stance == Stance::Stand { ACTION_FADE } else { TRANSITION };
        if let Some(a) = &mut self.action {
            a.weight = (a.weight + if a.on { step } else { -step }).clamp(0.0, 1.0);
            if !a.on && a.weight <= 0.0 {
                self.action = None;
            }
        }
        self.sway.update(dt, velocity, self.stance == Stance::Lifted);
    }

    /// Whether nothing the animator does needs the full frame rate.
    pub fn settled(&self) -> bool {
        (self.head_target - self.head).abs().max_element() < SETTLED
            && (self.eyes_target - self.eyes).abs().max_element() < SETTLED
            && self.progress >= 1.0
            && !self.sway.moving()
            && self.action.is_none()
    }

    /// The pose at `t` seconds since start.
    pub fn pose(&self, sk: &Skeleton, t: f32) -> Pose {
        let breath = (TAU * t / BREATH_PERIOD).sin();
        let sway = (TAU * t / SWAY_PERIOD).sin();
        let share = self.share();
        // Mocap leads the head and eyes itself: the look-at fades out while a clip shows.
        let free = 1.0 - self.mocap(share);
        let mut p = compose(sk, &self.base(), breath, sway, self.head * free, self.eyes * free, share.x);
        cycle(&mut p, self.cycling, self.phase, share.z, &self.gait);
        self.sway.apply(sk, &mut p, self.waist, share.y);
        p
    }

    #[cfg(test)]
    fn set_look(&mut self, head: Vec2, eyes: Vec2) {
        (self.head, self.eyes) = (head, eyes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        avatar::model::keqing, desktop::behaviour::SETTLE, motion::clip::baked, motion::colliders,
        motion::physics::Physics, motion::stance::Side,
    };

    fn setup() -> (Model, Skeleton, Physics, Stances) {
        setup_with(keqing())
    }

    fn setup_with(m: Model) -> (Model, Skeleton, Physics, Stances) {
        let sk = Skeleton::new(&m);
        let clips = baked(&sk);
        let base = stand_pose(&sk, &clips);
        let mut physics = Physics::new(&m, &sk, &base, colliders::build(&m, &sk, &base));
        physics.pre_roll(1.0, &sk.world(&base));
        let stances = Stances::build(&m, &sk, &base, &physics, clips, 64);
        (m, sk, physics, stances)
    }

    #[test]
    fn surface_frame_covers_every_stance() {
        let (_, _, _, st) = setup();
        let (lo, hi) = st.surface_frame();
        for (a, b) in Stance::ALL.iter().map(|s| st.frames[s.index()]).chain([st.acting]) {
            assert!(a.cmpge(lo).all() && b.cmple(hi).all(), "{a} {b} outside {lo} {hi}");
        }
    }

    #[test]
    fn look_at_clamps() {
        let (_, sk, _, st) = setup();
        let mut a = Animator::new(&sk, &st, Stance::Stand);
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
        let (_, sk, _, st) = setup();
        let mut a = Animator::new(&sk, &st, Stance::Stand);
        a.look_at(Some(a.head_position() + Vec3::new(100.0, 0.0, 0.6)));
        let mut last = 0.0;
        for _ in 0..120 {
            a.update(1.0 / 60.0, Vec2::ZERO, 0.0);
            assert!(a.head.x >= last && a.head.x <= 45.0, "{}", a.head.x);
            last = a.head.x;
        }
        assert!(a.settled());
    }

    #[test]
    fn transition_eases_and_settles() {
        let (_, sk, _, st) = setup();
        let mut a = Animator::new(&sk, &st, Stance::Stand);
        a.set_stance(Stance::Lifted, TRANSITION);
        assert_eq!(a.covered(), [Stance::Stand, Stance::Lifted]);
        // Halfway, a second change starts from where the model is.
        a.update(TRANSITION / 2.0, Vec2::ZERO, 0.0);
        a.set_stance(Stance::Sit, TRANSITION);
        assert_eq!(a.covered(), [Stance::Stand, Stance::Lifted, Stance::Sit]);
        assert!(!a.settled());
        for _ in 0..30 {
            a.update(1.0 / 60.0, Vec2::ZERO, 0.0);
        }
        assert_eq!(a.covered(), [Stance::Sit]);
        // Seated, the sit clip plays from when the model sat.
        let (clip, t) = a.sitting().unwrap();
        assert!((t - 0.5).abs() < 1e-4, "{t}");
        let (got, want) = (sk.joint_matrices(&a.base()), sk.joint_matrices(&clip.sample(t)));
        assert!(got.iter().zip(&want).all(|(g, w)| g.abs_diff_eq(*w, 1e-5)));
    }

    #[test]
    fn stand_frame_keeps_step_4_scale() {
        let (_, _, _, st) = setup();
        let (lo, hi) = st.frames[Stance::Stand.index()];
        // 304×500 since step 15's stand clip and settled sleeves; step 4's procedural pose was 314×500.
        assert!(((hi.x - lo.x) / (hi.y - lo.y) * 500.0 - 304.0).abs() < 2.0, "{lo} {hi}");
    }

    /**
    Steps `a` and `physics` for `frames` at 60 Hz from time `t0`, dragging the surface along `drag` (metres per
    frame, `y` up) for the first half while walking at `WALK`, and checks every `check`th frame's vertices against `lo..hi`, with `z`
    allowed `z_slack` past it: depth only has to stay within the projection's 0.1 m of extra depth.
    */
    #[allow(clippy::too_many_arguments)]
    fn run_inside(
        m: &Model,
        sk: &Skeleton,
        a: &mut Animator,
        physics: &mut Physics,
        t0: f32,
        frames: u32,
        drag: Vec3,
        check: u32,
        (lo, hi): (Vec3, Vec3),
        z_slack: f32,
        what: &str,
    ) -> Pose {
        let (lo, hi) = (lo - Vec3::Z * z_slack, hi + Vec3::Z * z_slack);
        let px_per_m = 500.0 / 1.6;
        let mut pose = Pose::default();
        for f in 0..frames {
            let t = t0 + f as f32 / 60.0;
            let dragging = f < frames / 2;
            let v = if dragging { Vec2::new(drag.x, -drag.y) * 60.0 * px_per_m } else { Vec2::ZERO };
            a.update(1.0 / 60.0, v, WALK / 60.0);
            if dragging {
                physics.shift(drag);
            }
            physics.rebase(&a.physics_bases());
            pose = a.pose(sk, t);
            physics.step(1.0 / 60.0, &sk.world(&pose));
            physics.apply(&mut pose);
            if f % check == check - 1 {
                for v in skin_vertices(m, &sk.joint_matrices(&pose), None) {
                    assert!(v.cmpge(lo).all() && v.cmple(hi).all(), "{what} t {t}: {v} outside {lo}..{hi}");
                }
            }
        }
        pose
    }

    const WALK: f32 = 1.0; // m/s, faster than the model's

    #[test]
    fn sampled_poses_stay_inside_frames() {
        let (m, sk, physics, st) = setup();
        poses_inside_frames(&m, &sk, &physics, &st);
    }

    fn poses_inside_frames(m: &Model, sk: &Skeleton, physics: &Physics, st: &Stances) {
        let looks = [(0.0, 0.0), (45.0, 0.0), (-45.0, 0.0), (0.0, 30.0), (0.0, -30.0), (30.0, 20.0), (-45.0, 30.0)];
        // 2 m/s, and for the sway a fast 10 m/s.
        let drags = [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y, Vec3::new(5.0, 0.0, 0.0), Vec3::new(-5.0, 5.0, 0.0)];
        for stance in Stance::ALL {
            let frame = st.frames[stance.index()];
            let mut a = Animator::new(sk, st, stance);
            let mut ph = physics.clone();
            ph.rebase(&a.physics_bases());
            ph.pre_roll(2.0, &sk.world(&a.pose(sk, 0.0)));
            for (i, (yaw, pitch)) in looks.into_iter().enumerate() {
                a.set_look(Vec2::new(yaw, pitch), Vec2::new(yaw, pitch).clamp(Vec2::splat(-10.0), Vec2::splat(10.0)));
                let what = format!("{stance:?} look ({yaw}, {pitch})");
                // Spread sample times over a full 28 s breathing and sway cycle.
                let drag = drags[i % drags.len()] * (2.0 / 60.0);
                let pose = run_inside(m, sk, &mut a, &mut ph, i as f32 * 4.1, 60, drag, 10, frame, 0.0, &what);
                for e in &m.expressions {
                    let w = morph_weights(m.meshes.len(), [(e, 1.0)]);
                    for v in skin_vertices(m, &sk.joint_matrices(&pose), Some(&w)) {
                        assert!(v.cmpge(frame.0).all() && v.cmple(frame.1).all(), "{what} expression {}: {v}", e.name);
                    }
                }
            }
        }
    }

    #[test]
    fn mocap_ignores_the_cursor() {
        let (_, sk, _, st) = setup();
        let looks = |a: &mut Animator| {
            let mut out = Vec::new();
            for look in [Vec2::ZERO, Vec2::new(45.0, 30.0)] {
                a.set_look(look, look.clamp(Vec2::splat(-10.0), Vec2::splat(10.0)));
                out.push(sk.joint_matrices(&a.pose(&sk, 1.0)));
            }
            out
        };
        let same = |m: &[Vec<glam::Mat4>]| m[0].iter().zip(&m[1]).all(|(a, b)| a.abs_diff_eq(*b, 1e-5));
        // An idle action at full weight, and the dragging loop held.
        let mut a = Animator::new(&sk, &st, Stance::Stand);
        assert!(!same(&looks(&mut a)), "the procedural idle follows the cursor");
        a.act(Some(0));
        a.update(ACTION_FADE + 0.1, Vec2::ZERO, 0.0);
        assert!(same(&looks(&mut a)), "an idle action follows the cursor");
        let mut a = Animator::new(&sk, &st, Stance::Lifted);
        assert!(same(&looks(&mut a)), "the dragging loop follows the cursor");
    }

    #[test]
    fn clips_stay_inside_frames() {
        let (m, sk, physics, st) = setup();
        clips_inside_frames(&m, &sk, &physics, &st);
    }

    fn clips_inside_frames(m: &Model, sk: &Skeleton, physics: &Physics, st: &Stances) {
        let still = Vec3::ZERO;
        // Every idle action standing, faded in and out, and the whole dragging loop while dragged.
        for i in 0..st.clips.idles.len() {
            let mut a = Animator::new(sk, st, Stance::Stand);
            let mut ph = physics.clone();
            a.act(Some(i));
            let frames = ((st.clips.idles[i].length + ACTION_FADE) * 60.0) as u32;
            let what = format!("{}", st.clips.idles[i].name);
            run_inside(m, sk, &mut a, &mut ph, 0.0, frames, still, 15, st.acting, 0.0, &what);
            a.act(None);
            run_inside(m, sk, &mut a, &mut ph, 0.0, 66, still, 6, st.acting, 0.0, &format!("{what} out"));
        }
        let mut a = Animator::new(sk, st, Stance::Lifted);
        let mut ph = physics.clone();
        ph.rebase(&a.physics_bases());
        let frames = (st.clips.dragging.as_ref().unwrap().length * 60.0 * 2.0) as u32;
        let drag = Vec3::new(2.0 / 60.0, 1.0 / 60.0, 0.0);
        run_inside(m, sk, &mut a, &mut ph, 0.0, frames, drag, 15, st.frame(&[Stance::Lifted]), 0.0, "dragging loop");
    }

    /**
    The startup pipeline and the frame checks on every model in `$MATE_MODELS` (`:`-separated):
    `MATE_MODELS=a.vrm:b.vrm ./build.sh test any_model -- --ignored`.
    */
    #[test]
    #[ignore]
    fn any_model() {
        let paths = std::env::var("MATE_MODELS").expect("MATE_MODELS");
        for path in paths.split(':') {
            eprintln!("{path}");
            let (m, sk, physics, st) = setup_with(Model::load(std::path::Path::new(path)).unwrap());
            assert!(!physics.moving(), "{path}: physics still moving after the pre-roll");
            let clips = &st.clips;
            assert!(
                clips.idles.len() == 18 && clips.dragging.is_some() && clips.sit.is_some(),
                "{path}: clips missing"
            );
            poses_inside_frames(&m, &sk, &physics, &st);
            clips_inside_frames(&m, &sk, &physics, &st);
        }
    }

    #[test]
    fn transitions_stay_inside_union_frames() {
        let (m, sk, physics, st) = setup();
        let mut pairs = Vec::new();
        for other in Stance::ALL.into_iter().filter(|&s| s != Stance::Lifted) {
            pairs.extend([(Stance::Lifted, other), (other, Stance::Lifted)]);
        }
        for side in [Side::Left, Side::Right] {
            let walk = Stance::Walk(side);
            pairs.extend([(Stance::Stand, walk), (walk, Stance::Stand)]);
        }
        pairs.extend([(Stance::Stand, Stance::Sit), (Stance::Sit, Stance::Stand)]);
        for (from, to) in pairs {
            let mut a = Animator::new(&sk, &st, from);
            let mut ph = physics.clone();
            ph.rebase(&a.physics_bases());
            ph.pre_roll(1.0, &sk.world(&a.pose(&sk, 0.0)));
            // Dragged fast before and during the change, so the sway is at work.
            let drag = Vec3::new(10.0 / 60.0, 0.0, 0.0);
            run_inside(
                &m,
                &sk,
                &mut a,
                &mut ph,
                0.0,
                30,
                drag,
                30,
                st.frame(&[from]),
                0.0,
                &format!("{from:?} before"),
            );
            let duration = if from == Stance::Sit || to == Stance::Sit { SETTLE } else { TRANSITION };
            a.set_stance(to, duration);
            // Blends between two stances sweep limbs along arcs, which can bulge a little towards the viewer.
            let union = st.frame(&[from, to]);
            let frames = (duration * 60.0) as u32 + 2;
            run_inside(&m, &sk, &mut a, &mut ph, 0.5, frames, drag, 3, union, 0.05, &format!("{from:?} to {to:?}"));
        }
    }
}
