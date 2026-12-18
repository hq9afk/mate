//! `mate scale`, `visibility`, `move`, `sit` and `info`: talk to the running mate over `mate.sock`, print, and exit.

use std::{ffi::OsString, os::unix::net::UnixDatagram, process::exit, time::Duration};

use crate::{
    desktop::hyprland,
    shell::{
        app::round_scale,
        command::parse_command,
        daemon::state_path,
        saved::{load_scale, store_scale},
    },
};

/// Runs the subcommand `args` start with and exits; returns if they start with none.
pub fn run(args: &[OsString]) {
    let Some((verb, rest)) = args.split_first() else { return };
    match verb.to_str() {
        Some("scale") => scale(rest),
        Some("visibility") => visibility(rest),
        Some("info") => info(rest),
        Some(verb @ ("move" | "sit")) => place(verb, rest),
        _ => {}
    }
}

/**
`mate scale set <output> <scale>`: sets the scale in the running mate, else in `state.json`, and prints it.
`mate scale info`: prints the saved scale of each connected output, else of each saved one.
*/
fn scale(args: &[OsString]) -> ! {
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
        exit(0);
    }
    let parsed = match args {
        [set, output, value] if set == "set" => {
            value.to_str().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).map(|v| (output, v))
        }
        _ => None,
    };
    let Some((output, value)) = parsed else {
        eprintln!("usage: mate scale set <output> <scale> | mate scale info");
        exit(2);
    };
    let (output, value) = (output.to_string_lossy(), round_scale(value));
    let sent = UnixDatagram::unbound()
        .and_then(|s| s.send_to(format!("scale {output} {value:.2}").as_bytes(), state_path("mate.sock")));
    // No mate running: it reads the file at its next start.
    if sent.is_err()
        && let Err(e) = store_scale(&output, value)
    {
        eprintln!("cannot save state.json: {e}");
        exit(1);
    }
    println!("{output} {value:.2}");
    exit(0);
}

/// `mate visibility show|hide|toggle`: shows or hides the running mate's model, and prints `shown` or `hidden`.
fn visibility(args: &[OsString]) -> ! {
    let Some(verb) = (match args {
        [v] => v.to_str().filter(|v| matches!(*v, "show" | "hide" | "toggle")),
        _ => None,
    }) else {
        eprintln!("usage: mate visibility show|hide|toggle");
        exit(2);
    };
    answer(ask(&format!("visibility {verb}")));
}

/// `mate info`: prints the running mate's model path, output, position (as `mate move` takes it) and stance.
fn info(args: &[OsString]) -> ! {
    if !args.is_empty() {
        eprintln!("usage: mate info");
        exit(2);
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
fn place(verb: &str, args: &[OsString]) -> ! {
    let words: Option<Vec<_>> = args.iter().map(|a| a.to_str()).collect();
    let text = words.map(|w| format!("{verb} {}", w.join(" "))).filter(|t| parse_command(t).is_some());
    let Some(text) = text else {
        match verb {
            "sit" => eprintln!("usage: mate sit [<output>] [left|center|right|<x>]"),
            _ => eprintln!("usage: mate move [<output>] [<top|center|bottom> <left|center|right> | center | <x> <y>]"),
        }
        exit(2);
    };
    // Refusals start with `no `: `no output DP-9`, `no outer bottom edge there on DP-1`.
    let reply = ask(&text).and_then(|r| if r.starts_with("no ") { Err(r) } else { Ok(r) });
    answer(reply);
}

/// Sends `text` to the running mate and waits for its reply.
fn ask(text: &str) -> Result<String, String> {
    // Bound to a path, so the mate can answer.
    let path = state_path(&format!("mate-cli-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = UnixDatagram::bind(&path).map_err(|e| format!("cannot bind {}: {e}", path.display())).and_then(|s| {
        s.send_to(text.as_bytes(), state_path("mate.sock")).map_err(|_| "mate is not running".to_string())?;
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
            exit(0);
        }
        Err(e) => {
            eprintln!("{e}");
            exit(1);
        }
    }
}
