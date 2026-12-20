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
        Some(Saved {
            output: v["output"].as_str()?.into(),
            waist: (v["waist"][0].as_f64()?, v["waist"][1].as_f64()?),
            attached: v["attached"].as_bool()?,
            // Only stances the model can rest in come back.
            stance: Stance::ALL
                .into_iter()
                .filter(|s| !matches!(s, Stance::Lifted | Stance::Walk(_)))
                .find(|s| format!("{s:?}") == stance)?,
            scale: scale_in(&v),
        })
    }

    pub fn load() -> Option<Saved> {
        Saved::parse(&std::fs::read_to_string(state_path("state.json")).ok()?)
    }

    pub fn store(&self) {
        if let Err(e) = write(&self.to_json()) {
            log::warn!("cannot save state.json: {e}");
        }
    }
}

/// The scale per output in `v`.
fn scale_in(v: &Value) -> HashMap<String, f64> {
    match v["scale"].as_object() {
        Some(m) => m.iter().filter_map(|(k, z)| Some((k.clone(), z.as_f64()?))).collect(),
        // Files from before scale per output: one zoom, for the saved output
        None => v["output"].as_str().zip(v["zoom"].as_f64()).map(|(o, z)| (o.to_string(), z)).into_iter().collect(),
    }
}

fn read() -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(state_path("state.json")).ok()?).ok()
}

/// Writes through a temporary file, so a kill mid-write leaves the last state whole.
fn write(text: &str) -> std::io::Result<()> {
    let path = state_path("state.json");
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path))
}

/// The scale per output, also from a file `mate scale` wrote before the model had a position.
pub fn load_scale() -> HashMap<String, f64> {
    read().map_or_default(|v| scale_in(&v))
}

/// Sets `output`'s scale in `state.json`, keeping the rest; for `mate scale`, also with no mate running.
pub fn store_scale(output: &str, value: f64) -> std::io::Result<()> {
    let mut v = read().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let mut scale = scale_in(&v);
    scale.insert(output.into(), value);
    v["scale"] = json!(scale);
    write(&format!("{v:#}\n"))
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
        assert_eq!(Saved::parse(&one), Some(Saved { scale: scale.clone(), ..s.clone() }));
        // `mate scale` before any position: no `Saved`, but the scale is kept.
        let bare = r#"{"scale": {"DP-3": 1.3}}"#;
        assert_eq!(Saved::parse(bare), None);
        assert_eq!(scale_in(&serde_json::from_str(bare).unwrap()), scale);
        // Clinging to a side edge is gone; files from before still name it.
        assert_eq!(Saved::parse(&s.to_json().replace("Sit", "Cling(Left)")), None);
        let walking = Saved { stance: Stance::Walk(Side::Left), ..s };
        assert_eq!(Saved::parse(&walking.to_json()), None);
        assert_eq!(Saved::parse("not json"), None);
    }
}
