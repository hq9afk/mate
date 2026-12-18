mod avatar;
mod desktop;
mod motion;
mod render;
mod shell;

use std::{
    collections::HashMap,
    ffi::c_void,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    ptr::NonNull,
    time::{Duration, Instant, SystemTime},
};

use smithay_client_toolkit::{
    compositor::CompositorState, output::OutputState, registry::RegistryState, seat::SeatState,
    shell::wlr_layer::LayerShell,
};
use wayland_client::{Connection, EventQueue, backend::WaylandError, globals::registry_queue_init};

use avatar::{expression::Face, model::Model, skeleton::Skeleton};
use desktop::{behaviour::Behaviour, geometry::fresh_spot, hyprland};
use motion::{
    animation::{Animator, Stances, stand_pose},
    clip::Clips,
    colliders,
    physics::Physics,
    stance::Stance,
};
use render::{Renderer, WaylandHandles};
use shell::{
    app::{App, round_scale},
    saved::{Saved, load_scale, store_scale},
    surface,
};

const CHARACTER_HEIGHT: f64 = 500.0; // px
const SILHOUETTE_BANDS: usize = 64; // rows in the click outline

/**
`mate [debug] [model]`: in the background, logging to `~/.local/state/mate/mate.log`; with `debug`, in the
foreground, logging to the terminal too and with debug detail. `mate scale set <output> <scale>` and `mate scale info` set and show the scale per output. `mate visibility show|hide|toggle` shows or hides the running mate's model. `mate move [<output>] [<position>]` and `mate sit [<output>] [<side>]` move it. `mate info` shows its model, output, position and stance.
*/
fn main() {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "scale") {
        scale_command(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "visibility") {
        visibility_command(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "info") {
        info_command(&args[1..]);
    }
    if let Some(verb) = args.first().and_then(|a| a.to_str()).filter(|a| matches!(*a, "move" | "sit")) {
        place_command(verb, &args[1..]);
    }
    let debug = args.first().is_some_and(|a| a == "debug");
    if debug {
        args.remove(0);
    }
    shell::daemon::init_log(debug);
    // Before the fork, so the refusal reaches the terminal.
    if !shell::daemon::lock_instance() {
        fail("mate is already running");
    }
    let socket = shell::daemon::command_socket();
    let settings = shell::settings::Settings::load();
    // Before the daemon leaves the working directory.
    let path = std::path::absolute(model_path(args.pop(), settings.model.clone()))
        .unwrap_or_else(|e| fail(&format!("bad model path: {e}")));
    // Before any thread starts, so the fork is sound.
    if !debug {
        shell::daemon::daemonize();
    }
    let started = Instant::now();
    let model = Model::load(&path).unwrap_or_else(|e| fail(&format!("cannot load model: {e}")));
    log::info!("loaded {} in {:.2?}", path.display(), started.elapsed());

    let skeleton = Skeleton::new(&model);
    let started = Instant::now();
    let clips = Clips::load(&clips_dir(&path), &skeleton);
    log::info!(
        "loaded {} idle actions{}{}{} in {:.2?}",
        clips.idles.len(),
        if clips.stand.is_some() { ", the stand" } else { "" },
        if clips.dragging.is_some() { ", the dragging loop" } else { "" },
        if clips.sit.is_some() { ", the sit" } else { "" },
        started.elapsed()
    );
    let base = stand_pose(&skeleton, &clips);
    let colliders = colliders::build(&model, &skeleton, &base);
    for c in &colliders {
        log::debug!("collider on node {}: radius {:.3} m, length {:.3} m", c.node, c.radius, c.a.distance(c.b));
    }
    let mut physics = Physics::new(&model, &skeleton, &base, colliders);
    physics.max_steps = settings.physics_max_steps;

    /*
    Each stance's frame covers every pose the animator and physics can reach in it, so it never needs
    rebuilding while the model moves. Its click-through outline covers the model with hair and skirt at rest: a
    clickable box around everywhere they could swing would catch clicks meant for windows beside it.
    */
    let started = Instant::now();
    let mut stances = Stances::build(&model, &skeleton, &base, &physics, clips, SILHOUETTE_BANDS);
    let outlines = std::mem::take(&mut stances.outlines);
    // Start settled on the standing bases, so nothing jumps when the model first appears.
    physics.rebase(&stances.bases[Stance::Stand.index()]);
    physics.pre_roll(1.0, &skeleton.world(&base));
    let actions = stances.clips.idles.len();
    log::info!("framed the reach of every stance and expression in {:.2?}", started.elapsed());
    let (stand_min, stand_max) = stances.frames[Stance::Stand.index()];
    let ppm = CHARACTER_HEIGHT / (stand_max.y - stand_min.y) as f64; // px/m, all stances
    let named = Stance::ALL.iter().map(|s| (format!("{s:?}"), stances.frames[s.index()]));
    for (name, (min, max)) in
        named.chain([("idle actions".to_string(), stances.acting), ("surface".to_string(), stances.surface_frame())])
    {
        log::debug!(
            "{name}: {:.0}x{:.0}",
            ((max.x - min.x) as f64 * ppm).ceil(),
            ((max.y - min.y) as f64 * ppm).ceil()
        );
    }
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
    let layer_shell = LayerShell::bind(&globals, &qh).unwrap_or_else(|_| {
        fail("zwlr_layer_shell_v1 is not available; mate needs a wlroots-style compositor such as Hyprland")
    });
    let display = NonNull::new(conn.backend().display_ptr() as *mut c_void).expect("null wl_display");

    let probe = compositor.create_surface(&qh); // bare surface to pick the GPU

    /*
    SAFETY: `probe` outlives the target made from it (dropped on the next line), and the display lives until
    the end of `main`.
    */
    let renderer = unsafe {
        let (renderer, target) = Renderer::new(
            WaylandHandles { display, surface: surface::surface_ptr(&probe) },
            &model,
            (stand_min, stand_max),
            &settings,
        );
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
        model: path,
        socket,
        hidden: false,
        pet: None,
        grab: None,
        renderer,
        size: (0.0, 0.0),
        frame: (stand_min, stand_max),
        pending_frame: None,
        ppm,
        base_ppm: ppm,
        zoom: 1.0,
        scale: HashMap::new(),
        shown_ppm: ppm,
        outlines,
        animator: Animator::new(&skeleton, &stances, Stance::Stand),
        stances,
        skeleton,
        physics,
        face,
        behaviour: Behaviour::new(seed.rotate_left(32), ppm, actions),
        drag: None,
        attached: None,
        carry: (0.0, 0.0),
        unsnapped: None,
        motion: (0.0, 0.0),
        pointer_local: None,
        last_cursor: None,
        cursor_moved: now,
        cursor: None,
        last_poll: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
        saved: None,
        idle_frame: settings.idle_frame,
        min_frame: settings.min_frame,
        fixed_frame: settings.fixed_frame,
        wake: None,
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
    let first = surface::start_output(&app.output_state, &outputs, None)
        .unwrap_or_else(|| fail("no outputs with a known position and size"));
    let saved = Saved::load();
    app.scale = load_scale();
    // The saved output, if it still holds the saved waist; a moved or resized monitor starts afresh.
    let named = |s: &Saved| {
        outputs.iter().position(|(o, a)| {
            app.output_state.info(o).and_then(|i| i.name).as_deref() == Some(&s.output)
                && a.distance_sq(s.waist.0, s.waist.1) == 0.0
        })
    };
    let saved = saved.and_then(|s| named(&s).map(|i| (i, s)));
    let start = saved.as_ref().map_or(first, |(i, _)| *i);
    // The starting output's zoom, before any pixel size is taken.
    let zoom = app.output_zoom(&outputs[start].0);
    app.set_zoom(zoom);
    app.shown_ppm = app.ppm;
    app.frame = app.fit(app.frame);
    app.size = app.size_of(app.frame);
    app.renderer.set_frame(app.frame.0, app.frame.1);
    let soles = app.px(app.anchor(Stance::Stand));
    let areas: Vec<_> = outputs.iter().map(|(_, a)| *a).collect();
    let (output, area, origin) = match saved {
        // Where the model was: the frame keeps the waist in place as it resizes; `follow_edge` puts it on its edge.
        Some((i, s)) => {
            app.animator = Animator::new(&app.skeleton, &app.stances, s.stance);
            app.behaviour.reset(s.stance);
            let w = app.px(app.stances.waist);
            let origin = (s.waist.0 - w.0, s.waist.1 - w.1);
            app.attached = s.attached.then_some((0.0, 0.0));
            (outputs[i].0.clone(), areas[i], origin)
        }
        // Standing on the middle of the longest outer stretch of the bottom edge, else of the whole edge.
        None => {
            let (origin, outer) = fresh_spot(&areas, start, soles);
            app.attached = outer.then_some((0.0, 0.0));
            (outputs[start].0.clone(), areas[start], origin)
        }
    };
    log::info!(
        "starting on {} at {:.0}, {:.0}",
        app.output_state.info(&output).and_then(|i| i.name).unwrap_or_default(),
        origin.0,
        origin.1
    );
    app.pet = Some(app.new_pet(&qh, output, area, origin));

    while !app.exit {
        if let Err(e) = dispatch(&mut queue, &mut app) {
            fail(&format!("Wayland connection error: {e}"));
        }
    }
    log::info!("surface closed, exiting");
}

/**
One turn of the main loop: dispatches what has arrived, ticks once `app.wake` has passed, else waits for the
compositor until then. While the model is held, events tick at once, so a press is not left waiting for an idle frame.
*/
fn dispatch(queue: &mut EventQueue<App>, app: &mut App) -> Result<(), String> {
    let qh = queue.handle();
    let events = queue.dispatch_pending(app).map_err(|e| e.to_string())?;
    if let Some(wake) = app.wake
        && (Instant::now() >= wake || (events > 0 && app.drag.is_some()))
    {
        app.tick(&qh);
    }
    match queue.flush() {
        Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        r => r.map_err(|e| e.to_string())?,
    }
    // Events already queued: dispatch them first.
    let Some(guard) = queue.prepare_read() else { return Ok(()) };
    let timeout = app.wake.map_or(-1, |w| {
        let ns = w.saturating_duration_since(Instant::now()).as_nanos();
        ns.div_ceil(1_000_000).min(i32::MAX as u128) as i32 // ms, rounded up so it never wakes early
    });
    let pollfd = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // A negative fd is skipped by `poll`.
    let socket = app.socket.as_ref().map_or(-1, |s| s.as_raw_fd());
    let mut fds = [pollfd(guard.connection_fd().as_raw_fd()), pollfd(socket)];
    // SAFETY: two valid `pollfd`s, borrowed for the call.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if ready > 0 && fds[0].revents != 0 {
        match guard.read() {
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            r => _ = r.map_err(|e| e.to_string())?,
        }
    } else {
        /*
        Cancels the prepared read before running commands: while one is held, a read elsewhere, like Mesa's roundtrip
        when a swapchain is presented or torn down, waits for it, deadlocking this thread.
        */
        drop(guard);
    }
    let mut buf = [0u8; 256];
    while fds[1].revents != 0
        && let Some(Ok((n, from))) = app.socket.as_ref().map(|s| s.recv_from(&mut buf))
    {
        let reply = app.command(&qh, &String::from_utf8_lossy(&buf[..n]));
        // An unbound sender, like `mate scale`'s, has no path to answer.
        if let (Some(reply), Some(to), Some(socket)) = (reply, from.as_pathname(), &app.socket)
            && let Err(e) = socket.send_to(reply.as_bytes(), to)
        {
            log::warn!("cannot reply to {}: {e}", to.display());
        }
    }
    Ok(())
}

/// The given path, else `settings.toml`'s, else the installed default, else the copy in the source tree for development.
fn model_path(arg: Option<std::ffi::OsString>, configured: Option<PathBuf>) -> PathBuf {
    if let Some(path) = arg.map(PathBuf::from).or(configured) {
        return path;
    }
    let installed = Path::new("/usr/share/mate/keqing.vrm");
    if installed.exists() {
        return installed.into();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/keqing.vrm")
}

/// `clips/` beside the model, else the installed clips, else the source tree's; they fit any humanoid rig.
fn clips_dir(model: &Path) -> PathBuf {
    let beside = model.parent().unwrap_or(Path::new(".")).join("clips");
    let others = [Path::new("/usr/share/mate/clips").into(), Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/clips")];
    std::iter::once(beside.clone()).chain(others).find(|d| d.is_dir()).unwrap_or(beside)
}

/**
`mate scale set <output> <scale>`: sets the scale in the running mate, else in `state.json`, and prints it.
`mate scale info`: prints the saved scale of each connected output, else of each saved one.
*/
fn scale_command(args: &[std::ffi::OsString]) -> ! {
    if let [info] = args
        && info == "info"
    {
        let scale = load_scale();
        let mut names = hyprland::monitors().unwrap_or_else(|| scale.keys().cloned().collect());
        names.sort();
        for name in names {
            match scale.get(&name) {
                Some(v) => println!("{name} {v:.2}"),
                None => println!("{name} unset"),
            }
        }
        std::process::exit(0);
    }
    let parsed = match args {
        [set, output, value] if set == "set" => {
            value.to_str().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).map(|v| (output, v))
        }
        _ => None,
    };
    let Some((output, value)) = parsed else {
        eprintln!("usage: mate scale set <output> <scale> | mate scale info");
        std::process::exit(2);
    };
    let (output, value) = (output.to_string_lossy(), round_scale(value));
    let path = shell::daemon::state_path("mate.sock");
    let sent = std::os::unix::net::UnixDatagram::unbound()
        .and_then(|s| s.send_to(format!("scale {output} {value:.2}").as_bytes(), &path));
    // No mate running: it reads the file at its next start.
    if sent.is_err()
        && let Err(e) = store_scale(&output, value)
    {
        eprintln!("cannot save state.json: {e}");
        std::process::exit(1);
    }
    println!("{output} {value:.2}");
    std::process::exit(0);
}

/// `mate visibility show|hide|toggle`: shows or hides the running mate's model, and prints `shown` or `hidden`.
fn visibility_command(args: &[std::ffi::OsString]) -> ! {
    let Some(verb) = (match args {
        [v] => v.to_str().filter(|v| matches!(*v, "show" | "hide" | "toggle")),
        _ => None,
    }) else {
        eprintln!("usage: mate visibility show|hide|toggle");
        std::process::exit(2);
    };
    answer(ask(&format!("visibility {verb}")));
}

/// `mate info`: prints the running mate's model path, output, position (as `mate move` takes it) and stance.
fn info_command(args: &[std::ffi::OsString]) -> ! {
    if !args.is_empty() {
        eprintln!("usage: mate info");
        std::process::exit(2);
    }
    answer(ask("info"));
}

/**
`mate move [<output>] [<top|center|bottom> <left|center|right> | center | <x> <y>]`: stands the running mate's model
there, at its startup spot on `<output>` without a position. `mate sit [<output>] [left|center|right|<x>]`: seats it
on the bottom edge, in the middle without a side. `<x>` and `<y>` are integer logical pixels from the output's top
left, where the feet or seat go under the hips, clamped to keep the model on the output. Either prints the output it
is on.
*/
fn place_command(verb: &str, args: &[std::ffi::OsString]) -> ! {
    let words: Option<Vec<_>> = args.iter().map(|a| a.to_str()).collect();
    let text = words.map(|w| format!("{verb} {}", w.join(" "))).filter(|t| shell::app::parse_command(t).is_some());
    let Some(text) = text else {
        match verb {
            "sit" => eprintln!("usage: mate sit [<output>] [left|center|right|<x>]"),
            _ => eprintln!("usage: mate move [<output>] [<top|center|bottom> <left|center|right> | center | <x> <y>]"),
        }
        std::process::exit(2);
    };
    // Refusals start with `no `: `no output DP-9`, `no outer bottom edge there on DP-1`.
    let reply = ask(&text).and_then(|r| if r.starts_with("no ") { Err(r) } else { Ok(r) });
    answer(reply);
}

/// Sends `text` to the running mate and waits for its reply.
fn ask(text: &str) -> Result<String, String> {
    // Bound to a path, so the mate can answer.
    let path = shell::daemon::state_path(&format!("mate-cli-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = std::os::unix::net::UnixDatagram::bind(&path)
        .map_err(|e| format!("cannot bind {}: {e}", path.display()))
        .and_then(|s| {
            s.send_to(text.as_bytes(), shell::daemon::state_path("mate.sock"))
                .map_err(|_| "mate is not running".to_string())?;
            let mut buf = [0u8; 4096]; // `mate info` carries the model's path
            s.set_read_timeout(Some(Duration::from_secs(1)))
                .and_then(|_| s.recv(&mut buf))
                .map(|n| String::from_utf8_lossy(&buf[..n]).into_owned())
                // An older mate drops commands it doesn't know.
                .map_err(|_| "mate did not answer; restart it if it predates this command".to_string())
        });
    let _ = std::fs::remove_file(&path);
    reply
}

/// Prints the reply and exits 0, else the error and exits 1.
fn answer(reply: Result<String, String>) -> ! {
    match reply {
        Ok(r) => {
            println!("{r}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn fail(msg: &str) -> ! {
    log::error!("{msg}");
    std::process::exit(1);
}
