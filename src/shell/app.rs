use std::{
    collections::HashMap,
    ffi::c_void,
    os::unix::net::UnixDatagram,
    path::PathBuf,
    ptr::NonNull,
    time::{Duration, Instant},
};

use glam::{Vec2, Vec3};
use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData, Region},
    output::OutputState,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::SeatState,
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShell, LayerSurface},
    },
};
use wayland_client::{
    QueueHandle,
    protocol::{wl_output::WlOutput, wl_pointer::WlPointer},
};

use crate::{
    avatar::expression::Face,
    avatar::skeleton::Skeleton,
    desktop::behaviour::{Behaviour, Ctx, SETTLE},
    desktop::geometry::{Align, Place, Rect, Silhouette, on_edge, stretch},
    desktop::hyprland,
    motion::animation::{Animator, Stances, TRANSITION},
    motion::physics::Physics,
    motion::stance::{Side, Stance},
    render::{Renderer, Target},
    shell::saved::Saved,
    shell::surface::{output_areas, set_margin},
};

const LOOK_DISTANCE: f32 = 0.6; // m before the head; smaller turns more
pub const IDLE_FRAME: Duration = Duration::from_millis(33); // 30 fps when idle
const CURSOR_IDLE: Duration = Duration::from_secs(5); // still this long: stop looking at it
const CURSOR_POLL: Duration = Duration::from_millis(50); // shortest gap between Hyprland cursor queries, unless held
const REFRESH_SLACK: Duration = Duration::from_millis(20); // a draw due sooner waits for a frame callback
const CALLBACK_EARLY: Duration = Duration::from_millis(4); // a callback this early draws, so `max_fps` doesn't slip a refresh

pub const SNAP_HOLD: Duration = Duration::from_millis(400); // held this long to attach
pub const UNSNAP_COOLDOWN: Duration = Duration::from_millis(300); // before attaching again
pub const SIT_SNAP: f64 = 40.0; // px from seat to edge to attach
pub const UNSNAP: f64 = 50.0; // px pull to lift off
pub const SNAP: f64 = 40.0; // px from feet to edge to land

pub const ZOOM_STEP: f64 = 0.05; // per notch; half ME's `scrollSensitivity`
pub const NOTCH: f64 = 15.0; // `wl_pointer` axis units
pub const ZOOM_MIN: f64 = 0.5;
pub const ZOOM_MAX: f64 = 2.0;

/// `v` to the nearest `ZOOM_STEP`, clamped to `ZOOM_MIN..=ZOOM_MAX`; to hundredths so it prints cleanly.
pub fn round_scale(v: f64) -> f64 {
    ((v / ZOOM_STEP).round() * ZOOM_STEP * 100.0).round().clamp(ZOOM_MIN * 100.0, ZOOM_MAX * 100.0) / 100.0
}

pub const DRAG_LOCK: Duration = Duration::from_millis(300); // shortest drag; ME's `dragLockTimer`

/// What `mate visibility` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Visibility {
    Show,
    Hide,
    Toggle,
}

/// A command on `mate.sock`, from `mate scale`, `visibility`, `move`, `sit` or `info`.
#[derive(Debug, PartialEq)]
pub enum Command {
    Scale(String, f64),
    Visibility(Visibility),
    Move(Option<String>, Place), // output, else the current one
    Info,
}

/// `scale <output> <scale>`, `visibility <show|hide|toggle>`, `move [<output>] [<top|center|bottom> <left|center|right> | center | <x> <y>]` or `sit [<output>] [left|center|right|<x>]`.
pub fn parse_command(text: &str) -> Option<Command> {
    let words: Vec<&str> = text.split_whitespace().collect();
    Some(match words.as_slice() {
        ["scale", name, value] => Command::Scale((*name).into(), value.parse().ok().filter(|v: &f64| v.is_finite())?),
        ["visibility", "show"] => Command::Visibility(Visibility::Show),
        ["visibility", "hide"] => Command::Visibility(Visibility::Hide),
        ["visibility", "toggle"] => Command::Visibility(Visibility::Toggle),
        ["move", rest @ ..] => parse_move(rest)?,
        ["sit", rest @ ..] => parse_sit(rest)?,
        ["info"] => Command::Info,
        _ => return None,
    })
}

/// An integer coordinate, in logical pixels from the output's top or left.
fn px(w: &str) -> Option<Align> {
    w.parse::<i32>().ok().map(|v| Align::Px(v.into()))
}

/**
`mate sit`'s words: an output unless the first is a position, then `left`, `center`, `right` or an `x`, else
`center`.
*/
fn parse_sit(words: &[&str]) -> Option<Command> {
    let x = |w: &str| match w {
        "left" => Some(Align::Start),
        "center" => Some(Align::Middle),
        "right" => Some(Align::End),
        w => px(w),
    };
    let (output, rest) = match words {
        [w, rest @ ..] if x(w).is_none() => (Some(w.to_string()), rest),
        _ => (None, words),
    };
    let at = match rest {
        [] => Align::Middle,
        [w] => x(w)?,
        _ => return None,
    };
    Some(Command::Move(output, Place::Seat(at)))
}

/// `mate move`'s words: an output unless the first is a vertical position or an `x`, then the position or `x y`.
fn parse_move(words: &[&str]) -> Option<Command> {
    let (output, rest) = match words {
        [w, rest @ ..] if !matches!(*w, "top" | "center" | "bottom") && px(w).is_none() => (Some(w.to_string()), rest),
        _ => (None, words),
    };
    let align = |w: &str, start, end| match w {
        "center" => Some(Align::Middle),
        w if w == start => Some(Align::Start),
        w if w == end => Some(Align::End),
        _ => None,
    };
    let place = match rest {
        [] if output.is_some() => Place::Fresh,
        ["center"] => Place::At { x: Align::Middle, y: Align::Middle },
        [x, y] if px(x).is_some() => Place::At { x: px(x)?, y: px(y)? },
        [v, h] => Place::At { x: align(h, "left", "right")?, y: align(v, "top", "bottom")? },
        _ => return None,
    };
    Some(Command::Move(output, place))
}

/**
The model is held: where the pointer pressed the model, relative to its waist, and since when. Past `DRAG_LOCK` the
grab point eases to the waist.
*/
pub struct Drag {
    pub offset: (f64, f64), // pointer minus waist at press, px
    pub since: Instant,
    pub released: bool, // let go when `DRAG_LOCK` ends
}

/// A character-sized layer surface on one output.
pub struct PetSurface {
    pub target: Target, // on `surface`; drops first
    pub surface: LayerSurface,
    pub output: WlOutput,
    pub area: Rect,         // output's global rect
    pub origin: (f64, f64), // global top-left
    pub scale: i32,
    pub configured: bool,
    pub frame_pending: bool,
    pub drawn: bool, // presented once; no callbacks before
}

pub struct App {
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor: CompositorState,
    pub layer_shell: LayerShell,
    pub display: NonNull<c_void>,
    pub pointer: Option<WlPointer>,
    pub model: PathBuf,               // loaded from, for `mate info`
    pub socket: Option<UnixDatagram>, // `mate scale`, `visibility`, `move`, `sit` and `info` commands
    pub hidden: bool,                 // by `mate visibility`: cleared, click-through, not ticking

    pub pet: Option<PetSurface>,  // `None` until outputs are known
    pub grab: Option<PetSurface>, // holds the grab across outputs
    pub renderer: Renderer,

    pub size: (f64, f64),                    // px
    pub frame: (Vec3, Vec3),                 // view box on the surface
    pub pending_frame: Option<(Vec3, Vec3)>, // after the requested resize
    pub ppm: f64,                            // px/m: `base_ppm * zoom`
    pub base_ppm: f64,                       // at zoom 1
    pub zoom: f64,                           // on the current output
    pub scale: HashMap<String, f64>,         // per output name
    pub shown_ppm: f64,                      // current frame's `ppm`
    pub stances: Stances,
    pub outlines: Vec<(Silhouette, (Vec3, Vec3))>, // per stance: click outline, its box
    pub skeleton: Skeleton,
    pub animator: Animator,
    pub physics: Physics,
    pub face: Face,
    pub behaviour: Behaviour,

    pub drag: Option<Drag>,
    pub attached: Option<(f64, f64)>, // on a bottom edge; pointer where the model attached
    pub carry: (f64, f64),            // sub-pixel rest of `origin`
    pub unsnapped: Option<Instant>,
    pub motion: (f64, f64),                // px since last frame, for sway
    pub pointer_local: Option<(f64, f64)>, // look target without Hyprland
    pub last_cursor: Option<(f64, f64)>,   // for `CURSOR_IDLE`
    pub cursor_moved: Instant,
    pub cursor: Option<(f64, f64)>, // Hyprland's last answer, global px
    pub last_poll: Instant,         // of `cursor`
    pub saved: Option<Saved>,       // last written

    pub idle_frame: Duration,        // between frames when idle
    pub min_frame: Option<Duration>, // between frames at full rate and not held; `None`: every frame callback
    pub fixed_frame: bool,           // surface sized once for every stance
    pub wake: Option<Instant>,       // tick then, with no frame callback outstanding
    pub start: Instant,
    pub last_draw: Instant,
    pub last_update: Instant,
    pub exit: bool,
}

impl App {
    /// Surface-local logical pixels to the view-space point the model looks at.
    fn look_point(&self, (lx, ly): (f64, f64)) -> Vec3 {
        let (min, max) = self.frame;
        let x = min.x + (lx / self.ppm) as f32;
        let y = max.y - (ly / self.ppm) as f32;
        Vec3::new(x, y, self.animator.head_position().z + LOOK_DISTANCE)
    }

    /// A view-space point in surface-local logical pixels of `frame`.
    pub fn px_in(&self, frame: (Vec3, Vec3), p: Vec3) -> (f64, f64) {
        ((p.x - frame.0.x) as f64 * self.ppm, (frame.1.y - p.y) as f64 * self.ppm)
    }

    /// A view-space point in surface-local logical pixels of the current frame.
    pub fn px(&self, p: Vec3) -> (f64, f64) {
        self.px_in(self.frame, p)
    }

    /// Surface size in logical pixels for `frame`.
    pub fn size_of(&self, (min, max): (Vec3, Vec3)) -> (f64, f64) {
        let px = |m: f32| (m as f64 * self.ppm - 1e-3).ceil(); // less a hair keeps fitted sizes
        (px(max.x - min.x), px(max.y - min.y))
    }

    /// `stance`'s outline box in surface-local logical pixels.
    pub fn outline_rect(&self, stance: Stance) -> Rect {
        let (min, max) = self.outlines[stance.index()].1;
        let (x0, y0) = self.px(Vec3::new(min.x, max.y, 0.0));
        let (x1, y1) = self.px(Vec3::new(max.x, min.y, 0.0));
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    /**
    The point that places `stance` on an output: its contact's height, on the hips' line. The contact alone is the
    lowest vertex, off to one side, and the outline box is lopsided, so neither centres the body.
    */
    pub fn anchor(&self, stance: Stance) -> Vec3 {
        let mut p = self.stances.contacts[stance.index()];
        if let Some(hips) = self.skeleton.bone("hips") {
            p.x = self.skeleton.position(&self.stances.poses[stance.index()], hips).x;
        }
        p
    }

    /// Tells the physics the surface moved by `(dx, dy)` logical pixels.
    pub fn surface_moved(&mut self, (dx, dy): (f64, f64)) {
        let metres = (1.0 / self.ppm) as f32;
        self.physics.shift(Vec3::new(dx as f32, -dy as f32, 0.0) * metres);
        self.motion = (self.motion.0 + dx, self.motion.1 + dy);
    }

    /**
    Sets the model's size, clamped to `ZOOM_MIN..=ZOOM_MAX`, and keeps it as its output's zoom; the next `tick`
    resizes the surface.
    */
    pub fn set_zoom(&mut self, zoom: f64) {
        // Rounded to hundredths, so float error from steps doesn't pile up
        self.zoom = ((zoom * 100.0).round() / 100.0).clamp(ZOOM_MIN, ZOOM_MAX);
        self.ppm = self.base_ppm * self.zoom;
        self.behaviour.ppm = self.ppm;
        if let Some(name) = self.pet.as_ref().and_then(|p| self.output_state.info(&p.output)?.name) {
            self.scale.insert(name, self.zoom);
        }
    }

    /**
    Runs a command from `mate.sock`, returning the reply for its sender: `scale` sets an output's scale, at once if
    the model is on it, and replies nothing; `visibility` shows or hides the model and replies `shown` or `hidden`;
    `move` puts the model on an output and replies its name, or `no output <name>`; `info` replies `info()`.
    */
    pub fn command(&mut self, qh: &QueueHandle<Self>, text: &str) -> Option<String> {
        let Some(command) = parse_command(text) else {
            log::warn!("bad command: {text}");
            return None;
        };
        match command {
            Command::Scale(name, value) => {
                let value = round_scale(value);
                log::info!("scale of {name} set to {value}");
                self.scale.insert(name.clone(), value);
                if self.pet.as_ref().and_then(|p| self.output_state.info(&p.output)?.name) == Some(name) {
                    self.set_zoom(value);
                    // Resize without waiting for an idle frame.
                    self.wake = Some(Instant::now());
                }
                None
            }
            Command::Visibility(v) => {
                self.set_hidden(match v {
                    Visibility::Show => false,
                    Visibility::Hide => true,
                    Visibility::Toggle => !self.hidden,
                });
                Some(if self.hidden { "hidden" } else { "shown" }.into())
            }
            Command::Move(name, place) => {
                let outputs = output_areas(&self.output_state);
                let current = self.pet.as_ref().map(|p| &p.output);
                let name_of = |o| self.output_state.info(o).and_then(|i| i.name);
                let i = outputs.iter().position(|(o, _)| match &name {
                    Some(n) => name_of(o).as_ref() == Some(n),
                    None => Some(o) == current,
                });
                let Some(i) = i else { return Some(format!("no output {}", name.unwrap_or_default())) };
                let moved = name_of(&outputs[i].0).unwrap_or_default();
                Some(if self.place(qh, &outputs, i, place) {
                    moved
                } else {
                    format!("no outer bottom edge there on {moved}")
                })
            }
            Command::Info => Some(self.info()),
        }
    }

    /**
    `model`, `output`, `position` and `stance` lines, `key: value`. The position is where `mate move` and `mate sit`
    take it: the contact under the hips, in logical pixels from the output's top left, so `mate move <x> <y>` puts
    the model back there.
    */
    pub fn info(&self) -> String {
        let mut lines = vec![format!("model: {}", self.model.display())];
        if let Some(pet) = &self.pet {
            let output = self.output_state.info(&pet.output).and_then(|i| i.name).unwrap_or_default();
            let a = self.px(self.anchor(self.animator.stance()));
            let x = pet.origin.0 + self.carry.0 + a.0 - pet.area.x;
            let y = pet.origin.1 + self.carry.1 + a.1 - pet.area.y;
            lines.push(format!("output: {output}"));
            lines.push(format!("position: {} {}", x.round() as i64, y.round() as i64));
        }
        let stance = match self.animator.stance() {
            Stance::Stand => "stand",
            Stance::Lifted => "lifted",
            Stance::Sit => "sit",
            Stance::Walk(Side::Left) => "walk left",
            Stance::Walk(Side::Right) => "walk right",
        };
        lines.push(format!("stance: {stance}"));
        lines.join("\n")
    }

    /**
    Hides the model: drops any drag, presents a transparent frame with an empty input region, and stops ticking.
    Showing draws it again where it was.
    */
    pub fn set_hidden(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        self.hidden = hidden;
        log::info!("model {}", if hidden { "hidden" } else { "shown" });
        if hidden {
            // The grab dies with the input region; as in `rehome`.
            self.drag = None;
            self.grab = None;
            self.face.release();
            self.wake = None;
            let Some(pet) = &self.pet else { return };
            if let Ok(empty) = Region::new(&self.compositor) {
                pet.surface.set_input_region(Some(empty.wl_region()));
            }
            // Presenting commits the empty input region along with the transparent frame.
            if pet.configured {
                self.renderer.clear(&pet.target);
            } else {
                pet.surface.commit();
            }
        } else {
            let now = Instant::now();
            // No catching up on the time spent hidden.
            self.last_update = now;
            self.last_draw = now;
            self.wake = Some(now);
            let Some(pet) = &self.pet else { return };
            self.update_input_region(pet);
            self.pet.as_mut().unwrap().drawn = false;
        }
    }

    /// `output`'s own zoom; one not seen before takes the current zoom, so the model doesn't jump on a first visit.
    pub fn output_zoom(&mut self, output: &WlOutput) -> f64 {
        let Some(name) = self.output_state.info(output).and_then(|i| i.name) else { return self.zoom };
        *self.scale.entry(name).or_insert(self.zoom)
    }

    /// Starts easing into `stance` over `duration` seconds; the click-through outline changes at once.
    pub fn set_stance(&mut self, stance: Stance, duration: f32) {
        if stance == self.animator.stance() {
            return;
        }
        self.animator.set_stance(stance, duration);
        if let Some(pet) = &self.pet {
            self.update_input_region(pet);
        }
    }

    /// Whether anything moves, so frames are drawn at the full rate rather than `idle_frame`.
    fn full_rate(&self) -> bool {
        self.drag.is_some()
            || !self.animator.settled()
            || self.physics.moving()
            || self.face.transitioning()
            || self.behaviour.moving()
    }

    /// When the next frame is due; held or changing stance, at every frame callback.
    fn next_draw(&self, full_rate: bool) -> Instant {
        let gap = match (full_rate, self.drag.is_some() || self.animator.eased() < 1.0) {
            (false, _) => self.idle_frame,
            (true, true) => Duration::ZERO,
            (true, false) => self.min_frame.unwrap_or(Duration::ZERO),
        };
        self.last_draw + gap
    }

    /// Called from the current surface's frame callback, after its first configure and at `wake`.
    pub fn tick(&mut self, qh: &QueueHandle<Self>) {
        self.wake = None;
        if self.hidden {
            return;
        }
        let now = Instant::now();
        let held = self.drag.as_ref().is_some_and(|d| !d.released);
        let due = self.pet.as_ref().is_some_and(|p| !p.drawn) || now >= self.next_draw(self.full_rate());
        /*
        Held, every tick: pointer events stop once the cursor outruns the outline or crosses a monitor. Otherwise only
        on ticks that draw, and at most every `CURSOR_POLL`; each query is a round trip to Hyprland.
        */
        if held || (due && now - self.last_poll >= CURSOR_POLL) {
            self.cursor = hyprland::cursor_pos().map(|(x, y)| (x as f64, y as f64));
            self.last_poll = now;
        }
        let cursor = self.cursor;
        if held && let Some(c) = cursor {
            self.drag_to(qh, c);
        }
        let Some(pet) = &self.pet else { return };
        if !pet.configured || pet.frame_pending {
            return;
        }
        let origin = pet.origin;
        let local = match cursor {
            Some((x, y)) => pet.area.contains(x, y).then(|| (x - origin.0, y - origin.1)),
            None => self.pointer_local,
        };
        // A cursor left still is no longer looked at, until it moves again.
        let seen = cursor.or(self.pointer_local);
        if seen != self.last_cursor {
            self.last_cursor = seen;
            self.cursor_moved = Instant::now();
        }
        let local = local.filter(|_| self.cursor_moved.elapsed() < CURSOR_IDLE);
        let target = local.map(|l| self.look_point(l));
        self.animator.look_at(target);

        if self.pending_frame.is_some() {
            // Waiting for the configure that brings the new size; it draws.
            return;
        }
        let want = if self.fixed_frame {
            self.stances.surface_frame()
        } else {
            let covered = self.animator.covered();
            let mut want = self.stances.frame(covered);
            // Standing keeps room for idle actions, so starting one never resizes the surface.
            if self.animator.action_shown() || covered.contains(&Stance::Stand) {
                want = (want.0.min(self.stances.acting.0), want.1.max(self.stances.acting.1));
            }
            want
        };
        let want = self.fit(want);
        if (want != self.frame || self.shown_ppm != self.ppm) && !self.resize_frame(want) {
            return;
        }

        if self.drag.as_ref().is_some_and(|d| d.released && d.since.elapsed() >= DRAG_LOCK) {
            self.release(qh);
        }
        let now = Instant::now();
        let next = self.next_draw(self.full_rate());
        let pet = self.pet.as_mut().unwrap();
        if pet.drawn && next > now + REFRESH_SLACK {
            // Not due within a refresh: no frame callback, so no wakeup at every vblank; the main loop ticks at `wake`.
            self.wake = Some(next);
            return;
        }
        let surface = pet.surface.wl_surface();
        surface.frame(qh, FrameCallbackData(surface.clone()));
        pet.frame_pending = true;
        if pet.drawn && now + CALLBACK_EARLY < next {
            // Due within a refresh; just ask to be woken at the next one.
            pet.surface.commit();
            return;
        }

        let dt = (now - self.last_update).as_secs_f32().min(0.1);
        let velocity = Vec2::new(self.motion.0 as f32, self.motion.1 as f32) / dt.max(1e-3);
        self.motion = (0.0, 0.0);
        let moved = self.behave(dt);
        self.animator.update(dt, velocity, (moved.abs() / self.ppm) as f32);
        // Margins are committed with the frame drawn below.
        self.follow_edge(moved);
        self.face.update(dt);
        self.last_update = now;
        self.last_draw = now;
        self.physics.rebase(&self.animator.physics_bases());
        let mut pose = self.animator.pose(&self.skeleton, (now - self.start).as_secs_f32());
        self.physics.step(dt, &self.skeleton.world(&pose));
        self.physics.apply(&mut pose);
        self.renderer.update_joints(&self.skeleton.joint_matrices(&pose));
        self.renderer.update_morphs(&self.face.morph_weights());
        // The frame request is committed together with the buffer by `present`.
        let pet = self.pet.as_mut().unwrap();
        self.renderer.draw(&pet.target);
        pet.drawn = true;
        self.save();
    }

    /**
    Saves the model's output, position and stance once it rests somewhere new: not held, walking, changing stance
    or playing an idle action, all of which move it.
    */
    fn save(&mut self) {
        let stance = self.animator.stance();
        let resting = matches!(stance, Stance::Stand | Stance::Sit);
        if !resting
            || self.drag.is_some()
            || self.behaviour.moving()
            || self.animator.eased() < 1.0
            || self.animator.action_shown()
        {
            return;
        }
        let Some(pet) = &self.pet else { return };
        let Some(output) = self.output_state.info(&pet.output).and_then(|i| i.name) else { return };
        let w = self.px(self.stances.waist);
        let mut waist = (pet.origin.0 + self.carry.0 + w.0, pet.origin.1 + self.carry.1 + w.1); // carry: no drift
        // Across the edge only the edge counts: a sit clip moves its seat, and with it the surface, all the time.
        if self.attached.is_some() {
            waist.1 = pet.area.y + pet.area.h;
        }
        let saved = Saved { output, waist, attached: self.attached.is_some(), stance, scale: self.scale.clone() };
        if self.saved.as_ref() != Some(&saved) {
            saved.store();
            self.saved = Some(saved);
        }
    }

    /**
    Runs the behaviour while the model is not held, on an edge or in mid-air: sets its stance and idle action, and
    returns how many pixels the model moves along the edge this frame.
    */
    fn behave(&mut self, dt: f32) -> f64 {
        if self.drag.is_some() {
            return 0.0;
        }
        let attached = self.attached.is_some();
        let room = if attached { self.room() } else { (0.0, 0.0) };
        let step = self.behaviour.update(dt, &Ctx { attached, hovered: self.pointer_local.is_some(), room });
        if step.action.is_some() && !self.animator.acting() {
            log::debug!("idle action {:?}, attached {attached}", step.action);
        }
        self.animator.act(step.action);
        if step.stance != self.animator.stance() {
            log::debug!("{:?} to {:?}, attached {attached}", self.animator.stance(), step.stance);
        }
        let sitting = self.animator.stance() == Stance::Sit || step.stance == Stance::Sit;
        self.set_stance(step.stance, if sitting { SETTLE } else { TRANSITION });
        step.moved
    }

    /// Pixels from the model's outline to each end of the bottom edge's outer stretch the model is on.
    fn room(&self) -> (f64, f64) {
        let none = (0.0, 0.0);
        let Some(pet) = &self.pet else { return none };
        let outputs = output_areas(&self.output_state);
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let Some(i) = outputs.iter().position(|(o, _)| *o == pet.output) else { return none };
        let origin = (pet.origin.0 + self.carry.0, pet.origin.1 + self.carry.1);
        let r = self.outline_rect(self.animator.stance());
        let contact = self.px(self.animator.contact());
        let (lo, hi) = (origin.0 + r.x, origin.0 + r.x + r.w);
        let Some((start, end)) = stretch(&areas, i, origin.0 + contact.0) else { return none };
        (lo - start, end - hi)
    }

    /**
    On an edge and not held: moves the model `moved` pixels along it, keeping its contact on it as it eases between
    stances.
    */
    fn follow_edge(&mut self, moved: f64) {
        let (Some(_), None, Some(pet)) = (self.attached, &self.drag, &self.pet) else { return };
        let old = pet.origin;
        let exact = (old.0 + self.carry.0 + moved, old.1 + self.carry.1);
        let placed = on_edge(pet.area, self.px(self.animator.contact()), exact);
        let pet = self.pet.as_mut().unwrap();
        if (placed.0.round(), placed.1.round()) != old {
            set_margin(pet, placed);
        }
        self.carry = (placed.0 - pet.origin.0, placed.1 - pet.origin.1);
        let new = pet.origin;
        self.surface_moved((new.0 - old.0, new.1 - old.1));
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_rounds_to_steps_within_range() {
        assert_eq!(round_scale(1.63), 1.65);
        assert_eq!(round_scale(1.62), 1.6);
        assert_eq!(round_scale(1.1000000000000003), 1.1);
        assert_eq!(round_scale(3.0), ZOOM_MAX);
        assert_eq!(round_scale(0.1), ZOOM_MIN);
    }

    #[test]
    fn commands_parse_by_verb() {
        assert_eq!(parse_command("scale DP-1 1.25"), Some(Command::Scale("DP-1".into(), 1.25)));
        assert_eq!(parse_command("visibility toggle\n"), Some(Command::Visibility(Visibility::Toggle)));
        assert_eq!(parse_command("visibility hide"), Some(Command::Visibility(Visibility::Hide)));
        assert_eq!(parse_command("visibility show"), Some(Command::Visibility(Visibility::Show)));
        assert_eq!(parse_command("DP-1 1.25"), None);
        assert_eq!(parse_command("scale DP-1 nan"), None);
        assert_eq!(parse_command("scale DP-1 1 2"), None);
        assert_eq!(parse_command("visibility maybe"), None);
        assert_eq!(parse_command("visibility show now"), None);
        assert_eq!(parse_command("info"), Some(Command::Info));
        assert_eq!(parse_command("info now"), None);
        assert_eq!(parse_command(""), None);
    }

    #[test]
    fn move_parses_output_and_position() {
        let at = |x, y| Place::At { x, y };
        let mv = |o: Option<&str>, p| Some(Command::Move(o.map(Into::into), p));
        assert_eq!(parse_command("move DP-1"), mv(Some("DP-1"), Place::Fresh));
        assert_eq!(parse_command("move top left"), mv(None, at(Align::Start, Align::Start)));
        assert_eq!(parse_command("move DP-1 bottom center"), mv(Some("DP-1"), at(Align::Middle, Align::End)));
        assert_eq!(parse_command("move center"), mv(None, at(Align::Middle, Align::Middle)));
        assert_eq!(parse_command("move center right"), mv(None, at(Align::End, Align::Middle)));
        assert_eq!(parse_command("move"), None);
        assert_eq!(parse_command("move left top"), None);
        assert_eq!(parse_command("move top"), None);
        assert_eq!(parse_command("move DP-1 top left now"), None);
        assert_eq!(parse_command("move 100 -20"), mv(None, at(Align::Px(100.0), Align::Px(-20.0))));
        assert_eq!(parse_command("move DP-1 0 1080"), mv(Some("DP-1"), at(Align::Px(0.0), Align::Px(1080.0))));
        assert_eq!(parse_command("move 100"), None);
        assert_eq!(parse_command("move 100 top"), None);
        assert_eq!(parse_command("move 1.5 2"), None);
    }

    #[test]
    fn sit_parses_output_and_side() {
        let sit = |o: Option<&str>, x| Some(Command::Move(o.map(Into::into), Place::Seat(x)));
        assert_eq!(parse_command("sit"), sit(None, Align::Middle));
        assert_eq!(parse_command("sit left"), sit(None, Align::Start));
        assert_eq!(parse_command("sit DP-1"), sit(Some("DP-1"), Align::Middle));
        assert_eq!(parse_command("sit DP-1 right"), sit(Some("DP-1"), Align::End));
        assert_eq!(parse_command("sit DP-1 top"), None);
        assert_eq!(parse_command("sit DP-1 left right"), None);
        assert_eq!(parse_command("sit 300"), sit(None, Align::Px(300.0)));
        assert_eq!(parse_command("sit DP-1 300"), sit(Some("DP-1"), Align::Px(300.0)));
        assert_eq!(parse_command("sit 300 400"), None);
    }
}
