//! Where the model was, kept across restarts in `state.json` next to the log: its output, position and stance.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::{motion::stance::Stance, shell::daemon::state_path};

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub output: String,
    pub waist: (f64, f64), // global px; on an edge, its coordinate
    pub attached: bool,    // on a bottom edge
    pub stance: Stance,
    pub scale: HashMap<String, f64>, // `App::scale`
}

impl Saved {
    fn to_json(&self) -> String {
        let v = json!({
            "output": self.output,
            "waist": [self.waist.0, self.waist.1],
            "attached": self.attached,
            "stance": format!("{:?}", self.stance),
            "scale": self.scale,
        });
        format!("{v:#}\n")
    }

    fn parse(text: &str) -> Option<Saved> {
        let v: Value = serde_json::from_str(text).ok()?;
        let stance = v["stance"].as_str()?;
        let output: String = v["output"].as_str()?.into();
        let scale = match v["scale"].as_object() {
            Some(m) => m.iter().filter_map(|(k, z)| Some((k.clone(), z.as_f64()?))).collect(),
            // Files from before zoom per output: one zoom, for the saved output
            None => v["zoom"].as_f64().map(|z| (output.clone(), z)).into_iter().collect(),
        };
        Some(Saved {
            output,
            waist: (v["waist"][0].as_f64()?, v["waist"][1].as_f64()?),
            attached: v["attached"].as_bool()?,
            // Only stances the model can rest in come back.
            stance: Stance::ALL
                .into_iter()
                .filter(|s| !matches!(s, Stance::Lifted | Stance::Walk(_)))
                .find(|s| format!("{s:?}") == stance)?,
            scale,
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
        let scale = HashMap::from([("DP-3".to_string(), 1.3), ("DP-1".to_string(), 1.6)]);
        let s = Saved { output: "DP-3".into(), waist: (2600.0, 0.0), attached: true, stance: Stance::Sit, scale };
        assert_eq!(Saved::parse(&s.to_json()), Some(s.clone()));
        let old = r#"{"output": "DP-3", "waist": [2600.0, 0.0], "attached": true, "stance": "Sit"}"#;
        assert_eq!(Saved::parse(old), Some(Saved { scale: HashMap::new(), ..s.clone() }));
        let one = old.replace("\"Sit\"", "\"Sit\", \"zoom\": 1.3");
        let scale = HashMap::from([("DP-3".to_string(), 1.3)]);
        assert_eq!(Saved::parse(&one), Some(Saved { scale, ..s.clone() }));
        // Clinging to a side edge is gone; files from before still name it.
        assert_eq!(Saved::parse(&s.to_json().replace("Sit", "Cling(Left)")), None);
        let walking = Saved { stance: Stance::Walk(Side::Left), ..s };
        assert_eq!(Saved::parse(&walking.to_json()), None);
        assert_eq!(Saved::parse("not json"), None);
    }
}
