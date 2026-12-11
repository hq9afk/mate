use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData},
    output::OutputState,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::SeatState,
    shell::{WaylandSurface, wlr_layer::LayerSurface},
};
use wayland_client::{QueueHandle, protocol::wl_pointer::WlPointer};

use crate::{
    geometry::{Rect, Silhouette},
    render::Renderer,
};

pub struct App {
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor: CompositorState,
    pub pointer: Option<WlPointer>,

    // `renderer` holds a `wgpu` surface built on `layer`'s `wl_surface`, so it must drop first:
    // struct fields drop in declaration order.
    pub renderer: Renderer,
    pub layer: LayerSurface,

    /// Surface size in logical pixels; zero until the first `configure`.
    pub width: u32,
    pub height: u32,
    pub scale: i32,

    pub character: Rect,
    pub silhouette: Silhouette,
    /// Model width divided by height, for sizing `character`.
    pub aspect: f64,
    /// Pointer offset from the square's top-left corner while dragging.
    pub drag: Option<(f64, f64)>,

    /// A frame callback is outstanding; draw on its arrival instead of now.
    pub frame_pending: bool,
    pub dirty: bool,
    pub exit: bool,
}

impl App {
    pub fn configured(&self) -> bool {
        self.width > 0 && self.height > 0
    }

    /// Marks the frame dirty and draws now unless the compositor hasn't asked for the next frame yet.
    pub fn request_redraw(&mut self, qh: &QueueHandle<Self>) {
        self.dirty = true;
        if !self.frame_pending {
            self.redraw(qh);
        }
    }

    pub fn redraw(&mut self, qh: &QueueHandle<Self>) {
        if !self.dirty || !self.configured() {
            return;
        }
        self.dirty = false;
        // The frame request is committed together with the buffer by `present` inside `draw`.
        let surface = self.layer.wl_surface();
        surface.frame(qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        self.renderer.draw(self.character, self.scale.max(1) as f64);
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
