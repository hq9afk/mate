/*!
What she does by herself when not held: on a bottom edge she idles, walks, sits and plays idle actions; in mid-air
she idles and plays idle actions; on any other edge she holds on and idles. The pointer over her pauses it all.
*/

use crate::{
    motion::animation::{ACTION_FADE, TRANSITION},
    avatar::expression::random,
    desktop::geometry::Edge,
    motion::stance::{Side, Stance},
};

/// Seconds she idles before doing something.
const IDLE: (f32, f32) = (8.0, 20.0);
/// Shares of choices on a bottom edge that are walks and idle actions; the rest sit her down.
const WALK_SHARE: f32 = 0.5;
const ACT_SHARE: f32 = 0.3;
/// How long an idle action plays at full weight, in seconds: Mate Engine's `IDLE_SWITCH_TIME`.
const ACTION_HOLD: f32 = 10.0;
/// How far one walk goes, in logical pixels.
const WALK_DISTANCE: (f64, f64) = (150.0, 600.0);
/// Walking speed in metres per second.
const WALK_SPEED: f64 = 0.5;
/// Seconds she stays sitting.
const SIT_FOR: (f32, f32) = (20.0, 60.0);
/// How close, in logical pixels, she comes to the end of an edge's outer stretch.
const EDGE_MARGIN: f64 = 20.0;
/// How long sitting down and standing up take, in seconds.
pub const SETTLE: f32 = 0.6;

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    /// Idle until this time.
    Idle(f32),
    /// Sitting until this time.
    Sit(f32),
    /// Playing idle action `clip` until this time.
    Act { until: f32, clip: usize },
    /// Walking: `dir` is -1 towards the left and 1 towards the right, `left` is how many pixels remain, and `since` is when she started or last resumed.
    Move { dir: f64, left: f64, since: f32 },
}

/// Where she is, as the behaviour needs it.
pub struct Ctx {
    /// The edge she is on, or `None` in mid-air.
    pub edge: Option<Edge>,
    pub hovered: bool,
    /// Pixels from her outline to each end of the edge's outer stretch: towards its start, then its end.
    pub room: (f64, f64),
}

/// What to do this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub stance: Stance,
    /// Pixels to move along the edge, signed as `State::Move::dir`.
    pub moved: f64,
    /// The idle action to play, an index into `Clips::idles`; `None` fades any out.
    pub action: Option<usize>,
}

pub struct Behaviour {
    state: State,
    /// Her own clock, which stops while she is paused.
    t: f32,
    paused: bool,
    rng: u64,
    /// How many idle actions there are, and the last one played.
    actions: usize,
    last: Option<usize>,
    /// Logical pixels per metre.
    ppm: f64,
}

/// The stance she rests in on `edge`, or in mid-air.
fn rest(edge: Option<Edge>) -> Stance {
    match edge {
        None | Some(Edge::Bottom) => Stance::Stand,
        Some(Edge::Top) => Stance::Hang,
        Some(Edge::Left) => Stance::Cling(Side::Left),
        Some(Edge::Right) => Stance::Cling(Side::Right),
    }
}

/// Walking towards `dir`.
fn walk(dir: f64) -> Stance {
    Stance::Walk(if dir < 0.0 { Side::Left } else { Side::Right })
}

fn still(stance: Stance) -> Step {
    Step { stance, moved: 0.0, action: None }
}

impl Behaviour {
    /// A behaviour with `actions` idle actions to choose from.
    pub fn new(seed: u64, ppm: f64, actions: usize) -> Behaviour {
        let mut b =
            Behaviour { state: State::Idle(0.0), t: 0.0, paused: false, rng: seed | 1, ppm, actions, last: None };
        b.reset(Stance::Stand);
        b
    }

    fn between(&mut self, (lo, hi): (f32, f32)) -> f32 {
        lo + random(&mut self.rng) * (hi - lo)
    }

    /**
    Starts over from `stance`, which something else put her in: sitting stays seated for a while, anything
    else idles.
    */
    pub fn reset(&mut self, stance: Stance) {
        self.state = if stance == Stance::Sit {
            State::Sit(self.t + self.between(SIT_FOR))
        } else {
            State::Idle(self.t + self.between(IDLE))
        };
    }

    /// Whether she is walking, which needs the full frame rate.
    pub fn moving(&self) -> bool {
        !self.paused && matches!(self.state, State::Move { .. })
    }

    /// Advances `dt` seconds.
    pub fn update(&mut self, dt: f32, ctx: &Ctx) -> Step {
        let rest = rest(ctx.edge);
        self.paused = ctx.hovered;
        if ctx.hovered {
            /*
            Stop where she is; a walk ramps up again when she carries on.
            An idle action fades out and carries on after.
            */
            return match &mut self.state {
                State::Sit(_) => still(Stance::Sit),
                State::Move { since, .. } => {
                    *since = self.t;
                    still(rest)
                }
                State::Idle(_) | State::Act { .. } => still(rest),
            };
        }
        self.t += dt;
        let t = self.t;
        match self.state {
            State::Idle(until) if t >= until => self.choose(ctx),
            State::Idle(_) => still(rest),
            State::Sit(until) if t >= until => {
                self.state = State::Idle(t + self.between(IDLE));
                still(rest)
            }
            State::Sit(_) => still(Stance::Sit),
            State::Act { until, .. } if t >= until => {
                self.state = State::Idle(t + self.between(IDLE));
                still(rest)
            }
            State::Act { clip, .. } => Step { action: Some(clip), ..still(rest) },
            State::Move { dir, left, since } => {
                let speed = WALK_SPEED * self.ppm;
                let room = (if dir < 0.0 { ctx.room.0 } else { ctx.room.1 } - EDGE_MARGIN).max(0.0);
                let left = left.min(room);
                /*
                Speeds up over a transition, and slows to a stop over the distance a transition covers at half
                speed, as a constant deceleration does.
                */
                let start = ((t - since) / TRANSITION).min(1.0) as f64;
                let stop = (left / (speed * TRANSITION as f64 / 2.0)).sqrt().min(1.0);
                let d = (speed * start.min(stop) * dt as f64).min(left);
                let left = left - d;
                if left < 0.5 {
                    self.state = State::Idle(t + self.between(IDLE));
                    return Step { moved: d * dir, ..still(rest) };
                }
                self.state = State::Move { dir, left, since };
                Step { moved: d * dir, ..still(walk(dir)) }
            }
        }
    }

    /**
    Idling is over: on a bottom edge walk, play an idle action or sit; in mid-air play an idle action; on any
    other edge keep holding on.
    */
    fn choose(&mut self, ctx: &Ctx) -> Step {
        let t = self.t;
        let r = random(&mut self.rng);
        match ctx.edge {
            None => return self.act(rest(ctx.edge)),
            Some(Edge::Bottom) if r < WALK_SHARE => {}
            Some(Edge::Bottom) if r < WALK_SHARE + ACT_SHARE => return self.act(Stance::Stand),
            Some(Edge::Bottom) => {
                self.state = State::Sit(t + self.between(SIT_FOR));
                return still(Stance::Sit);
            }
            Some(_) => {
                self.state = State::Idle(t + self.between(IDLE));
                return still(rest(ctx.edge));
            }
        }
        let range = WALK_DISTANCE;
        let room = ((ctx.room.0 - EDGE_MARGIN).max(0.0), (ctx.room.1 - EDGE_MARGIN).max(0.0));
        let ahead = |dir: f64| if dir < 0.0 { room.0 } else { room.1 };
        let mut dir = if random(&mut self.rng) < 0.5 { -1.0 } else { 1.0 };
        // Too close to the end ahead: turn back.
        if ahead(dir) < range.0 {
            dir = -dir;
        }
        let want = range.0 + random(&mut self.rng) as f64 * (range.1 - range.0);
        let left = want.min(ahead(dir));
        if left < 1.0 {
            self.state = State::Idle(t + self.between(IDLE));
            return still(rest(ctx.edge));
        }
        self.state = State::Move { dir, left, since: t };
        still(walk(dir))
    }

    /// Starts a random idle action other than the last one, resting in `rest`; with none to play, idles on.
    fn act(&mut self, rest: Stance) -> Step {
        let t = self.t;
        let choices = self.actions - self.last.map_or(0, |_| 1).min(self.actions);
        if choices == 0 {
            self.state = State::Idle(t + self.between(IDLE));
            return still(rest);
        }
        let mut clip = ((random(&mut self.rng) * choices as f32) as usize).min(choices - 1);
        // Skip over the last one.
        if self.last.is_some_and(|l| clip >= l) {
            clip += 1;
        }
        self.last = Some(clip);
        self.state = State::Act { until: t + ACTION_FADE + ACTION_HOLD, clip };
        Step { action: Some(clip), ..still(rest) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PPM: f64 = 312.0;
    const ACTIONS: usize = 18;
    const DT: f32 = 1.0 / 60.0;

    /// She stands at `x` on a bottom edge from 0 to `end`, with no width of her own.
    fn bottom(x: f64, end: f64) -> Ctx {
        Ctx { edge: Some(Edge::Bottom), hovered: false, room: (x, end - x) }
    }

    #[test]
    fn walks_acts_and_sits_in_their_shares() {
        let n = 3000;
        let (mut walks, mut acts) = (0, 0);
        for seed in 0..n {
            let mut b = Behaviour::new(seed, PPM, ACTIONS);
            match b.update(IDLE.1 + 0.1, &bottom(1000.0, 2000.0)) {
                Step { stance: Stance::Walk(_), .. } => walks += 1,
                Step { stance: Stance::Stand, action: Some(_), .. } => acts += 1,
                Step { stance: Stance::Sit, .. } => {}
                s => panic!("{s:?}"),
            }
        }
        let share = |k: i32| k as f32 / n as f32;
        assert!((share(walks) - WALK_SHARE).abs() < 0.04, "{}", share(walks));
        assert!((share(acts) - ACT_SHARE).abs() < 0.04, "{}", share(acts));
    }

    #[test]
    fn mid_air_acts_without_repeats() {
        let mid_air = Ctx { edge: None, hovered: false, room: (0.0, 0.0) };
        let mut b = Behaviour::new(11, PPM, ACTIONS);
        let mut started = Vec::new();
        let mut last = None;
        for _ in 0..60 * 600 {
            let step = b.update(DT, &mid_air);
            assert_eq!((step.stance, step.moved), (Stance::Stand, 0.0));
            if step.action.is_some() && step.action != last {
                started.push(step.action.unwrap());
            }
            last = step.action;
        }
        // Ten minutes of 8 to 20 s idles and 11 s actions: about twenty actions.
        assert!(started.len() >= 15, "{started:?}");
        assert!(started.windows(2).all(|w| w[0] != w[1]), "{started:?}");
        assert!(started.iter().all(|&c| c < ACTIONS));
    }

    #[test]
    fn hover_fades_an_action_and_resumes_it() {
        let mut b = Behaviour::new(5, PPM, ACTIONS);
        b.state = State::Act { until: 5.0, clip: 4 };
        let ctx = |hovered| Ctx { edge: Some(Edge::Bottom), hovered, room: (1000.0, 1000.0) };
        assert_eq!(b.update(DT, &ctx(false)).action, Some(4));
        for _ in 0..600 {
            assert_eq!(b.update(DT, &ctx(true)).action, None);
        }
        assert_eq!(b.update(DT, &ctx(false)).action, Some(4));
    }

    #[test]
    fn walks_stay_inside_the_stretch_and_turn_back() {
        let end = 900.0;
        for seed in 0..40 {
            let mut b = Behaviour::new(seed, PPM, ACTIONS);
            // Starting 30 px from the right end, the first walk goes left.
            let mut x = end - 30.0;
            let mut first = None;
            for _ in 0..60 * 600 {
                let step = b.update(DT, &bottom(x, end));
                x += step.moved;
                assert!(x >= EDGE_MARGIN - 1e-6 && x <= end - EDGE_MARGIN + 1e-6, "seed {seed}: {x}");
                if step.moved != 0.0 {
                    first.get_or_insert(step.moved);
                    // Never faster than her walking speed.
                    assert!(step.moved.abs() <= WALK_SPEED * PPM * DT as f64 + 1e-9);
                }
            }
            assert!(first.is_some_and(|m| m < 0.0), "seed {seed}: {first:?}");
        }
    }

    #[test]
    fn hover_pauses_and_resumes() {
        let mut b = Behaviour::new(7, PPM, ACTIONS);
        let mut x = 500.0;
        b.state = State::Move { dir: 1.0, left: 300.0, since: 0.0 };
        for _ in 0..30 {
            x += b.update(DT, &bottom(x, 2000.0)).moved;
        }
        let State::Move { left, .. } = b.state else { panic!("{:?}", b.state) };
        let paused_at = x;
        for _ in 0..120 {
            let step = b.update(DT, &Ctx { hovered: true, ..bottom(x, 2000.0) });
            assert_eq!(step, still(Stance::Stand));
            assert!(!b.moving());
        }
        while matches!(b.state, State::Move { .. }) {
            let step = b.update(DT, &bottom(x, 2000.0));
            x += step.moved;
        }
        assert!((x - paused_at - left).abs() < 0.5 + 1e-9, "{x} {paused_at} {left}");
        assert!((x - 800.0).abs() < 0.5 + 1e-9, "{x}");
    }

    #[test]
    fn side_edges_only_idle() {
        let mut b = Behaviour::new(3, PPM, ACTIONS);
        let ctx = Ctx { edge: Some(Edge::Left), hovered: false, room: (500.0, 500.0) };
        for _ in 0..60 * 120 {
            assert_eq!(b.update(DT, &ctx), still(Stance::Cling(Side::Left)));
        }
    }
}
