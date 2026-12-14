//! Mate Engine's clips, baked onto the model's rig by `tools/bake_clips`: the stand, idle actions, the dragging loop,
//! the sit.

use std::path::Path;

use glam::{Affine3A, Mat3, Quat, Vec3};
use serde_json::Value;

use crate::avatar::skeleton::{Pose, Skeleton, World};

const DRAGGING: &str = "DRAGGING"; // drag loop
const SIT: &str = "SIT"; // sit clip
const STAND: &str = "IDLE_01"; // ME's `PET_IDLE`; its first frame is the standing pose
const FIT: f32 = 0.25; // max T-pose mismatch, in body sizes

pub struct Clip {
    pub name: String,
    fps: f32,
    pub length: f32,
    nodes: Vec<usize>,     // per baked bone
    turns: Vec<Vec<Quat>>, // per frame, bone; view space
    hips: Vec<Vec3>,       // per frame, from rest
    lows: Vec<f32>,        // per frame, contact height
}

/// A signed axis permutation from Unity's space to view space.
#[derive(Debug, Clone, Copy)]
struct Axes {
    m: Mat3,
    det: f32,
}

impl Axes {
    fn vector(&self, v: Vec3) -> Vec3 {
        self.m * v
    }

    /// The same turn seen in view space: under a reflection the rotation axis, a pseudovector, flips.
    fn turn(&self, q: Quat) -> Quat {
        let v = self.m * Vec3::new(q.x, q.y, q.z) * self.det;
        Quat::from_xyzw(v.x, v.y, v.z, q.w).normalize()
    }
}

/// The signed axis permutation and offset that best map `unity` onto `ours`, and the largest distance left.
fn fit_axes(unity: &[Vec3], ours: &[Vec3]) -> (Axes, f32) {
    let perms = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let mut best = (Axes { m: Mat3::IDENTITY, det: 1.0 }, f32::MAX);
    for p in perms {
        for signs in 0..8 {
            let sign = |k: usize| if signs >> k & 1 == 1 { -1.0 } else { 1.0 };
            let rows: [Vec3; 3] = std::array::from_fn(|k| Vec3::AXES[p[k]] * sign(k)); // signed Unity axes
            let m = Mat3::from_cols(rows[0], rows[1], rows[2]).transpose();
            let offset = ours.iter().zip(unity).map(|(o, u)| *o - m * *u).sum::<Vec3>() / ours.len().max(1) as f32;
            let err = ours.iter().zip(unity).map(|(o, u)| (m * *u + offset).distance(*o)).fold(0.0, f32::max);
            if err < best.1 {
                best = (Axes { m, det: m.determinant() }, err);
            }
        }
    }
    best
}

/// `pts` centred on their mean and divided by their RMS distance from it, and that distance: the body's size.
fn normalised(pts: &[Vec3]) -> (Vec<Vec3>, f32) {
    let mean = pts.iter().sum::<Vec3>() / pts.len().max(1) as f32;
    let size = (pts.iter().map(|p| p.distance_squared(mean)).sum::<f32>() / pts.len().max(1) as f32).sqrt();
    (pts.iter().map(|p| (*p - mean) / size).collect(), size)
}

fn floats(v: &Value) -> Result<Vec<f32>, String> {
    v.as_array()
        .ok_or("expected an array")?
        .iter()
        .map(|x| x.as_f64().map(|f| f as f32).ok_or("expected a number".into()))
        .collect()
}

fn vec3(v: &Value) -> Result<Vec3, String> {
    let f = floats(v)?;
    (f.len() == 3).then(|| Vec3::new(f[0], f[1], f[2])).ok_or("expected 3 numbers".into())
}

fn quat(v: &Value) -> Result<Quat, String> {
    let f = floats(v)?;
    (f.len() == 4).then(|| Quat::from_xyzw(f[0], f[1], f[2], f[3])).ok_or("expected 4 numbers".into())
}

fn list<T>(v: &Value, each: impl Fn(&Value) -> Result<T, String>) -> Result<Vec<T>, String> {
    v.as_array().ok_or("expected an array")?.iter().map(each).collect()
}

impl Clip {
    /**
    Loads a baked clip for `sk`, any humanoid rig: turns are relative to each bone's T-pose, so only the axis
    mapping and the body's size need fitting.
    */
    pub fn load(path: &Path, sk: &Skeleton) -> Result<Clip, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let json: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let field = |k: &str| json.get(k).ok_or(format!("no `{k}`"));
        let bones: Vec<String> =
            list(field("bones")?, |b| b.as_str().map(String::from).ok_or("expected a name".into()))?;
        // `HumanBodyBones` names are VRM's humanoid names with a capital.
        let nodes: Vec<Option<usize>> = bones
            .iter()
            .map(|b| {
                let mut c = b.chars();
                let name: String = c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default();
                sk.bone(&name)
            })
            .collect();
        let tpose = list(field("tpose_positions")?, vec3)?;
        let rest = Pose::default();
        let (unity, ours): (Vec<Vec3>, Vec<Vec3>) =
            nodes.iter().zip(&tpose).filter_map(|(n, &u)| n.map(|n| (u, sk.position(&rest, n)))).unzip();
        if unity.len() < 3 {
            return Err("the model has too few humanoid bones".into());
        }
        // Fitted at one size, so other proportions only cost a small mismatch.
        let ((unity, unity_size), (ours, our_size)) = (normalised(&unity), normalised(&ours));
        let (axes, err) = fit_axes(&unity, &ours);
        if err > FIT {
            return Err(format!("its T-pose is {err:.2} body sizes off the model's: not a T-pose?"));
        }
        let scale = our_size / unity_size;
        let keep: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].is_some()).collect();
        let turns = list(field("rotations")?, |frame| {
            let qs = list(frame, quat)?;
            Ok(keep.iter().map(|&i| axes.turn(qs[i])).collect())
        })?;
        let hips: Vec<Vec3> = list(field("hips")?, vec3)?.into_iter().map(|h| axes.vector(h) * scale).collect();
        if turns.is_empty() || turns.len() != hips.len() {
            return Err("frame counts don't match".into());
        }
        Ok(Clip {
            name: field("name")?.as_str().unwrap_or_default().into(),
            fps: field("fps")?.as_f64().ok_or("bad `fps`")? as f32,
            length: field("length")?.as_f64().ok_or("bad `length`")? as f32,
            nodes: keep.iter().map(|&i| nodes[i].unwrap()).collect(),
            turns,
            hips,
            lows: Vec::new(),
        })
    }

    pub fn frames(&self) -> usize {
        self.turns.len()
    }

    /// The two frames around `t` seconds, looping, and how far between them.
    fn at(&self, t: f32) -> (usize, usize, f32) {
        let n = self.frames();
        let f = (t * self.fps).rem_euclid(n as f32);
        let a = (f as usize).min(n - 1);
        (a, (a + 1) % n, f - a as f32)
    }

    /// The model's pose `t` seconds in, looping.
    pub fn sample(&self, t: f32) -> Pose {
        let (a, b, k) = self.at(t);
        let mut p = Pose::default();
        for (i, &n) in self.nodes.iter().enumerate() {
            p.rotate(n, self.turns[a][i].slerp(self.turns[b][i], k));
        }
        p.root = Affine3A::from_translation(self.hips[a].lerp(self.hips[b], k));
        p
    }

    /// The height of what meets the edge `t` seconds in, once `measure` has run.
    pub fn low(&self, t: f32) -> f32 {
        let (a, b, k) = self.at(t);
        self.lows[a] + (self.lows[b] - self.lows[a]) * k
    }

    /// Per frame, the lowest of `bones` less `drop`, how far the lowest of them sits above what meets the edge.
    fn measure(&mut self, sk: &Skeleton, bones: &[usize], drop: f32) {
        self.lows =
            (0..self.frames()).map(|f| lowest(&sk.world(&self.sample(f as f32 / self.fps)), bones) - drop).collect();
    }
}

fn lowest(world: &World, bones: &[usize]) -> f32 {
    bones.iter().map(|&n| world.position(n).y).fold(f32::MAX, f32::min)
}

/// Every baked clip the model has.
pub struct Clips {
    pub stand: Option<Clip>,
    pub dragging: Option<Clip>,
    pub idles: Vec<Clip>,
    pub sit: Option<Clip>,
}

impl Clips {
    pub fn none() -> Clips {
        Clips { stand: None, dragging: None, idles: Vec::new(), sit: None }
    }

    /// Loads every `*.json` in `dir`, skipping, with a warning, any that doesn't load.
    pub fn load(dir: &Path, sk: &Skeleton) -> Clips {
        let mut clips = Clips::none();
        let Ok(entries) = std::fs::read_dir(dir) else {
            log::warn!("no clips in {}: no idle actions, and a still pose while dragged", dir.display());
            return clips;
        };
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension() == Some("json".as_ref()))
            .collect();
        paths.sort();
        for path in paths {
            match Clip::load(&path, sk) {
                Ok(c) if c.name == DRAGGING => clips.dragging = Some(c),
                Ok(c) if c.name == STAND => clips.stand = Some(c),
                Ok(c) if c.name == SIT => clips.sit = Some(c),
                Ok(c) => clips.idles.push(c),
                Err(e) => log::warn!("skipping {}: {e}", path.display()),
            }
        }
        clips
    }

    /// Measures the soles of every clip but the sit against `base`, the standing pose, whose soles are at `soles`.
    pub fn measure_soles(&mut self, sk: &Skeleton, base: &Pose, soles: f32) {
        let feet: Vec<usize> =
            ["leftFoot", "rightFoot", "leftToes", "rightToes"].iter().filter_map(|n| sk.bone(n)).collect();
        let drop = lowest(&sk.world(base), &feet) - soles;
        for c in self.idles.iter_mut().chain(&mut self.dragging) {
            c.measure(sk, &feet, drop);
        }
    }

    /// Measures the sit's seat from its pelvis, against `seat`, the seat's height in a pose, taken at its start.
    pub fn measure_seat(&mut self, sk: &Skeleton, seat: impl Fn(&Pose) -> f32) {
        let pelvis: Vec<usize> = ["hips", "leftUpperLeg", "rightUpperLeg"].iter().filter_map(|n| sk.bone(n)).collect();
        if let Some(c) = &mut self.sit {
            let start = c.sample(0.0);
            let drop = lowest(&sk.world(&start), &pelvis) - seat(&start);
            c.measure(sk, &pelvis, drop);
        }
    }
}

#[cfg(test)]
pub fn baked(sk: &Skeleton) -> Clips {
    Clips::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/clips"), sk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::model::keqing;

    #[test]
    fn axes_fit_signed_permutations() {
        let pts = [Vec3::new(1.0, 2.0, 3.0), Vec3::new(-0.5, 0.25, 4.0), Vec3::new(2.0, -1.0, 0.5)];
        let m = Mat3::from_cols(Vec3::NEG_X, Vec3::Z, Vec3::Y);
        let mapped: Vec<Vec3> = pts.iter().map(|&p| m * p + Vec3::splat(0.1)).collect();
        let (axes, err) = fit_axes(&pts, &mapped);
        assert!(err < 1e-6 && axes.m.abs_diff_eq(m, 1e-6), "{axes:?} {err}");
        /*
        A turn about Unity's X seen through the mapping is the same turn about view-space -X (a reflection keeps
        the angle, flips the handedness).
        */
        let q = Quat::from_rotation_x(0.3);
        let r = axes.turn(q);
        let v = Vec3::new(0.2, 0.5, -0.7);
        assert!((Mat3::from_quat(r) * (m * v)).abs_diff_eq(m * (Mat3::from_quat(q) * v), 1e-5));
    }

    #[test]
    fn baked_clips_load_and_loop() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let clips = baked(&sk);
        assert_eq!(clips.idles.len(), 18, "{:?}", clips.idles.iter().map(|c| &c.name).collect::<Vec<_>>());
        assert_eq!(clips.sit.as_ref().map(|c| c.name.as_str()), Some("SIT"));
        let drag = clips.dragging.as_ref().expect("the dragging clip");
        assert_eq!(drag.nodes.len(), 54);
        // The stand keeps both feet down.
        let w = sk.world(&clips.stand.as_ref().expect("the stand clip").sample(0.0));
        let (l, r) = (w.position(sk.bone("leftFoot").unwrap()).y, w.position(sk.bone("rightFoot").unwrap()).y);
        assert!((l - r).abs() < 0.02, "feet at {l} and {r}");
        // Sampling wraps around: the end of the loop is its start.
        let (a, b) =
            (sk.joint_matrices(&drag.sample(0.0)), sk.joint_matrices(&drag.sample(drag.frames() as f32 / drag.fps)));
        assert!(a.iter().zip(&b).all(|(x, y)| x.abs_diff_eq(*y, 1e-5)));
    }

    /**
    Draws clip poses from the front and the right side as PGM images into `$MATE_DUMP`, to look at by eye:
    `MATE_DUMP=dir cargo test --release dump_poses -- --ignored`.
    */
    #[test]
    #[ignore]
    fn dump_poses() {
        let dir = std::path::PathBuf::from(std::env::var("MATE_DUMP").expect("MATE_DUMP"));
        let m = keqing();
        let sk = Skeleton::new(&m);
        let clips = baked(&sk);
        let base = crate::motion::animation::base_pose(&sk);
        let mut poses = vec![("procedural".to_string(), base)];
        let stand = clips.stand.as_ref().unwrap();
        poses.extend([0.0, 0.25, 0.5, 0.75].map(|k| (format!("stand_{k}"), stand.sample(stand.length * k))));
        let drag = clips.dragging.as_ref().unwrap();
        poses.extend([0.0, 3.0, 6.0].map(|t| (format!("drag_{t}"), drag.sample(t))));
        for c in &clips.idles {
            poses.push((c.name.clone(), c.sample(c.length / 2.0)));
        }
        const S: usize = 200;
        for (name, pose) in poses {
            let mut img = vec![255u8; S * 2 * S];
            for v in crate::avatar::skeleton::skin_vertices(&m, &sk.joint_matrices(&pose), None) {
                // 2 m tall views, 0.5 m below the soles: front (x, y) on the left, side (z, y) on the right.
                let py = ((1.8 - v.y) / 2.0 * S as f32) as usize;
                for (col, h) in [(0, v.x), (S, -v.z)] {
                    let px = ((h + 1.0) / 2.0 * S as f32) as usize;
                    if px < S && py < S {
                        img[py * 2 * S + col + px] = 0;
                    }
                }
            }
            let mut out = format!("P5 {} {} 255\n", 2 * S, S).into_bytes();
            out.extend(img);
            std::fs::write(dir.join(format!("{name}.pgm")), out).unwrap();
        }
    }

    #[test]
    fn dragging_hangs_limbs() {
        let m = keqing();
        let sk = Skeleton::new(&m);
        let drag = baked(&sk).dragging.unwrap();
        let w = sk.world(&drag.sample(1.0));
        let at = |n: &str| w.position(sk.bone(n).unwrap());
        for s in ["left", "right"] {
            let (upper, lower, hand) =
                (at(&format!("{s}UpperArm")), at(&format!("{s}LowerArm")), at(&format!("{s}Hand")));
            let elbow = (lower - upper).angle_between(hand - lower).to_degrees();
            assert!(elbow < 25.0, "{s} elbow bent {elbow}°");
            let (knee, foot, toes) = (at(&format!("{s}LowerLeg")), at(&format!("{s}Foot")), at(&format!("{s}Toes")));
            assert!(foot.y < knee.y - 0.2 && toes.y < foot.y, "{s} knee {knee} foot {foot} toes {toes}");
        }
        // Held tilted forward and sideways, but still head up.
        assert!(at("head").y > at("hips").y + 0.2, "head {} hips {}", at("head"), at("hips"));
    }
}
