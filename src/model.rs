use std::{collections::HashMap, path::Path};

use glam::{Mat4, Quat, Vec3};

#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    /// Indices into `Model::joints`.
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlphaMode {
    Opaque,
    Mask(f32),
    Blend,
}

#[derive(Debug, Clone)]
pub struct Material {
    pub color: [f32; 4],
    /// Index into `Model::images`.
    pub image: Option<usize>,
    pub alpha: AlphaMode,
}

/// Indices into its mesh's vertices, drawn with one material.
pub struct Primitive {
    pub indices: Vec<u32>,
    pub material: Material,
}

/// One vertex set, shared by its primitives.
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub primitives: Vec<Primitive>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringJoint {
    pub node: usize,
    pub stiffness: f32,
    pub drag: f32,
    pub radius: f32,
    /// Direction times power.
    pub gravity: Vec3,
}

/// Joints in order from the root; each joint's tail is the next joint, or a virtual tail for the last.
#[derive(Debug, Clone, PartialEq)]
pub struct SpringChain {
    pub joints: Vec<SpringJoint>,
}

/// RGBA8 pixels, sRGB-encoded.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: Option<usize>,
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

/// A joint of the global joint list: the node it follows and its inverse bind matrix.
#[derive(Debug, Clone, Copy)]
pub struct Joint {
    pub node: usize,
    pub inverse_bind: Mat4,
}

/// CPU-side model in the file's own space and bind pose.
pub struct Model {
    pub meshes: Vec<Mesh>,
    pub images: Vec<Image>,
    pub nodes: Vec<Node>,
    /// Every skin's joints concatenated; vertex joint indices point here.
    pub joints: Vec<Joint>,
    /// Humanoid bone name (`hips`, `leftUpperArm`, ...) to node index.
    pub humanoid: HashMap<String, usize>,
    /// Spring-bone chains (hair, skirt, accessories). A chain's root may hang from another chain's joint.
    pub springs: Vec<SpringChain>,
    /// VRM 0.x models face `-Z`; VRM 1.0 models face `+Z`.
    pub vrm0: bool,
}

impl Model {
    pub fn load(path: &Path) -> Result<Model, String> {
        let (doc, buffers, images) = gltf::import(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_gltf(doc, buffers, images)
    }

    fn from_gltf(doc: gltf::Document, buffers: Vec<gltf::buffer::Data>, images: Vec<gltf::image::Data>) -> Result<Model, String> {
        let vrm0 = doc.extension_value("VRM");
        let vrm1 = doc.extension_value("VRMC_vrm");
        if vrm0.is_none() && vrm1.is_none() {
            return Err("not a VRM file (no VRM or VRMC_vrm extension)".into());
        }
        let humanoid = humanoid(vrm0.or(vrm1).unwrap(), vrm0.is_some());
        if !humanoid.contains_key("hips") || !humanoid.contains_key("head") {
            return Err("VRM humanoid has no hips or head bone".into());
        }

        let mut nodes: Vec<Node> = doc
            .nodes()
            .map(|n| {
                let (t, r, s) = n.transform().decomposed();
                Node { parent: None, translation: t.into(), rotation: Quat::from_array(r), scale: s.into() }
            })
            .collect();
        for n in doc.nodes() {
            for c in n.children() {
                nodes[c.index()].parent = Some(n.index());
            }
        }
        let mut springs = match vrm0 {
            Some(v) => {
                let children: Vec<Vec<usize>> = doc.nodes().map(|n| n.children().map(|c| c.index()).collect()).collect();
                vrm0_springs(v, &children)
            }
            None => doc.extension_value("VRMC_springBone").map_or_else(Vec::new, vrm1_springs),
        };
        for c in &mut springs {
            c.joints.retain(|j| j.node < nodes.len());
        }
        springs.retain(|c| !c.joints.is_empty());

        let mut joints = Vec::new();
        let mut skin_start = Vec::new();
        for skin in doc.skins() {
            skin_start.push(joints.len());
            let reader = skin.reader(|b| Some(&buffers[b.index()]));
            let mut ibms = reader.read_inverse_bind_matrices().map(|m| m.map(|m| Mat4::from_cols_array_2d(&m)));
            for j in skin.joints() {
                let inverse_bind = ibms.as_mut().and_then(|i| i.next()).unwrap_or(Mat4::IDENTITY);
                joints.push(Joint { node: j.index(), inverse_bind });
            }
        }

        let mut meshes = Vec::new();
        for node in doc.nodes() {
            let Some(mesh) = node.mesh() else { continue };
            // A mesh without a skin follows its own node rigidly: give it a one-joint skin.
            let offset = match node.skin() {
                Some(s) => skin_start[s.index()],
                None => {
                    joints.push(Joint { node: node.index(), inverse_bind: Mat4::IDENTITY });
                    joints.len() - 1
                }
            };
            // A mesh's primitives usually share one vertex set; load each set once.
            let mut sets: Vec<(usize, Vec<gltf::Primitive>)> = Vec::new();
            for prim in mesh.primitives() {
                let key = prim.get(&gltf::Semantic::Positions).ok_or("primitive without positions")?.index();
                match sets.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, prims)) => prims.push(prim),
                    None => sets.push((key, vec![prim])),
                }
            }
            for (_, prims) in sets {
                meshes.push(load_mesh(&prims, &buffers, offset, node.skin().is_some())?);
            }
        }
        if meshes.is_empty() {
            return Err("model has no meshes".into());
        }
        if joints.len() > u16::MAX as usize {
            return Err(format!("{} joints, more than the 65535 supported", joints.len()));
        }

        let images = images.into_iter().map(to_rgba8).collect::<Result<_, _>>()?;
        // Materials point at textures; remap them to the image each texture samples.
        let texture_image: Vec<usize> = doc.textures().map(|t| t.source().index()).collect();
        for p in meshes.iter_mut().flat_map(|m| &mut m.primitives) {
            p.material.image = p.material.image.map(|t| texture_image[t]);
        }

        Ok(Model { meshes, images, nodes, joints, humanoid, springs, vrm0: vrm0.is_some() })
    }
}

fn arr(v: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    v.as_array().into_iter().flatten()
}

fn humanoid(vrm: &serde_json::Value, vrm0: bool) -> HashMap<String, usize> {
    let bones = &vrm["humanoid"]["humanBones"];
    if vrm0 {
        arr(bones).filter_map(|b| Some((b["bone"].as_str()?.to_string(), b["node"].as_u64()? as usize))).collect()
    } else {
        bones.as_object().into_iter().flatten().filter_map(|(name, b)| Some((name.clone(), b["node"].as_u64()? as usize))).collect()
    }
}

/// Chains of every descendant of each group's roots, one chain per path: a node's first child continues its
/// chain and each other child starts a new chain hanging from it.
fn vrm0_springs(vrm: &serde_json::Value, children: &[Vec<usize>]) -> Vec<SpringChain> {
    let mut chains = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for g in arr(&vrm["secondaryAnimation"]["boneGroups"]) {
        let f = |k: &str, default: f64| g[k].as_f64().unwrap_or(default) as f32;
        let d = &g["gravityDir"];
        let dir = Vec3::new(d["x"].as_f64().unwrap_or(0.0) as f32, d["y"].as_f64().unwrap_or(-1.0) as f32, d["z"].as_f64().unwrap_or(0.0) as f32);
        // ponytail: gravity direction taken as view space; the x and z signs may be off for sideways gravity.
        let joint = |node| SpringJoint {
            node,
            stiffness: f("stiffiness", 1.0),
            drag: f("dragForce", 0.4),
            radius: f("hitRadius", 0.02),
            gravity: dir * f("gravityPower", 0.0),
        };
        let mut starts: Vec<usize> = arr(&g["bones"]).filter_map(|n| Some(n.as_u64()? as usize)).filter(|&n| n < children.len()).collect();
        let mut i = 0;
        while i < starts.len() {
            let mut node = starts[i];
            i += 1;
            let mut joints = Vec::new();
            while seen.insert(node) {
                joints.push(joint(node));
                let Some((&first, rest)) = children[node].split_first() else { break };
                starts.extend(rest);
                node = first;
            }
            if !joints.is_empty() {
                chains.push(SpringChain { joints });
            }
        }
    }
    chains
}

// ponytail: a VRM 1.0 spring's last joint is only a tail there; here it is simulated too, with a virtual tail.
fn vrm1_springs(spring: &serde_json::Value) -> Vec<SpringChain> {
    arr(&spring["springs"])
        .map(|s| SpringChain {
            joints: arr(&s["joints"])
                .filter_map(|j| {
                    let f = |k: &str, default: f64| j[k].as_f64().unwrap_or(default) as f32;
                    let d: Vec<f32> = arr(&j["gravityDir"]).filter_map(|v| v.as_f64()).map(|v| v as f32).collect();
                    let dir = if d.len() == 3 { Vec3::from_slice(&d) } else { Vec3::NEG_Y };
                    Some(SpringJoint {
                        node: j["node"].as_u64()? as usize,
                        stiffness: f("stiffness", 1.0),
                        drag: f("dragForce", 0.5),
                        radius: f("hitRadius", 0.0),
                        gravity: dir * f("gravityPower", 0.0),
                    })
                })
                .collect(),
        })
        .filter(|c| !c.joints.is_empty())
        .collect()
}

/// One vertex set and the primitives drawn from it, read from the first primitive's accessors.
fn load_mesh(prims: &[gltf::Primitive], buffers: &[gltf::buffer::Data], joint_offset: usize, skinned: bool) -> Result<Mesh, String> {
    let reader = prims[0].reader(|b| Some(&buffers[b.index()]));
    let positions: Vec<[f32; 3]> = reader.read_positions().ok_or("primitive without positions")?.collect();
    let uvs: Vec<[f32; 2]> = reader.read_tex_coords(0).map(|t| t.into_f32().collect()).unwrap_or_default();
    let (joints, weights): (Vec<[u16; 4]>, Vec<[f32; 4]>) = match (skinned, reader.read_joints(0), reader.read_weights(0)) {
        (true, Some(j), Some(w)) => (j.into_u16().collect(), w.into_f32().collect()),
        _ => (vec![[0; 4]; positions.len()], vec![[1.0, 0.0, 0.0, 0.0]; positions.len()]),
    };
    let vertices = positions
        .iter()
        .enumerate()
        .map(|(i, &position)| Vertex {
            position,
            uv: uvs.get(i).copied().unwrap_or([0.0, 0.0]),
            joints: joints[i].map(|j| j + joint_offset as u16),
            weights: weights[i],
        })
        .collect::<Vec<_>>();
    let primitives = prims
        .iter()
        .map(|prim| {
            let indices = match prim.reader(|b| Some(&buffers[b.index()])).read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..vertices.len() as u32).collect(),
            };
            Primitive { indices, material: material(prim) }
        })
        .collect();
    Ok(Mesh { vertices, primitives })
}

fn material(prim: &gltf::Primitive) -> Material {
    let mat = prim.material();
    let pbr = mat.pbr_metallic_roughness();
    let alpha = match mat.alpha_mode() {
        gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
        gltf::material::AlphaMode::Mask => AlphaMode::Mask(mat.alpha_cutoff().unwrap_or(0.5)),
        gltf::material::AlphaMode::Blend => AlphaMode::Blend,
    };
    Material { color: pbr.base_color_factor(), image: pbr.base_color_texture().map(|t| t.texture().index()), alpha }
}

fn to_rgba8(img: gltf::image::Data) -> Result<Image, String> {
    use gltf::image::Format;
    let pixels = match img.format {
        Format::R8G8B8A8 => img.pixels,
        Format::R8G8B8 => img.pixels.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        Format::R8G8 => img.pixels.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        Format::R8 => img.pixels.iter().flat_map(|&c| [c, c, c, 255]).collect(),
        other => return Err(format!("unsupported texture format {other:?}")),
    };
    Ok(Image { width: img.width, height: img.height, pixels })
}

#[cfg(test)]
pub fn keqing() -> Model {
    Model::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/keqing.vrm")).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_keqing() {
        let m = keqing();
        let prims = || m.meshes.iter().flat_map(|x| &x.primitives);
        assert_eq!(prims().count(), 20);
        assert_eq!(m.images.len(), 5);
        assert_eq!(prims().filter(|p| matches!(p.material.alpha, AlphaMode::Mask(_))).count(), 1);
        assert!(m.images.iter().all(|i| i.pixels.len() == (i.width * i.height * 4) as usize));
        assert!(m.vrm0);
        assert_eq!(m.humanoid.len(), 54);
        assert_eq!(m.humanoid["leftEye"], 22);
        assert_eq!(m.joints.len(), 279 + 276 * 3);
        let max = m.meshes.iter().flat_map(|x| &x.vertices).flat_map(|v| v.joints).max().unwrap();
        assert!((max as usize) < m.joints.len());
        for x in &m.meshes {
            assert!(x.primitives.iter().flat_map(|p| &p.indices).all(|&i| (i as usize) < x.vertices.len()));
        }
    }

    #[test]
    fn keqing_meshes_springs() {
        let m = keqing();
        assert_eq!(m.meshes.len(), 4);
        assert_eq!(m.meshes.iter().map(|x| x.vertices.len()).sum::<usize>(), 17_098);
        assert_eq!(m.springs.len(), 22);
        assert_eq!(m.springs.iter().map(|c| c.joints.len()).sum::<usize>(), 94);
        let j = m.springs[0].joints[0];
        assert_eq!((j.stiffness, j.drag, j.radius, j.gravity), (1.0, 0.4, 0.02, Vec3::ZERO));
    }

    #[test]
    fn parses_vrm1_springs() {
        let spring: serde_json::Value = serde_json::from_str(
            r#"{"springs": [{"joints": [
                {"node": 4, "stiffness": 2.0, "dragForce": 0.3, "hitRadius": 0.01, "gravityPower": 0.5, "gravityDir": [0, -1, 0]},
                {"node": 6}
            ]}, {"joints": []}]}"#,
        )
        .unwrap();
        let s = vrm1_springs(&spring);
        assert_eq!(s.len(), 1);
        assert_eq!(
            s[0].joints[0],
            SpringJoint { node: 4, stiffness: 2.0, drag: 0.3, radius: 0.01, gravity: Vec3::new(0.0, -0.5, 0.0) }
        );
        assert_eq!((s[0].joints[1].node, s[0].joints[1].stiffness, s[0].joints[1].drag), (6, 1.0, 0.5));
    }

    #[test]
    fn rejects_plain_gltf() {
        let (doc, buffers, images) = gltf::import_slice(br#"{"asset":{"version":"2.0"}}"#).unwrap();
        let Err(e) = Model::from_gltf(doc, buffers, images) else { panic!("plain glTF accepted as VRM") };
        assert!(e.contains("not a VRM"), "{e}");
    }
}
