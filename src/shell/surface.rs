use std::{ffi::c_void, ptr::NonNull, time::Instant};

use glam::Vec3;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    output::{OutputHandler, OutputState},
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
        },
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    protocol::{wl_output, wl_surface},
};

use crate::{
    desktop::{
        geometry::{Align, Place, Rect, area_at, fresh_spot, outer, spot},
        hyprland,
    },
    motion::{animation::Animator, stance::Stance},
    render::WaylandHandles,
    shell::app::{App, PetSurface},
};

/// Every output with its logical rectangle in global coordinates.
pub fn output_areas(output_state: &OutputState) -> Vec<(wl_output::WlOutput, Rect)> {
    output_state
        .outputs()
        .filter_map(|o| {
            let info = output_state.info(&o)?;
            let (x, y) = info.logical_position?;
            let (w, h) = info.logical_size?;
            Some((o, Rect { x: x as f64, y: y as f64, w: w as f64, h: h as f64 }))
        })
        .collect()
}

/// Index in `outputs` of where the model starts: the focused Hyprland monitor, else the first; never `except`.
pub fn start_output(
    output_state: &OutputState,
    outputs: &[(wl_output::WlOutput, Rect)],
    except: Option<&wl_output::WlOutput>,
) -> Option<usize> {
    let focused = hyprland::focused_monitor();
    let kept = |o: &wl_output::WlOutput| except != Some(o);
    let name = |o: &wl_output::WlOutput| output_state.info(o).and_then(|i| i.name);
    outputs
        .iter()
        .position(|(o, _)| kept(o) && focused.is_some() && name(o) == focused)
        .or_else(|| outputs.iter().position(|(o, _)| kept(o)))
}

pub fn surface_ptr(surface: &wl_surface::WlSurface) -> NonNull<c_void> {
    NonNull::new(surface.id().as_ptr() as *mut c_void).expect("null wl_surface")
}

/// A character-sized, input-transparent overlay on `output` that never takes keyboard focus.
fn create_layer(
    compositor: &CompositorState,
    layer_shell: &LayerShell,
    qh: &QueueHandle<App>,
    output: &wl_output::WlOutput,
    size: (f64, f64),
    scale: i32,
) -> LayerSurface {
    let surface = compositor.create_surface(qh);
    surface.set_buffer_scale(scale);
    let layer = layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("mate"), Some(output));
    layer.set_anchor(Anchor::TOP | Anchor::LEFT);
    layer.set_size(size.0.round() as u32, size.1.round() as u32);
    // Ignore panels' reserved space, so margins count from the output's edge.
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer
}

impl App {
    /// Makes a pet surface on `output` with its top-left at global `origin`; it draws after its first configure.
    pub fn new_pet(
        &self,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
        area: Rect,
        origin: (f64, f64),
    ) -> PetSurface {
        let scale = self.output_state.info(&output).map_or(1, |i| i.scale_factor.max(1));
        // A resize in flight is applied by this surface's first configure, so it starts at that size.
        let size = self.pending_frame.map_or(self.size, |f| self.size_of(f));
        let surface = create_layer(&self.compositor, &self.layer_shell, qh, &output, size, scale);
        let mut pet = PetSurface {
            /*
            SAFETY: `surface` lives in the same `PetSurface`, which drops `target` first, and the display lives
            for the whole program.
            */
            target: unsafe {
                self.renderer
                    .create_target(WaylandHandles { display: self.display, surface: surface_ptr(surface.wl_surface()) })
            },
            surface,
            output,
            area,
            origin,
            scale,
            configured: false,
            frame_pending: false,
            drawn: false,
        };
        set_margin(&mut pet, origin);
        // Initial commit without a buffer; the compositor answers with `configure`.
        pet.surface.commit();
        pet
    }

    /**
    The part of the model that must stay on its output, in surface-local pixels: its outline, cut at the seat
    while held so it can be lowered onto a bottom edge.
    */
    fn kept_inside(&self) -> Rect {
        let stance = self.animator.stance();
        let mut r = self.outline_rect(stance);
        if stance == Stance::Lifted {
            r.h = self.px(self.stances.lifted_seat).1 - r.y;
        }
        r
    }

    /**
    Moves the model so its top-left is at global `origin`, onto the output under `cursor`. Unless it is on an edge,
    its outline is kept inside that output; the surface itself may stick out past it.
    */
    pub fn move_to(&mut self, qh: &QueueHandle<Self>, cursor: (f64, f64), origin: (f64, f64)) {
        let outputs = output_areas(&self.output_state);
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let Some(i) = area_at(&areas, cursor.0, cursor.1) else { return };
        let (output, area) = outputs[i].clone();
        let placed = if self.attached.is_some() {
            Rect { x: origin.0, y: origin.1, w: 0.0, h: 0.0 }
        } else {
            let r = self.kept_inside();
            let inside = Rect { x: origin.0 + r.x, y: origin.1 + r.y, ..r };
            let c = inside.clamp_within(area);
            Rect { x: origin.0 + c.x - inside.x, y: origin.1 + c.y - inside.y, w: 0.0, h: 0.0 }
        };
        let Some(pet) = &mut self.pet else { return };
        let old = pet.origin;
        if pet.output == output {
            set_margin(pet, (placed.x, placed.y));
            pet.surface.commit();
        } else {
            self.switch_output(qh, output, area, (placed.x, placed.y));
        }
        // The physics treats a big jump (a clamp at an edge, a gap between monitors) as a teleport.
        let new = self.pet.as_ref().map_or(old, |p| p.origin);
        self.surface_moved((new.0 - old.0, new.1 - old.1));
    }

    /**
    Recreates the model on another output. During a drag the old surface stays mapped, invisible and click-through,
    because the pointer grab belongs to it until the button is released.
    */
    fn switch_output(&mut self, qh: &QueueHandle<Self>, output: wl_output::WlOutput, area: Rect, origin: (f64, f64)) {
        let zoom = self.output_zoom(&output);
        let new = self.new_pet(qh, output, area, origin);
        let old = self.pet.replace(new);
        // Resized by the next `tick`, keeping the waist in place.
        self.set_zoom(zoom);
        let Some(old) = old else { return };
        if self.drag.is_some() && self.grab.is_none() {
            if let Ok(empty) = Region::new(&self.compositor) {
                old.surface.set_input_region(Some(empty.wl_region()));
            }
            // Presenting commits the empty input region along with the transparent frame.
            self.renderer.clear(&old.target);
            self.grab = Some(old);
        }
    }

    /// `frame` grown so its size is a whole number of logical pixels, keeping its top-left.
    pub fn fit(&self, (min, max): (Vec3, Vec3)) -> (Vec3, Vec3) {
        let (w, h) = self.size_of((min, max));
        let m = self.ppm as f32;
        (Vec3::new(min.x, max.y - h as f32 / m, min.z), Vec3::new(min.x + w as f32 / m, max.y, max.z))
    }

    /**
    Sizes the surface for `frame`. A new size takes a configure round trip, which then applies it; returns
    whether it applied at once.
    */
    pub fn resize_frame(&mut self, frame: (Vec3, Vec3)) -> bool {
        let size = self.size_of(frame);
        let Some(pet) = &self.pet else { return false };
        if size == self.size {
            self.apply_frame(frame);
            return true;
        }
        pet.surface.set_size(size.0 as u32, size.1 as u32);
        pet.surface.commit();
        self.pending_frame = Some(frame);
        false
    }

    /**
    Draws `frame` from now on, moving the surface so the model's waist stays on the same global pixel, across a zoom
    too. The margin is committed with the next frame drawn.
    */
    fn apply_frame(&mut self, frame: (Vec3, Vec3)) {
        let (w, old) = (self.stances.waist, self.frame);
        let a = ((w.x - old.0.x) as f64 * self.shown_ppm, (old.1.y - w.y) as f64 * self.shown_ppm);
        let b = self.px_in(frame, w);
        self.shown_ppm = self.ppm;
        self.frame = frame;
        self.size = self.size_of(frame);
        self.renderer.set_frame(frame.0, frame.1);
        if let Some(pet) = self.pet.as_mut() {
            let origin = (pet.origin.0 + a.0 - b.0, pet.origin.1 + a.1 - b.1);
            set_margin(pet, origin);
            // Draw at once, so the margin isn't committed with the old frame.
            pet.drawn = false;
        }
        self.resize(true);
        if let Some(pet) = &self.pet {
            self.update_input_region(pet);
        }
    }

    /// Input lands only on the outline of the model's current stance.
    pub fn update_input_region(&self, pet: &PetSurface) {
        let Ok(region) = Region::new(&self.compositor) else { return };
        let stance = self.animator.stance();
        for r in self.outlines[stance.index()].0.rects(self.outline_rect(stance)) {
            // Round outwards so neighbouring bands overlap instead of leaving 1 px gaps.
            let (x0, y0) = (r.x.floor() as i32, r.y.floor() as i32);
            let (x1, y1) = ((r.x + r.w).ceil() as i32, (r.y + r.h).ceil() as i32);
            region.add(x0, y0, (x1 - x0).max(1), y1 - y0);
        }
        pet.surface.set_input_region(Some(region.wl_region()));
    }

    fn resize(&mut self, current: bool) {
        let size = self.size;
        let pet = if current { self.pet.as_mut() } else { self.grab.as_mut() };
        let Some(pet) = pet else { return };
        let s = pet.scale as f64;
        self.renderer.resize(&mut pet.target, (size.0 * s).round() as u32, (size.1 * s).round() as u32);
    }

    /// The model's output `gone` was unplugged: start afresh on another output, or exit when none is left.
    fn rehome(&mut self, qh: &QueueHandle<Self>, gone: &wl_output::WlOutput) {
        let Some(pet) = &self.pet else { return };
        if pet.output != *gone {
            return;
        }
        let outputs = output_areas(&self.output_state);
        let Some(i) = start_output(&self.output_state, &outputs, Some(gone)) else {
            log::info!("no output left");
            self.exit = true;
            return;
        };
        log::info!("output unplugged");
        self.place(qh, &outputs, i, Place::Fresh); // never refused
    }

    /**
    Drops any drag and stands or seats the model at `place` on `outputs[i]`. The spot is taken at that output's
    scale, by the waist, which the next `tick` keeps in place as it resizes the surface. Returns false, leaving the
    model be, for a seat off the outer bottom edge.
    */
    pub fn place(
        &mut self,
        qh: &QueueHandle<Self>,
        outputs: &[(wl_output::WlOutput, Rect)],
        i: usize,
        place: Place,
    ) -> bool {
        let Some(old) = self.pet.as_ref().map(|p| p.origin) else { return false };
        let stance = if matches!(place, Place::Seat(_)) { Stance::Sit } else { Stance::Stand };
        let (output, area) = outputs[i].clone();
        let ppm = self.base_ppm * self.output_zoom(&output);
        let w = self.stances.waist;
        let rel = |p: Vec3| ((p.x - w.x) as f64 * ppm, (w.y - p.y) as f64 * ppm); // px from the waist
        let contact = rel(self.anchor(stance)); // on the hips' line
        let (min, max) = self.outlines[stance.index()].1;
        let top_left = rel(Vec3::new(min.x, max.y, 0.0));
        let outline =
            Rect { x: top_left.0, y: top_left.1, w: (max.x - min.x) as f64 * ppm, h: (max.y - min.y) as f64 * ppm };
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let on_outer = |waist: (f64, f64)| outer(&areas, i, waist.0 + contact.0);
        let (waist, attached) = match place {
            Place::Fresh => fresh_spot(&areas, i, contact),
            Place::At { x, y } => {
                let waist = spot(area, x, y, outline, contact);
                // Standing on the bottom edge, by `Align::End` or a `y` clamped onto it.
                let on_bottom = waist.1 + contact.1 >= area.y + area.h - 0.5;
                (waist, on_bottom && on_outer(waist))
            }
            Place::Seat(x) => {
                let waist = spot(area, x, Align::End, outline, contact);
                if !on_outer(waist) {
                    return false;
                }
                (waist, true)
            }
        };

        // A drag dies with its surface; cleared first so `switch_output` drops the old one.
        if self.drag.take().is_some()
            && let Some(pet) = &self.pet
        {
            pet.surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        }
        self.grab = None;
        self.face.release();
        self.animator = Animator::new(&self.skeleton, &self.stances, stance);
        self.behaviour.reset(stance);
        self.carry = (0.0, 0.0);
        self.attached = attached.then_some((0.0, 0.0));
        // At the scale still shown: a resize may be pending, and `apply_frame` corrects from there.
        let k = self.shown_ppm / self.ppm;
        let now = self.px(w);
        let origin = (waist.0 - now.0 * k, waist.1 - now.1 * k);
        let name = self.output_state.info(&output).and_then(|i| i.name).unwrap_or_default();
        log::info!("moving to {name} at {:.0}, {:.0}", origin.0, origin.1);

        let pet = self.pet.as_mut().unwrap();
        if pet.output == output {
            set_margin(pet, origin);
            pet.drawn = false;
            if !self.hidden {
                self.update_input_region(self.pet.as_ref().unwrap());
                self.wake = Some(Instant::now());
            }
            self.pet.as_ref().unwrap().surface.commit();
        } else {
            self.switch_output(qh, output, area, origin);
        }
        // A teleport for the physics.
        let new = self.pet.as_ref().map_or(old, |p| p.origin);
        self.surface_moved((new.0 - old.0, new.1 - old.1));
        true
    }

    /// Whether `surface` is the current pet (`Some(true)`), the grab holder (`Some(false)`), or neither.
    pub fn which(&self, surface: &wl_surface::WlSurface) -> Option<bool> {
        if self.pet.as_ref().is_some_and(|p| p.surface.wl_surface() == surface) {
            Some(true)
        } else if self.grab.as_ref().is_some_and(|p| p.surface.wl_surface() == surface) {
            Some(false)
        } else {
            None
        }
    }
}

pub fn set_margin(pet: &mut PetSurface, origin: (f64, f64)) {
    pet.origin = (origin.0.round(), origin.1.round());
    let (x, y) = ((pet.origin.0 - pet.area.x) as i32, (pet.origin.1 - pet.area.y) as i32);
    pet.surface.set_margin(y, 0, 0, x);
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        factor: i32,
    ) {
        let Some(current) = self.which(surface) else { return };
        let pet = if current { self.pet.as_mut() } else { self.grab.as_mut() }.unwrap();
        if pet.scale == factor {
            return;
        }
        pet.scale = factor;
        surface.set_buffer_scale(factor);
        self.resize(current);
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if self.which(surface) == Some(true) {
            self.pet.as_mut().unwrap().frame_pending = false;
            self.tick(qh);
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    // Either this or `closed` may come first; the second finds the model moved already.
    fn output_destroyed(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.rehome(qh, &output);
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface) {
        match self.which(layer.wl_surface()) {
            // The compositor took the surface away, e.g. its output was unplugged.
            Some(true) => {
                let gone = self.pet.as_ref().unwrap().output.clone();
                self.rehome(qh, &gone);
            }
            Some(false) => self.grab = None,
            None => {}
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        _: LayerSurfaceConfigure,
        _: u32,
    ) {
        if self.which(layer.wl_surface()) != Some(true) {
            return;
        }
        let resized = self.pending_frame.take().map(|frame| self.apply_frame(frame)).is_some();
        if !resized {
            self.resize(true);
        }
        let pet = self.pet.as_mut().unwrap();
        let first = !pet.configured;
        pet.configured = true;
        if first {
            self.update_input_region(self.pet.as_ref().unwrap());
        }
        if first || resized {
            self.tick(qh);
        }
    }
}
