//! The command line: `mate <verb> [<value>] [-o <output>]`. All but `start` talk to the running mate over `mate.sock`, print, and exit.

use std::{ffi::OsString, os::unix::net::UnixDatagram, path::PathBuf, process::exit, time::Duration};

use crate::{
    desktop::hyprland,
    shell::{
        app::round_scale,
        command::{Command, parse_command, take_output},
        daemon::state_path,
        saved::{load_scale, store_scale},
    },
};

const USAGE: &str = "\
usage: mate [<command>]

  start [--debug] [<model>]      start mate (the default); --debug stays in the foreground
  stop                           stop the running mate
  info                           show the model, output, position, stance, scale and visibility
  show | hide | toggle           show or hide the model
  move [<position>] [-o <output>]
                                 stand the model at <top|center|bottom> <left|center|right>,
                                 center, or <x> <y>; at its startup spot without a position
  sit [<side>] [-o <output>]     seat it on the bottom edge: left, center, right or <x>
  scale [<value>] [-o <output>]  set the scale, or show it without a value
  help, -h, --help               show this help
  -V, --version                  show the version

-o, --output defaults to the output the model is on.
<x> and <y> are logical pixels from the output's top left.";

const NOT_RUNNING: &str = "mate is not running";

/// What `mate start` was given.
#[derive(Debug, Default, PartialEq)]
pub struct Start {
    pub debug: bool, // in the foreground, with debug logging
    pub model: Option<PathBuf>,
}

/// Returns the options to start with, for `mate` and `mate start`; runs any other command and exits.
pub fn run(args: &[OsString]) -> Start {
    let Some((verb, rest)) = args.split_first() else { return Start::default() };
    if verb == "start" && !rest.iter().any(|a| a == "-h" || a == "--help") {
        return parse_start(rest).unwrap_or_else(|| bad_usage(args));
    }
    let Some(mut words) = args.iter().map(|a| a.to_str()).collect::<Option<Vec<_>>>() else { bad_usage(args) };
    if words[0] == "help" || words.iter().any(|w| matches!(*w, "-h" | "--help")) {
        answer(Ok(USAGE.into()));
    }
    if matches!(words.as_slice(), ["-V" | "--version"]) {
        answer(Ok(concat!("mate ", env!("CARGO_PKG_VERSION")).into()));
    }
    let text = words.join(" ");
    if let Some(command) = parse_command(&text) {
        answer(match (ask(&text), command) {
            // It reads the file at its next start.
            (Err(e), Command::Scale(output, value)) if e == NOT_RUNNING => scale_offline(output, value),
            (reply, _) => reply,
        });
    }
    match take_output(&mut words) {
        Some(output) if words == ["scale"] => answer(scales(output)),
        _ => bad_usage(args),
    }
}

/// `[--debug] [<model>]`, in either order.
fn parse_start(args: &[OsString]) -> Option<Start> {
    let mut start = Start::default();
    for arg in args {
        if arg == "--debug" {
            start.debug = true;
        } else if arg.to_string_lossy().starts_with('-') || start.model.is_some() {
            return None;
        } else {
            start.model = Some(arg.into());
        }
    }
    Some(start)
}

fn bad_usage(args: &[OsString]) -> ! {
    let words: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    eprintln!("bad command: mate {}\n\n{USAGE}", words.join(" "));
    exit(2);
}

/// The saved scale of `output`, else of each connected output, else of each saved one.
fn scales(output: Option<String>) -> Result<String, String> {
    let scale = load_scale();
    let connected = hyprland::monitors();
    let names = match output {
        Some(name) => {
            let known = scale.contains_key(&name) || connected.is_none_or(|c| c.contains(&name));
            if !known {
                return Err(format!("no output {name}"));
            }
            vec![name]
        }
        None => {
            let mut names = connected.unwrap_or_else(|| scale.keys().cloned().collect());
            names.sort();
            names
        }
    };
    let line = |name: String| match scale.get(&name) {
        Some(v) => format!("{name} {v:.2}"),
        None => format!("{name} unset"),
    };
    Ok(names.into_iter().map(line).collect::<Vec<_>>().join("\n"))
}

/// Saves the scale with no mate running.
fn scale_offline(output: Option<String>, value: f64) -> Result<String, String> {
    let output = output.ok_or_else(|| format!("{NOT_RUNNING}; name an output with -o"))?;
    let value = round_scale(value);
    store_scale(&output, value).map_err(|e| format!("cannot save state.json: {e}"))?;
    Ok(format!("{output} {value:.2}"))
}

/// Sends `text` to the running mate and waits for its reply, `ok <result>` or `err <error>`.
fn ask(text: &str) -> Result<String, String> {
    // Bound to a path, so the mate can answer.
    let path = state_path(&format!("mate-cli-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = UnixDatagram::bind(&path).map_err(|e| format!("cannot bind {}: {e}", path.display())).and_then(|s| {
        s.send_to(text.as_bytes(), state_path("mate.sock")).map_err(|_| NOT_RUNNING.to_string())?;
        let mut buf = [0u8; 4096]; // `mate info` carries the model's path
        s.set_read_timeout(Some(Duration::from_secs(1)))
            .and_then(|_| s.recv(&mut buf))
            .map(|n| String::from_utf8_lossy(&buf[..n]).into_owned())
            .map_err(|_| "mate did not answer; restart it if it predates this command".to_string())
    });
    let _ = std::fs::remove_file(&path);
    parse_reply(&reply?)
}

fn parse_reply(reply: &str) -> Result<String, String> {
    match reply.split_once(' ') {
        Some(("ok", r)) => Ok(r.into()),
        Some(("err", e)) => Err(e.into()),
        // An older mate replies without either.
        _ => Err("the running mate is another version; restart it".into()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_takes_debug_and_one_model() {
        let parse = |args: &[&str]| parse_start(&args.iter().map(OsString::from).collect::<Vec<_>>());
        let start = |debug, model: Option<&str>| Some(Start { debug, model: model.map(Into::into) });
        assert_eq!(parse(&[]), start(false, None));
        assert_eq!(parse(&["a.vrm"]), start(false, Some("a.vrm")));
        assert_eq!(parse(&["--debug", "a.vrm"]), start(true, Some("a.vrm")));
        assert_eq!(parse(&["a.vrm", "--debug"]), start(true, Some("a.vrm")));
        assert_eq!(parse(&["a.vrm", "b.vrm"]), None);
        assert_eq!(parse(&["--dbug"]), None);
    }

    #[test]
    fn replies_are_marked() {
        assert_eq!(parse_reply("ok DP-1 1.20"), Ok("DP-1 1.20".into()));
        assert_eq!(parse_reply("err no output DP-9"), Err("no output DP-9".into()));
        assert!(parse_reply("shown").is_err());
    }
}
