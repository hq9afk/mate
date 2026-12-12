use smithay_client_toolkit::seat::{
    Capability, SeatHandler, SeatState,
    pointer::{PointerEvent, PointerEventKind, PointerHandler},
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_pointer, wl_seat},
};

use crate::{app::App, hyprland};

/// `BTN_LEFT` from `linux/input-event-codes.h`.
const BTN_LEFT: u32 = 0x110;

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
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
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let Some(current) = self.which(&event.surface) else { continue };
            let surface_origin = if current { &self.pet } else { &self.grab }.as_ref().map_or((0.0, 0.0), |p| p.origin);
            let (lx, ly) = event.position;
            // The surface moves under the pointer, so drags use global positions: Hyprland's when it can tell,
            // else the event's surface-local position plus that surface's origin.
            let global = || {
                hyprland::cursor_pos()
                    .map(|(x, y)| (x as f64, y as f64))
                    .unwrap_or((surface_origin.0 + lx, surface_origin.1 + ly))
            };
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } if current => {
                    self.pointer_local = Some((lx, ly));
                    self.face.hover(true);
                    if let Some((dx, dy)) = self.drag {
                        let (gx, gy) = global();
                        self.move_to(qh, (gx, gy), (gx - dx, gy - dy));
                    }
                }
                PointerEventKind::Motion { .. } => {
                    if let Some((dx, dy)) = self.drag {
                        let (gx, gy) = global();
                        self.move_to(qh, (gx, gy), (gx - dx, gy - dy));
                    }
                }
                PointerEventKind::Leave { .. } if current => {
                    self.pointer_local = None;
                    self.face.hover(false);
                }
                PointerEventKind::Press { button: BTN_LEFT, .. } if current => {
                    let (gx, gy) = global();
                    self.drag = Some((gx - surface_origin.0, gy - surface_origin.1));
                    self.face.press();
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } if self.drag.is_some() => {
                    self.drag = None;
                    self.grab = None;
                    self.face.release();
                }
                _ => {}
            }
        }
    }
}
