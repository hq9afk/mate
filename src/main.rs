mod app;
mod geometry;
mod input;
mod model;
mod render;
mod surface;

use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    ptr::NonNull,
    time::Instant,
};

use smithay_client_toolkit::{
    compositor::CompositorState, output::OutputState, registry::RegistryState, seat::SeatState,
    shell::{WaylandSurface, wlr_layer::LayerShell},
};
use wayland_client::{Connection, Proxy, globals::registry_queue_init};

use app::App;
use geometry::{Rect, Silhouette};
use model::Model;
use render::Renderer;

/// Horizontal bands in the click-through outline.
const SILHOUETTE_BANDS: usize = 64;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let path = model_path();
    let started = Instant::now();
    let model = Model::load(&path).unwrap_or_else(|e| fail(&format!("cannot load model: {e}")));
    log::info!("loaded {} in {:.2?}", path.display(), started.elapsed());
    let size = model.max - model.min;
    let silhouette = Silhouette::new(model.front_points(), SILHOUETTE_BANDS);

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
    let renderer = unsafe { Renderer::new(display, wl_surface, &model) };
    // Everything the GPU needs is uploaded; free the CPU copy.
    drop(model);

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
        character: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
        silhouette,
        aspect: (size.x / size.y) as f64,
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

/// First argument, else the installed default, else the copy in the source tree for development.
fn model_path() -> PathBuf {
    if let Some(arg) = std::env::args_os().nth(1) {
        return arg.into();
    }
    let installed = Path::new("/usr/share/mate/keqing.vrm");
    if installed.exists() {
        return installed.into();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/keqing.vrm")
}

fn fail(msg: &str) -> ! {
    log::error!("{msg}");
    std::process::exit(1);
}
