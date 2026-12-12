//! What she does by herself on an edge: on a bottom edge she idles, walks and sits; on a side edge she idles and
//! climbs, landing on a bottom edge below. The pointer over her pauses it all.

use crate::{
    motion::animation::TRANSITION,
    avatar::expression::random,
    desktop::geometry::Edge,
    motion::stance::{Side, Stance},
};

/// Seconds she idles before doing something.
const IDLE: (f32, f32) = (8.0, 20.0);
/// Share of choices on a bottom edge that are walks; the rest sit her down.
const WALK_SHARE: f32 = 0.7;
/// How far one walk goes, in logical pixels.
const WALK_DISTANCE: (f64, f64) = (150.0, 600.0);
/// Walking speed in metres per second.
const WALK_SPEED: f64 = 0.5;
/// Seconds she stays sitting.
const SIT_FOR: (f32, f32) = (20.0, 60.0);
/// How far one climb goes, in logical pixels.
const CLIMB_DISTANCE: (f64, f64) = (100.0, 400.0);
/// Climbing speed in metres per second.
const CLIMB_SPEED: f64 = 0.2;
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
    /// Walking or climbing: `dir` is -1 towards the start of the edge (left, up) and 1 towards its end, `left` is
    /// how many pixels remain, and `since` is when she started or last resumed.
    Move { dir: f64, left: f64, since: f32 },
}

/// Where she is, as the behaviour needs it.
pub struct Ctx {
    pub edge: Edge,
    pub hovered: bool,
    /// Pixels from her outline to each end of the edge's outer stretch: towards its start, then its end.
    pub room: (f64, f64),
    /// Whether an outer bottom edge continues where a side edge's stretch ends.
    pub floor: bool,
}

/// What to do this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub stance: Stance,
    /// Pixels to move along the edge, signed as `State::Move::dir`.
    pub moved: f64,
    /// She lets go of a side edge and lands standing on the bottom edge below.
    pub land: bool,
}

pub struct Behaviour {
    state: State,
    /// Her own clock, which stops while she is paused.
    t: f32,
    paused: bool,
    rng: u64,
    /// Logical pixels per metre.
    ppm: f64,
}

/// The stance she rests in on `edge`.
fn rest(edge: Edge) -> Stance {
    match edge {
        Edge::Bottom => Stance::Stand,
        Edge::Top => Stance::Hang,
        Edge::Left => Stance::Cling(Side::Left),
        Edge::Right => Stance::Cling(Side::Right),
    }
}

/// The stance she moves along `edge` in, towards `dir`.
fn moving(edge: Edge, dir: f64) -> Stance {
    match edge {
        Edge::Bottom | Edge::Top => Stance::Walk(if dir < 0.0 { Side::Left } else { Side::Right }),
        Edge::Left => Stance::Climb(Side::Left),
        Edge::Right => Stance::Climb(Side::Right),
    }
}

fn still(stance: Stance) -> Step {
    Step { stance, moved: 0.0, land: false }
}

impl Behaviour {
    pub fn new(seed: u64, ppm: f64) -> Behaviour {
        let mut b = Behaviour { state: State::Idle(0.0), t: 0.0, paused: false, rng: seed | 1, ppm };
        b.reset(Stance::Stand);
        b
    }

    fn between(&mut self, (lo, hi): (f32, f32)) -> f32 {
        lo + random(&mut self.rng) * (hi - lo)
    }

    /// Starts over from `stance`, which something else put her in: sitting stays seated for a while, anything
    /// else idles.
    pub fn reset(&mut self, stance: Stance) {
        self.state = if stance == Stance::Sit {
            State::Sit(self.t + self.between(SIT_FOR))
        } else {
            State::Idle(self.t + self.between(IDLE))
        };
    }

    /// Whether she is walking or climbing, which needs the full frame rate.
    pub fn moving(&self) -> bool {
        !self.paused && matches!(self.state, State::Move { .. })
    }

    /// Advances `dt` seconds on an edge.
    pub fn update(&mut self, dt: f32, ctx: &Ctx) -> Step {
        let rest = rest(ctx.edge);
        self.paused = ctx.hovered;
        if ctx.hovered {
            // Stop where she is; a walk ramps up again when she carries on.
            return match &mut self.state {
                State::Sit(_) => still(Stance::Sit),
                State::Move { since, .. } => {
                    *since = self.t;
                    still(rest)
                }
                State::Idle(_) => still(rest),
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
            State::Move { dir, left, since } => {
                let climbing = matches!(ctx.edge, Edge::Left | Edge::Right);
                let speed = if climbing { CLIMB_SPEED } else { WALK_SPEED } * self.ppm;
                let room = (if dir < 0.0 { ctx.room.0 } else { ctx.room.1 } - EDGE_MARGIN).max(0.0);
                let left = left.min(room);
                // Speeds up over a transition, and slows to a stop over the distance a transition covers at half
                // speed, as a constant deceleration does.
                let start = ((t - since) / TRANSITION).min(1.0) as f64;
                let stop = (left / (speed * TRANSITION as f64 / 2.0)).sqrt().min(1.0);
                let d = (speed * start.min(stop) * dt as f64).min(left);
                let left = left - d;
                if left < 0.5 {
                    self.state = State::Idle(t + self.between(IDLE));
                    let land = climbing && dir > 0.0 && ctx.floor && room - d < 1.0;
                    return Step { stance: if land { Stance::Stand } else { rest }, moved: d * dir, land };
                }
                self.state = State::Move { dir, left, since };
                Step { stance: moving(ctx.edge, dir), moved: d * dir, land: false }
            }
        }
    }

    /// Idling is over: walk or sit on a bottom edge, climb on a side edge, keep hanging from a top edge.
    fn choose(&mut self, ctx: &Ctx) -> Step {
        let t = self.t;
        let range = match ctx.edge {
            Edge::Bottom if random(&mut self.rng) >= WALK_SHARE => {
                self.state = State::Sit(t + self.between(SIT_FOR));
                return still(Stance::Sit);
            }
            Edge::Bottom => WALK_DISTANCE,
            Edge::Left | Edge::Right => CLIMB_DISTANCE,
            Edge::Top => {
                self.state = State::Idle(t + self.between(IDLE));
                return still(rest(ctx.edge));
            }
        };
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
        Step { stance: moving(ctx.edge, dir), moved: 0.0, land: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PPM: f64 = 312.0;
    const DT: f32 = 1.0 / 60.0;

    /// She stands at `x` on a bottom edge from 0 to `end`, with no width of her own.
    fn bottom(x: f64, end: f64) -> Ctx {
        Ctx { edge: Edge::Bottom, hovered: false, room: (x, end - x), floor: false }
    }

    #[test]
    fn walks_and_sits_in_their_shares() {
        let (mut walks, mut sits) = (0, 0);
        for seed in 0..2000 {
            let mut b = Behaviour::new(seed, PPM);
            match b.update(IDLE.1 + 0.1, &bottom(1000.0, 2000.0)).stance {
                Stance::Walk(_) => walks += 1,
                Stance::Sit => sits += 1,
                s => panic!("{s:?}"),
            }
        }
        let share = walks as f64 / (walks + sits) as f64;
        assert!((share - WALK_SHARE as f64).abs() < 0.04, "{share}");
    }

    #[test]
    fn walks_stay_inside_the_stretch_and_turn_back() {
        let end = 900.0;
        for seed in 0..40 {
            let mut b = Behaviour::new(seed, PPM);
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
        let mut b = Behaviour::new(7, PPM);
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
    fn climb_down_lands_on_a_floor() {
        for floor in [true, false] {
            let mut b = Behaviour::new(3, PPM);
            // On a left edge, 250 px of room below her.
            let mut y = 0.0;
            b.state = State::Move { dir: 1.0, left: 1000.0, since: 0.0 };
            let ctx = |y: f64| Ctx { edge: Edge::Left, hovered: false, room: (500.0 + y, 250.0 - y), floor };
            let last = loop {
                let step = b.update(DT, &ctx(y));
                y += step.moved;
                if step.stance != Stance::Climb(Side::Left) {
                    break step;
                }
            };
            assert!((y - (250.0 - EDGE_MARGIN)).abs() < 0.5 + 1e-9, "{y}");
            let want = if floor { Stance::Stand } else { Stance::Cling(Side::Left) };
            assert_eq!((last.stance, last.land), (want, floor));
        }
    }
}
