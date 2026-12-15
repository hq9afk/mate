//! User tuning in `$XDG_CONFIG_HOME/mate/settings.toml` (else `~/.config/mate`); every key is optional and defaults to the code's constants.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{motion::physics::MAX_STEPS, render::SAMPLES, shell::app::IDLE_FRAME};

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub model: Option<PathBuf>,      // `[model] path`, relative to the config directory
    pub msaa: u32,                   // samples: 1, 2, 4 or 8
    pub idle_frame: Duration,        // from `idle_fps`
    pub min_frame: Option<Duration>, // from `max_fps`; `None` (0, the default): every frame callback
    pub max_texture: u32,            // px, largest side; 0 keeps full size
    pub physics_max_steps: u32,
    pub fixed_frame: bool, // one surface size for every stance
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            model: None,
            msaa: SAMPLES,
            idle_frame: IDLE_FRAME,
            min_frame: None,
            max_texture: 0,
            physics_max_steps: MAX_STEPS,
            fixed_frame: false,
        }
    }
}

impl Settings {
    /// Reads `settings.toml` if there is one; anything it lacks or gets wrong keeps its default.
    pub fn load() -> Settings {
        let var = |k| std::env::var(k).unwrap_or_default();
        let config = var("XDG_CONFIG_HOME");
        let dir = if config.is_empty() { PathBuf::from(var("HOME")).join(".config") } else { PathBuf::from(config) }
            .join("mate");
        let path = dir.join("settings.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                log::info!("reading {}", path.display());
                Settings::parse(&text, &dir)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => {
                log::warn!("cannot read {}: {e}", path.display());
                Settings::default()
            }
        }
    }

    /// `[section]`, `key = integer`, `key = "string"` and `#` comments: all these keys need.
    fn parse(text: &str, dir: &Path) -> Settings {
        let mut s = Settings::default();
        let mut section = "";
        for (n, line) in text.lines().enumerate() {
            // A `#` after the last quote starts a comment.
            let after = line.rfind('"').map_or(0, |i| i + 1);
            let line = line[..line[after..].find('#').map_or(line.len(), |i| after + i)].trim();
            if line.is_empty() {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                log::warn!("settings.toml line {}: expected `key = value`", n + 1);
                continue;
            };
            let (key, value) = (format!("{section}.{}", key.trim()), value.trim());
            let int = value.parse::<u32>().ok();
            let ok = match key.as_str() {
                "model.path" => {
                    value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).map(|v| s.model = Some(dir.join(v)))
                }
                "performance.msaa" => int.filter(|n| [1, 2, 4, 8].contains(n)).map(|n| s.msaa = n),
                "performance.idle_fps" => int
                    .filter(|n| (1..=1000).contains(n))
                    .map(|n| s.idle_frame = Duration::from_secs_f64(1.0 / n as f64)),
                "performance.max_fps" => int.filter(|&n| n <= 1000).map(|n| {
                    s.min_frame = (n > 0).then(|| Duration::from_secs_f64(1.0 / n as f64));
                }),
                "performance.max_texture" => int.map(|n| s.max_texture = n),
                "performance.physics_max_steps" => int.filter(|&n| n >= 1).map(|n| s.physics_max_steps = n),
                "performance.fixed_frame" => int.filter(|&n| n <= 1).map(|n| s.fixed_frame = n == 1),
                _ => {
                    log::warn!("settings.toml line {}: unknown key `{key}`", n + 1);
                    continue;
                }
            };
            if ok.is_none() {
                log::warn!("settings.toml line {}: bad value for `{key}`: {value}", n + 1);
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_only_good_keys() {
        let text = r#"
            # low power
            [model]
            path = "a#b.vrm" # comment
            [performance]
            msaa = 1
            idle_fps = 15
            max_fps = 30
            max_texture = big
            physics_max_steps = 0
            colour = 3
        "#;
        let s = Settings::parse(text, Path::new("/cfg"));
        let want = Settings {
            model: Some("/cfg/a#b.vrm".into()),
            msaa: 1,
            idle_frame: Duration::from_secs_f64(1.0 / 15.0),
            min_frame: Some(Duration::from_secs_f64(1.0 / 30.0)),
            ..Settings::default()
        };
        assert_eq!(s, want);
        let parse = |t| Settings::parse(t, Path::new("/cfg")).min_frame;
        assert_eq!(parse("[performance]\nmax_fps = 0"), None);
        assert_eq!(parse("[performance]\nmax_fps = 1001"), None);
        assert_eq!(Settings::parse("", Path::new("/cfg")), Settings::default());
        let absolute = Settings::parse("[model]\npath = \"/models/b.vrm\"", Path::new("/cfg"));
        assert_eq!(absolute.model, Some("/models/b.vrm".into()));
        let fixed = |t| Settings::parse(t, Path::new("/cfg")).fixed_frame;
        assert!(fixed("[performance]\nfixed_frame = 1"));
        assert!(!fixed("[performance]\nfixed_frame = 0"));
        assert!(!fixed("[performance]\nfixed_frame = 2"));
        assert!(!fixed(""));
    }
}
