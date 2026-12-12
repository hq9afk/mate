use std::{
    ffi::c_void,
    ptr::NonNull,
    time::{Duration, Instant},
};

use glam::{Vec2, Vec3};
use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData},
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
    desktop::geometry::{Edge, Rect, Silhouette, on_edge, stretch},
    desktop::hyprland,
    motion::animation::{Animator, Stances, TRANSITION},
    motion::physics::Physics,
    motion::stance::{Side, Stance},
    render::{Renderer, Target},
    shell::saved::Saved,
    shell::surface::{output_areas, set_margin},
};

/// How far in front of her head, in metres, the cursor is imagined. Smaller makes her turn more readily.
const LOOK_DISTANCE: f32 = 0.6;
/// Minimum time between idle frames: 30 frames per second.
const IDLE_FRAME: Duration = Duration::from_millis(33);

/// How long she must be held before she attaches to an edge, after Mate Engine.
pub const SNAP_HOLD: Duration = Duration::from_secs(1);
/// After leaving an edge, how long until she can attach again.
pub const UNSNAP_COOLDOWN: Duration = Duration::from_millis(300);
/// How close, in logical pixels, her seat or outline must come to an edge to attach while held.
pub const SIT_SNAP: f64 = 25.0;
/// How far the pointer must pull away from where she attached to lift her off.
pub const UNSNAP: f64 = 50.0;
/// How close her feet must be to a bottom edge on release to stand on it.
pub const SNAP: f64 = 40.0;

/// Zoom change per wheel notch, as Mate Engine's `scrollSensitivity`.
pub const ZOOM_STEP: f64 = 0.1;
/// Scroll distance of one wheel notch in `wl_pointer` axis units.
pub const NOTCH: f64 = 15.0;
pub const ZOOM_MIN: f64 = 0.5;
pub const ZOOM_MAX: f64 = 2.0;

/// The stance she takes on an edge.
pub fn edge_stance(edge: Edge) -> Stance {
    match edge {
        Edge::Bottom => Stance::Sit,
        Edge::Left => Stance::Cling(Side::Left),
        Edge::Right => Stance::Cling(Side::Right),
    }
}

/// Shortest a drag lasts, as Mate Engine's `dragLockTimer`: a quick click still shows her held.
pub const DRAG_LOCK: Duration = Duration::from_millis(300);

/**
She is held: where the pointer holds her, relative to her waist, and since when. As in Mate Engine, the grab
point stays where she was pressed.
*/
pub struct Drag {
    /// Pointer minus waist, in logical pixels, when pressed.
    pub offset: (f64, f64),
    pub since: Instant,
    /// The button came up within `DRAG_LOCK`; she is let go when it runs out.
    pub released: bool,
}

/// A character-sized layer surface on one output.
pub struct PetSurface {
    // `target` holds a `wgpu` surface built on `surface`'s `wl_surface`, so it must drop first.
    pub target: Target,
    pub surface: LayerSurface,
    pub output: WlOutput,
    /// The output's logical rectangle in global coordinates.
    pub area: Rect,
    /// Global logical position of the surface's top-left corner.
    pub origin: (f64, f64),
    pub scale: i32,
    pub configured: bool,
    pub frame_pending: bool,
    /**
    Whether a buffer was ever presented. Until then the compositor sends no frame callbacks, so the first
    frame must always be drawn.
    */
    pub drawn: bool,
}

pub struct App {
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor: CompositorState,
    pub layer_shell: LayerShell,
    pub display: NonNull<c_void>,
    pub pointer: Option<WlPointer>,

    /// `None` only until the outputs are known at startup.
    pub pet: Option<PetSurface>,
    /// The surface that holds the pointer grab after a drag crossed to another output; dropped on release.
    pub grab: Option<PetSurface>,
    pub renderer: Renderer,

    /// Surface size in logical pixels, for `frame`.
    pub size: (f64, f64),
    /// View-space box the renderer maps onto the surface, and the one a requested resize will bring.
    pub frame: (Vec3, Vec3),
    pub pending_frame: Option<(Vec3, Vec3)>,
    /// Logical pixels per metre, the same in every frame: `base_ppm * zoom`.
    pub ppm: f64,
    /// `ppm` at zoom 1.
    pub base_ppm: f64,
    pub zoom: f64,
    /// The `ppm` the current frame was applied with; differs from `ppm` until a zoom's resize lands.
    pub shown_ppm: f64,
    pub stances: Stances,
    /// Per stance, the click-through outline and the view-space box it is normalised to.
    pub outlines: Vec<(Silhouette, (Vec3, Vec3))>,
    pub skeleton: Skeleton,
    pub animator: Animator,
    pub physics: Physics,
    pub face: Face,
    pub behaviour: Behaviour,

    pub drag: Option<Drag>,
    /// The edge she stands, sits or clings on, and where the pointer was when she attached during a drag.
    pub attached: Option<(Edge, (f64, f64))>,
    /// What rounding the surface's origin to whole pixels left out, so slow moves along an edge add up.
    pub carry: (f64, f64),
    pub unsnapped: Option<Instant>,
    /// Surface motion in logical pixels since the last drawn frame, for the sway.
    pub motion: (f64, f64),
    /// Last pointer position over the surface, the look target when Hyprland can't say where the cursor is.
    pub pointer_local: Option<(f64, f64)>,
    /// What was last saved, written again only when it changes.
    pub saved: Option<Saved>,

    pub start: Instant,
    pub last_draw: Instant,
    pub last_update: Instant,
    pub exit: bool,
}

impl App {
    /// Surface-local logical pixels to the view-space point she looks at.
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
        // Less a hair, so a frame already fitted to whole pixels keeps its size.
        let px = |m: f32| (m as f64 * self.ppm - 1e-3).ceil();
        (px(max.x - min.x), px(max.y - min.y))
    }

    /// `stance`'s outline box in surface-local logical pixels.
    pub fn outline_rect(&self, stance: Stance) -> Rect {
        let (min, max) = self.outlines[stance.index()].1;
        let (x0, y0) = self.px(Vec3::new(min.x, max.y, 0.0));
        let (x1, y1) = self.px(Vec3::new(max.x, min.y, 0.0));
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    /// Tells the physics her surface moved by `(dx, dy)` logical pixels.
    pub fn surface_moved(&mut self, (dx, dy): (f64, f64)) {
        let metres = (1.0 / self.ppm) as f32;
        self.physics.shift(Vec3::new(dx as f32, -dy as f32, 0.0) * metres);
        self.motion = (self.motion.0 + dx, self.motion.1 + dy);
    }

    /// Sets her size, clamped to `ZOOM_MIN..=ZOOM_MAX`; the next `tick` resizes the surface.
    pub fn set_zoom(&mut self, zoom: f64) {
        self.zoom = zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        self.ppm = self.base_ppm * self.zoom;
        self.behaviour.ppm = self.ppm;
    }

    /// Starts easing into `stance` over `duration` seconds; her click-through outline changes at once.
    pub fn set_stance(&mut self, stance: Stance, duration: f32) {
        if stance == self.animator.stance() {
            return;
        }
        self.animator.set_stance(stance, duration);
        if let Some(pet) = &self.pet {
            self.update_input_region(pet);
        }
    }

    /// Called from the current surface's frame callback and after its first configure.
    pub fn tick(&mut self, qh: &QueueHandle<Self>) {
        // Pointer events stop once the cursor outruns her outline or crosses a monitor, so follow it every frame too.
        if self.drag.as_ref().is_some_and(|d| !d.released)
            && let Some((x, y)) = hyprland::cursor_pos()
        {
            self.drag_to(qh, (x as f64, y as f64));
        }
        let Some(pet) = &self.pet else { return };
        if !pet.configured || pet.frame_pending {
            return;
        }
        let origin = pet.origin;
        // The cursor counts only on her own output.
        let cursor = hyprland::cursor_pos().map(|(x, y)| (x as f64, y as f64));
        let local = match cursor {
            Some((x, y)) => pet.area.contains(x, y).then(|| (x - origin.0, y - origin.1)),
            None => self.pointer_local,
        };
        let target = local.map(|l| self.look_point(l));
        self.animator.look_at(target);

        if self.pending_frame.is_some() {
            // Waiting for the configure that brings the new size; it draws.
            return;
        }
        let covered = self.animator.covered();
        let mut want = self.stances.frame(covered);
        // Standing keeps room for idle actions, so starting one never resizes the surface.
        if self.animator.action_shown() || covered.contains(&Stance::Stand) {
            want = (want.0.min(self.stances.acting.0), want.1.max(self.stances.acting.1));
        }
        let want = self.fit(want);
        if (want != self.frame || self.shown_ppm != self.ppm) && !self.resize_frame(want) {
            return;
        }

        if self.drag.as_ref().is_some_and(|d| d.released && d.since.elapsed() >= DRAG_LOCK) {
            self.release(qh);
        }
        let now = Instant::now();
        let full_rate = self.drag.is_some()
            || !self.animator.settled()
            || self.physics.moving()
            || self.face.transitioning()
            || self.behaviour.moving();
        let pet = self.pet.as_mut().unwrap();
        let surface = pet.surface.wl_surface();
        surface.frame(qh, FrameCallbackData(surface.clone()));
        pet.frame_pending = true;
        if pet.drawn && !full_rate && now - self.last_draw < IDLE_FRAME {
            // Nothing worth a frame yet; just ask to be woken at the next one.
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
    Saves her output, position and stance once she rests somewhere new: not held, walking, changing stance or
    playing an idle action, all of which move her.
    */
    fn save(&mut self) {
        let stance = self.animator.stance();
        let resting = matches!(stance, Stance::Stand | Stance::Sit | Stance::Cling(_));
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
        // With the sub-pixel `carry`, so restarts don't drift by rounding.
        let mut waist = (pet.origin.0 + self.carry.0 + w.0, pet.origin.1 + self.carry.1 + w.1);
        // Across her edge only the edge counts: a sit clip moves her seat, and with it the surface, all the time.
        let a = pet.area;
        match self.attached.map(|(e, _)| e) {
            Some(Edge::Bottom) => waist.1 = a.y + a.h,
            Some(Edge::Left) => waist.0 = a.x,
            Some(Edge::Right) => waist.0 = a.x + a.w,
            None => {}
        }
        let saved = Saved { output, waist, attached: self.attached.is_some(), stance, zoom: self.zoom };
        if self.saved.as_ref() != Some(&saved) {
            saved.store();
            self.saved = Some(saved);
        }
    }

    /**
    Runs her behaviour while she is not held, on an edge or in mid-air: sets her stance and idle action, and
    returns how many pixels she moves along the edge this frame.
    */
    fn behave(&mut self, dt: f32) -> f64 {
        if self.drag.is_some() {
            return 0.0;
        }
        let edge = self.attached.map(|(e, _)| e);
        let room = edge.map_or((0.0, 0.0), |e| self.room(e));
        let step = self.behaviour.update(dt, &Ctx { edge, hovered: self.pointer_local.is_some(), room });
        if step.action.is_some() && !self.animator.acting() {
            log::debug!("idle action {:?} on {edge:?}", step.action);
        }
        self.animator.act(step.action);
        if step.stance != self.animator.stance() {
            log::debug!("{:?} to {:?} on {edge:?}", self.animator.stance(), step.stance);
        }
        let sitting = self.animator.stance() == Stance::Sit || step.stance == Stance::Sit;
        self.set_stance(step.stance, if sitting { SETTLE } else { TRANSITION });
        step.moved
    }

    /// Pixels from her outline to each end of `edge`'s outer stretch she is on.
    fn room(&self, edge: Edge) -> (f64, f64) {
        let none = (0.0, 0.0);
        let Some(pet) = &self.pet else { return none };
        let outputs = output_areas(&self.output_state);
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let Some(i) = outputs.iter().position(|(o, _)| *o == pet.output) else { return none };
        let origin = (pet.origin.0 + self.carry.0, pet.origin.1 + self.carry.1);
        let r = self.outline_rect(self.animator.stance());
        let contact = self.px(self.animator.contact());
        let (lo, hi, along) = match edge {
            Edge::Bottom => (origin.0 + r.x, origin.0 + r.x + r.w, origin.0 + contact.0),
            Edge::Left | Edge::Right => (origin.1 + r.y, origin.1 + r.y + r.h, origin.1 + contact.1),
        };
        let Some((start, end)) = stretch(&areas, i, edge, along) else { return none };
        (lo - start, end - hi)
    }

    /**
    On an edge and not held: moves her `moved` pixels along it, keeping her contact on it as it eases between
    stances.
    */
    fn follow_edge(&mut self, moved: f64) {
        let (Some((edge, _)), None, Some(pet)) = (self.attached, &self.drag, &self.pet) else { return };
        let old = pet.origin;
        let mut exact = (old.0 + self.carry.0, old.1 + self.carry.1);
        match edge {
            Edge::Bottom => exact.0 += moved,
            Edge::Left | Edge::Right => exact.1 += moved,
        }
        let placed = on_edge(pet.area, edge, self.px(self.animator.contact()), exact);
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
