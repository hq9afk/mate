use smithay_client_toolkit::{
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{WaylandSurface, wlr_layer::KeyboardInteractivity},
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_pointer, wl_seat},
};

use std::time::Instant;

use crate::{
    desktop::geometry::{Rect, area_at, lands, on_edge, outer, snap},
    desktop::hyprland,
    motion::animation::{TRANSITION, smoothstep},
    motion::stance::Stance,
    shell::app::{App, DRAG_LOCK, Drag, NOTCH, SIT_SNAP, SNAP, SNAP_HOLD, UNSNAP, UNSNAP_COOLDOWN, ZOOM_STEP},
    shell::surface::output_areas,
};

const BTN_LEFT: u32 = 0x110; // `linux/input-event-codes.h`

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(qh, &seat) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(e) => log::error!("failed to get pointer: {e}"),
            }
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let Some(current) = self.which(&event.surface) else { continue };
            let surface_origin = if current { &self.pet } else { &self.grab }.as_ref().map_or((0.0, 0.0), |p| p.origin);
            let (lx, ly) = event.position;
            /*
            The surface moves under the pointer, so drags use global positions: Hyprland's when it can tell,
            else the event's surface-local position plus that surface's origin.
            */
            let global = || {
                hyprland::cursor_pos()
                    .map(|(x, y)| (x as f64, y as f64))
                    .unwrap_or((surface_origin.0 + lx, surface_origin.1 + ly))
            };
            // With Hyprland, `App::tick` follows the drag once a frame; a socket query per motion event lags behind.
            let follow = self.drag.as_ref().is_some_and(|d| !d.released) && !hyprland::available();
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } if current => {
                    self.pointer_local = Some((lx, ly));
                    self.face.hover(true);
                    if follow {
                        self.drag_to(qh, (surface_origin.0 + lx, surface_origin.1 + ly));
                    }
                }
                PointerEventKind::Motion { .. } => {
                    if follow {
                        self.drag_to(qh, (surface_origin.0 + lx, surface_origin.1 + ly));
                    }
                }
                PointerEventKind::Leave { .. } if current => {
                    self.pointer_local = None;
                    self.face.hover(false);
                }
                PointerEventKind::Press { button: BTN_LEFT, .. } if current => {
                    let (gx, gy) = global();
                    let waist = self.px(self.stances.waist);
                    let offset = (gx - surface_origin.0 - waist.0, gy - surface_origin.1 - waist.1);
                    self.drag = Some(Drag { offset, since: Instant::now(), released: false });
                    self.carry = (0.0, 0.0);
                    // Seated, the model slides along its edge and lifts only once pulled `UNSNAP` up off it.
                    let seated = self.animator.stance() == Stance::Sit && self.attached.is_some();
                    if seated {
                        self.attached = Some((gx, gy));
                    } else {
                        self.attached = None;
                        self.set_stance(Stance::Lifted, TRANSITION);
                    }
                    self.animator.act(None);
                    self.face.press();
                    /*
                    Hyprland holds the pointer on a pressed surface only while some surface has keyboard focus; on
                    empty workspaces none has, so the model takes it until released.
                    */
                    if let Some(pet) = &self.pet {
                        pet.surface.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
                        pet.surface.commit();
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } if let Some(drag) = &mut self.drag => {
                    if drag.since.elapsed() < DRAG_LOCK {
                        // Held on for the rest of the lock by `App::tick`.
                        drag.released = true;
                    } else {
                        self.release(qh);
                    }
                }
                // Scrolling up grows the model, as in Mate Engine; not while held.
                PointerEventKind::Axis { vertical, .. }
                    if current && self.drag.is_none() && vertical.absolute != 0.0 =>
                {
                    self.set_zoom(self.zoom - vertical.absolute / NOTCH * ZOOM_STEP);
                }
                _ => {}
            }
        }
    }
}

impl App {
    /**
    The model is held and the pointer is at global `cursor`: follow it, attaching to an edge it is brought close to
    and leaving it when pulled away.
    */
    pub fn drag_to(&mut self, qh: &QueueHandle<Self>, cursor: (f64, f64)) {
        let Some(drag) = &self.drag else { return };
        let held = drag.since.elapsed();
        // Once past a click, the grab point eases to the waist, as if picked up by it.
        let k = 1.0 - smoothstep((held.saturating_sub(DRAG_LOCK).as_secs_f32()) / TRANSITION) as f64;
        let off = (drag.offset.0 * k, drag.offset.1 * k);
        let waist = self.px(self.stances.waist);
        let free = (cursor.0 - off.0 - waist.0, cursor.1 - off.1 - waist.1); // hanging from the pointer
        let outputs = output_areas(&self.output_state);
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let Some(i) = area_at(&areas, cursor.0, cursor.1) else { return };

        if let Some(at) = self.attached {
            let pulled = cursor.1 < at.1 - UNSNAP;
            let on_output = self.pet.as_ref().is_some_and(|p| p.output == outputs[i].0);
            if pulled || !on_output || !outer(&areas, i, free.0 + waist.0) {
                self.attached = None;
                self.unsnapped = Some(Instant::now());
                self.set_stance(Stance::Lifted, TRANSITION);
            }
        } else if held >= SNAP_HOLD && self.unsnapped.is_none_or(|t| t.elapsed() >= UNSNAP_COOLDOWN) {
            let seat = self.px(self.stances.lifted_seat);
            // By the model's placed seat, kept inside its output, so drag speed and grab point don't matter.
            let placed = self.pet.as_ref().filter(|p| p.output == outputs[i].0).map(|p| p.origin);
            if placed.is_some_and(|o| snap(&areas, i, (o.0 + seat.0, o.1 + seat.1), SIT_SNAP)) {
                self.attached = Some(cursor);
                self.set_stance(Stance::Sit, TRANSITION);
            }
        }

        let origin = if self.attached.is_some() {
            // Settled seated, by its live contact (a sit clip's seat), else by the stance's.
            let settled = self.animator.stance() == Stance::Sit && self.animator.eased() >= 1.0;
            let contact =
                self.px(if settled { self.animator.contact() } else { self.stances.contacts[Stance::Sit.index()] });
            on_edge(areas[i], contact, free)
        } else {
            free
        };
        self.move_to(qh, cursor, origin);
    }

    /**
    Let go: on an edge the model stays; with its feet near a bottom edge it stands on it; anywhere else it stands
    where it is. Its behaviour starts over from there.
    */
    pub fn release(&mut self, qh: &QueueHandle<Self>) {
        self.drag = None;
        self.grab = None;
        // Gives keyboard focus back; a surface made on another output during the drag never took it.
        if let Some(pet) = &self.pet {
            pet.surface.set_keyboard_interactivity(KeyboardInteractivity::None);
            pet.surface.commit();
        }
        self.face.release();
        if self.attached.is_none() {
            self.put_down(qh);
        }
        self.behaviour.reset(self.animator.stance());
        // The drag placed the model by its new stance's contact already.
        self.animator.snap_contact();
    }

    fn put_down(&mut self, qh: &QueueHandle<Self>) {
        let Some(pet) = &self.pet else { return };
        let (origin, output) = (pet.origin, pet.output.clone());
        let outputs = output_areas(&self.output_state);
        let areas: Vec<Rect> = outputs.iter().map(|(_, a)| *a).collect();
        let Some(i) = outputs.iter().position(|(o, _)| *o == output) else { return };
        let feet = self.px(self.stances.lifted_feet);
        let waist = self.px(self.stances.waist);
        let lands_on_edge = lands(&areas, i, (origin.0 + feet.0, origin.1 + feet.1), SNAP);
        self.set_stance(Stance::Stand, TRANSITION);
        let placed = if lands_on_edge {
            on_edge(areas[i], self.px(self.stances.contacts[Stance::Stand.index()]), origin)
        } else {
            origin
        };
        self.move_to(qh, (origin.0 + waist.0, origin.1 + waist.1), placed);
        // Attached only now, so the move still keeps the model inside its output.
        if lands_on_edge {
            self.attached = Some((0.0, 0.0));
        }
    }
}
