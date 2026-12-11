use smithay_client_toolkit::{
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::WaylandSurface,
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_pointer, wl_seat},
};

use crate::{app::App, geometry::Rect};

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
            if &event.surface != self.layer.wl_surface() {
                continue;
            }
            let (px, py) = event.position;
            match event.kind {
                PointerEventKind::Press { button: BTN_LEFT, .. } if self.character.contains(px, py) => {
                    self.drag = Some((px - self.character.x, py - self.character.y));
                    self.update_input_region();
                }
                PointerEventKind::Motion { .. } => {
                    if let Some((dx, dy)) = self.drag {
                        self.character =
                            Rect { x: px - dx, y: py - dy, ..self.character }.clamp_within(self.width as f64, self.height as f64);
                        self.request_redraw(qh);
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } if self.drag.is_some() => {
                    self.drag = None;
                    self.update_input_region();
                }
                _ => {}
            }
        }
    }
}
