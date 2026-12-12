//! Where she was, kept across restarts in `state.json` next to the log: her output, position and stance.

use serde_json::{Value, json};

use crate::{motion::stance::Stance, shell::daemon::state_path};

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub output: String,
    /**
    Her waist (`Stances::waist`) in global logical pixels, which no frame size changes. On an edge, the
    coordinate across it is the edge's own, as placing her on it decides that one.
    */
    pub waist: (f64, f64),
    /// Whether she is on an edge, the one her stance takes (the bottom for `Stand` and `Sit`).
    pub attached: bool,
    pub stance: Stance,
    /// Her size, `App::zoom`.
    pub zoom: f64,
}

impl Saved {
    fn to_json(&self) -> String {
        let v = json!({
            "output": self.output,
            "waist": [self.waist.0, self.waist.1],
            "attached": self.attached,
            "stance": format!("{:?}", self.stance),
            "zoom": self.zoom,
        });
        format!("{v:#}\n")
    }

    fn parse(text: &str) -> Option<Saved> {
        let v: Value = serde_json::from_str(text).ok()?;
        let stance = v["stance"].as_str()?;
        Some(Saved {
            output: v["output"].as_str()?.into(),
            waist: (v["waist"][0].as_f64()?, v["waist"][1].as_f64()?),
            attached: v["attached"].as_bool()?,
            // Only stances she can rest in come back.
            stance: Stance::ALL
                .into_iter()
                .filter(|s| !matches!(s, Stance::Lifted | Stance::Walk(_)))
                .find(|s| format!("{s:?}") == stance)?,
            // Files from before zooming have none.
            zoom: v["zoom"].as_f64().unwrap_or(1.0),
        })
    }

    pub fn load() -> Option<Saved> {
        Saved::parse(&std::fs::read_to_string(state_path("state.json")).ok()?)
    }

    /// Writes through a temporary file, so a kill mid-write leaves the last state whole.
    pub fn store(&self) {
        let path = state_path("state.json");
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, self.to_json()).and_then(|_| std::fs::rename(&tmp, &path)) {
            log::warn!("cannot save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::stance::Side;

    #[test]
    fn round_trips_and_refuses_passing_stances() {
        let s = Saved { output: "DP-3".into(), waist: (2600.0, 0.0), attached: true, stance: Stance::Sit, zoom: 1.3 };
        assert_eq!(Saved::parse(&s.to_json()), Some(s.clone()));
        let old = r#"{"output": "DP-3", "waist": [2600.0, 0.0], "attached": true, "stance": "Sit"}"#;
        assert_eq!(Saved::parse(old), Some(Saved { zoom: 1.0, ..s.clone() }));
        // Clinging to a side edge is gone; files from before still name it.
        assert_eq!(Saved::parse(&s.to_json().replace("Sit", "Cling(Left)")), None);
        let walking = Saved { stance: Stance::Walk(Side::Left), ..s };
        assert_eq!(Saved::parse(&walking.to_json()), None);
        assert_eq!(Saved::parse("not json"), None);
    }
}
