use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    output::{OutputHandler, OutputState},
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_output, wl_surface},
};

use crate::{app::App, geometry::Rect};

/// Character height in logical pixels.
const CHARACTER_HEIGHT: f64 = 500.0;

/// A full-output, input-transparent overlay that never takes keyboard focus.
pub fn create_layer(compositor: &CompositorState, layer_shell: &LayerShell, qh: &QueueHandle<App>) -> LayerSurface {
    let surface = compositor.create_surface(qh);
    let layer = layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("mate"), None);
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, 0);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    // Initial commit without a buffer; the compositor answers with `configure`.
    layer.commit();
    layer
}

impl App {
    /// Input lands only on the character's outline, or on the whole surface while dragging so fast motion
    /// can't escape it.
    pub fn update_input_region(&self) {
        let Ok(region) = Region::new(&self.compositor) else { return };
        if self.drag.is_some() {
            region.add(0, 0, self.width as i32, self.height as i32);
        } else {
            for r in self.silhouette.rects(self.character) {
                // Round outwards so neighbouring bands overlap instead of leaving 1 px gaps.
                let (x0, y0) = (r.x.floor() as i32, r.y.floor() as i32);
                let (x1, y1) = ((r.x + r.w).ceil() as i32, (r.y + r.h).ceil() as i32);
                region.add(x0, y0, (x1 - x0).max(1), y1 - y0);
            }
        }
        self.layer.set_input_region(Some(region.wl_region()));
        self.layer.commit();
    }

    fn resize_buffers(&mut self) {
        let s = self.scale.max(1) as u32;
        self.renderer.resize(self.width * s, self.height * s);
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        if factor == self.scale {
            return;
        }
        self.scale = factor;
        self.layer.wl_surface().set_buffer_scale(factor);
        self.resize_buffers();
        self.request_redraw(qh);
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        self.redraw(qh);
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let (w, h) = configure.new_size;
        if w == 0 || h == 0 {
            log::warn!("compositor sent a zero-size configure, ignoring");
            return;
        }
        let first = !self.configured();
        self.width = w;
        self.height = h;
        if first {
            let (cw, ch) = (CHARACTER_HEIGHT * self.aspect, CHARACTER_HEIGHT);
            self.character = Rect { x: (w as f64 - cw) / 2.0, y: (h as f64 - ch) / 2.0, w: cw, h: ch };
        }
        self.character = self.character.clamp_within(w as f64, h as f64);
        self.resize_buffers();
        self.update_input_region();
        self.request_redraw(qh);
    }
}
