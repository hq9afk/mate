mod animation;
mod app;
mod colliders;
mod expression;
mod geometry;
mod hyprland;
mod input;
mod model;
mod physics;
mod render;
mod skeleton;
mod surface;

use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    ptr::NonNull,
    time::{Instant, SystemTime},
};

use smithay_client_toolkit::{
    compositor::CompositorState, output::OutputState, registry::RegistryState, seat::SeatState, shell::wlr_layer::LayerShell,
};
use wayland_client::{Connection, globals::registry_queue_init};

use animation::{Animator, LEANS, base_pose, padded_bounds, reachable_points};
use app::App;
use expression::Face;
use geometry::Silhouette;
use model::Model;
use physics::Physics;
use render::{Renderer, WaylandHandles};
use skeleton::Skeleton;

/// Character height in logical pixels.
const CHARACTER_HEIGHT: f64 = 500.0;
/// Horizontal bands in the click-through outline.
const SILHOUETTE_BANDS: usize = 64;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let path = model_path();
    let started = Instant::now();
    let model = Model::load(&path).unwrap_or_else(|e| fail(&format!("cannot load model: {e}")));
    log::info!("loaded {} in {:.2?}", path.display(), started.elapsed());

    let skeleton = Skeleton::new(&model);
    let base = base_pose(&skeleton);
    let colliders = colliders::build(&model, &skeleton, &base);
    for c in &colliders {
        log::debug!("collider on node {}: radius {:.3} m, length {:.3} m", c.node, c.radius, c.a.distance(c.b));
    }
    let mut physics = Physics::new(&model, &skeleton, &base, colliders);

    // The frame covers every pose the animator and physics can reach, so it never needs rebuilding while she
    // moves. The click-through outline covers her with hair and skirt at rest: a clickable box around everywhere
    // they could swing would catch clicks meant for windows beside her.
    let started = Instant::now();
    let (frame_min, frame_max) = padded_bounds(&reachable_points(&model, &skeleton, &base, &physics, &LEANS));
    let extent = frame_max - frame_min;
    let silhouette = Silhouette::new(
        reachable_points(&model, &skeleton, &base, &physics, &[])
            .iter()
            .map(|p| (((p.x - frame_min.x) / extent.x) as f64, ((frame_max.y - p.y) / extent.y) as f64)),
        SILHOUETTE_BANDS,
    );
    let size = (CHARACTER_HEIGHT * (extent.x / extent.y) as f64, CHARACTER_HEIGHT);
    log::debug!("framed the reach of every pose and expression in {:.2?}", started.elapsed());
    log::info!("character {:.0}x{:.0}", size.0, size.1);

    // Start settled, so nothing jumps when she first appears.
    physics.pre_roll(1.0, &skeleton.world(&base));
    let seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let face = Face::new(model.expressions.clone(), model.meshes.len(), seed);

    if hyprland::available() && hyprland::layer_animations_enabled() {
        log::warn!(
            "Hyprland animates layer surfaces, so dragging may lag; disable the `layers` and `fadeLayers` animation \
             leaves (or add a no-animation layer rule for namespace `mate`)"
        );
    }

    let conn = Connection::connect_to_env().unwrap_or_else(|e| fail(&format!("cannot connect to Wayland: {e}")));
    let (globals, mut queue) =
        registry_queue_init(&conn).unwrap_or_else(|e| fail(&format!("cannot read Wayland globals: {e}")));
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).unwrap_or_else(|_| fail("wl_compositor is not available"));
    let layer_shell = LayerShell::bind(&globals, &qh)
        .unwrap_or_else(|_| fail("zwlr_layer_shell_v1 is not available; mate needs a wlroots-style compositor such as Hyprland"));
    let display = NonNull::new(conn.backend().display_ptr() as *mut c_void).expect("null wl_display");

    // The GPU is chosen against a bare, role-less surface, which exists only for that.
    let probe = compositor.create_surface(&qh);
    // SAFETY: `probe` outlives the target made from it (dropped on the next line), and the display lives until
    // the end of `main`.
    let renderer = unsafe {
        let (renderer, target) =
            Renderer::new(WaylandHandles { display, surface: surface::surface_ptr(&probe) }, &model, frame_min, frame_max);
        drop(target);
        renderer
    };
    probe.destroy();
    drop(model);

    let now = Instant::now();
    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        display,
        pointer: None,
        pet: None,
        grab: None,
        renderer,
        size,
        silhouette,
        frame_min,
        frame_max,
        animator: Animator::new(&skeleton, base),
        skeleton,
        physics,
        face,
        drag: None,
        pointer_local: None,
        start: now,
        last_draw: now,
        last_update: now,
        exit: false,
    };

    // Two roundtrips: outputs are announced, then their names and logical geometry arrive.
    for _ in 0..2 {
        queue.roundtrip(&mut app).unwrap_or_else(|e| fail(&format!("Wayland roundtrip failed: {e}")));
    }
    let outputs = surface::output_areas(&app.output_state);
    let focused = hyprland::focused_monitor();
    let (output, area) = outputs
        .iter()
        .find(|(o, _)| focused.is_some() && app.output_state.info(o).and_then(|i| i.name) == focused)
        .or(outputs.first())
        .cloned()
        .unwrap_or_else(|| fail("no outputs with a known position and size"));
    let origin = (area.x + (area.w - size.0) / 2.0, area.y + (area.h - size.1) / 2.0);
    log::info!("starting on {} at {:?}", app.output_state.info(&output).and_then(|i| i.name).unwrap_or_default(), origin);
    app.pet = Some(app.new_pet(&qh, output, area, origin));

    while !app.exit {
        if let Err(e) = queue.blocking_dispatch(&mut app) {
            fail(&format!("Wayland connection error: {e}"));
        }
    }
    log::info!("surface closed, exiting");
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
