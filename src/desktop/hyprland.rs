//! Requests over Hyprland's command socket. Every call returns `None` or `false` outside Hyprland or on error.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use serde_json::Value;

static WARNED: AtomicBool = AtomicBool::new(false);

fn socket() -> Option<PathBuf> {
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime).join("hypr").join(sig).join(".socket.sock"))
}

fn request(cmd: &str) -> Option<Value> {
    let path = socket()?;
    let result = (|| -> std::io::Result<String> {
        let mut s = UnixStream::connect(&path)?;
        s.set_read_timeout(Some(Duration::from_millis(100)))?;
        s.write_all(cmd.as_bytes())?;
        let mut reply = String::new();
        s.read_to_string(&mut reply)?;
        Ok(reply)
    })();
    match result.map_err(|e| e.to_string()).and_then(|r| serde_json::from_str(&r).map_err(|e| e.to_string())) {
        Ok(v) => Some(v),
        Err(e) => {
            if !WARNED.swap(true, Ordering::Relaxed) {
                log::warn!("Hyprland request {cmd} failed: {e}");
            }
            None
        }
    }
}

pub fn available() -> bool {
    socket().is_some()
}

/// Global cursor position in logical pixels.
pub fn cursor_pos() -> Option<(i32, i32)> {
    parse_cursor(&request("j/cursorpos")?)
}

pub fn focused_monitor() -> Option<String> {
    parse_focused(&request("j/monitors")?)
}

/// Names of the connected monitors.
pub fn monitors() -> Option<Vec<String>> {
    let v = request("j/monitors")?;
    Some(v.as_array()?.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect())
}

/// Whether any animation that can apply to layer surfaces is in effect.
pub fn layer_animations_enabled() -> bool {
    request("j/animations").is_some_and(|v| parse_layer_animations(&v))
}

fn parse_cursor(v: &Value) -> Option<(i32, i32)> {
    Some((v["x"].as_i64()? as i32, v["y"].as_i64()? as i32))
}

fn parse_focused(v: &Value) -> Option<String> {
    v.as_array()?.iter().find(|m| m["focused"] == true)?["name"].as_str().map(String::from)
}

/// Leaves that are not `overridden` inherit their parent's state, whatever their `enabled` field says.
fn parse_layer_animations(v: &Value) -> bool {
    const PARENT: &[(&str, &str)] = &[
        ("layers", "global"),
        ("layersIn", "layers"),
        ("layersOut", "layers"),
        ("fade", "global"),
        ("fadeLayers", "fade"),
        ("fadeLayersIn", "fadeLayers"),
        ("fadeLayersOut", "fadeLayers"),
    ];
    let Some(leaves) = v.get(0).and_then(Value::as_array) else { return false };
    let enabled = |mut name: &str| loop {
        let leaf = leaves.iter().find(|l| l["name"] == name);
        if let Some(l) = leaf.filter(|l| l["overridden"] == true || name == "global") {
            return l["enabled"] == true;
        }
        match PARENT.iter().find(|(child, _)| *child == name) {
            Some((_, parent)) => name = parent,
            None => return false,
        }
    };
    ["layersIn", "layersOut", "fadeLayersIn", "fadeLayersOut"].into_iter().any(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_reply() {
        let v: Value = serde_json::from_str("\n{\n    \"x\": -1492,\n    \"y\": 856\n}\n").unwrap();
        assert_eq!(parse_cursor(&v), Some((-1492, 856)));
    }

    #[test]
    fn focused_reply() {
        let v: Value =
            serde_json::from_str(r#"[{"name":"HDMI-A-1","focused":false},{"name":"DP-3","focused":true}]"#).unwrap();
        assert_eq!(parse_focused(&v).as_deref(), Some("DP-3"));
    }

    #[test]
    fn animations_inherit_unless_overridden() {
        let reply = |global: bool, layers: Option<bool>| {
            let mut leaves = vec![
                serde_json::json!({"name": "global", "overridden": true, "enabled": global}),
                serde_json::json!({"name": "layersIn", "overridden": false, "enabled": true}),
                serde_json::json!({"name": "fadeLayersIn", "overridden": false, "enabled": true}),
            ];
            if let Some(on) = layers {
                leaves.push(serde_json::json!({"name": "layers", "overridden": true, "enabled": on}));
            }
            serde_json::json!([leaves, []])
        };
        // The user's setup: global off, nothing re-enabled, although the leaves say `enabled: true`.
        assert!(!parse_layer_animations(&reply(false, None)));
        assert!(parse_layer_animations(&reply(false, Some(true))));
        assert!(parse_layer_animations(&reply(true, None)));
    }
}
