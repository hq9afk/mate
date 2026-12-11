mod app;
mod geometry;
mod input;
mod render;
mod surface;

use std::{ffi::c_void, ptr::NonNull};

use smithay_client_toolkit::{
    compositor::CompositorState, output::OutputState, registry::RegistryState, seat::SeatState,
    shell::{WaylandSurface, wlr_layer::LayerShell},
};
use wayland_client::{Connection, Proxy, globals::registry_queue_init};

use app::App;
use geometry::Rect;
use render::Renderer;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let conn = Connection::connect_to_env().unwrap_or_else(|e| fail(&format!("cannot connect to Wayland: {e}")));
    let (globals, mut queue) =
        registry_queue_init(&conn).unwrap_or_else(|e| fail(&format!("cannot read Wayland globals: {e}")));
    let qh = queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).unwrap_or_else(|_| fail("wl_compositor is not available"));
    let layer_shell = LayerShell::bind(&globals, &qh)
        .unwrap_or_else(|_| fail("zwlr_layer_shell_v1 is not available; mate needs a wlroots-style compositor such as Hyprland"));
    let layer = surface::create_layer(&compositor, &layer_shell, &qh);

    let display = NonNull::new(conn.backend().display_ptr() as *mut c_void).expect("null wl_display");
    let wl_surface = NonNull::new(layer.wl_surface().id().as_ptr() as *mut c_void).expect("null wl_surface");
    // SAFETY: both pointers come from live objects owned by `conn` and `layer`, which outlive the renderer
    // (`App` drops `renderer` before `layer`, and `conn` lives until the end of `main`).
    let renderer = unsafe { Renderer::new(display, wl_surface) };

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        pointer: None,
        renderer,
        layer,
        width: 0,
        height: 0,
        scale: 1,
        square: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
        drag: None,
        frame_pending: false,
        dirty: false,
        exit: false,
    };

    while !app.exit {
        if let Err(e) = queue.blocking_dispatch(&mut app) {
            fail(&format!("Wayland connection error: {e}"));
        }
    }
    log::info!("layer surface closed, exiting");
}

fn fail(msg: &str) -> ! {
    log::error!("{msg}");
    std::process::exit(1);
}
