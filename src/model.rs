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

pub struct Primitive {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: Material,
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
    pub primitives: Vec<Primitive>,
    pub images: Vec<Image>,
    pub nodes: Vec<Node>,
    /// Every skin's joints concatenated; vertex joint indices point here.
    pub joints: Vec<Joint>,
    /// Humanoid bone name (`hips`, `leftUpperArm`, ...) to node index.
    pub humanoid: HashMap<String, usize>,
    /// First node of every spring-bone chain (hair, skirt, accessories).
    pub spring_roots: Vec<usize>,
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
        let (humanoid, spring_roots) = match vrm0 {
            Some(v) => vrm0_bones(v),
            None => vrm1_bones(vrm1.unwrap(), doc.extension_value("VRMC_springBone")),
        };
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

        let mut primitives = Vec::new();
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
            for prim in mesh.primitives() {
                primitives.push(load_primitive(&prim, &buffers, offset, node.skin().is_some())?);
            }
        }
        if primitives.is_empty() {
            return Err("model has no meshes".into());
        }
        if joints.len() > u16::MAX as usize {
            return Err(format!("{} joints, more than the 65535 supported", joints.len()));
        }

        let images = images.into_iter().map(to_rgba8).collect::<Result<_, _>>()?;
        // Materials point at textures; remap them to the image each texture samples.
        let texture_image: Vec<usize> = doc.textures().map(|t| t.source().index()).collect();
        for p in &mut primitives {
            p.material.image = p.material.image.map(|t| texture_image[t]);
        }

        Ok(Model { primitives, images, nodes, joints, humanoid, spring_roots, vrm0: vrm0.is_some() })
    }
}

type Bones = (HashMap<String, usize>, Vec<usize>);

fn vrm0_bones(vrm: &serde_json::Value) -> Bones {
    let humanoid = vrm["humanoid"]["humanBones"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| Some((b["bone"].as_str()?.to_string(), b["node"].as_u64()? as usize)))
        .collect();
    let springs = vrm["secondaryAnimation"]["boneGroups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["bones"].as_array().into_iter().flatten())
        .filter_map(|n| Some(n.as_u64()? as usize))
        .collect();
    (humanoid, springs)
}

fn vrm1_bones(vrm: &serde_json::Value, spring: Option<&serde_json::Value>) -> Bones {
    let humanoid = vrm["humanoid"]["humanBones"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, b)| Some((name.clone(), b["node"].as_u64()? as usize)))
        .collect();
    let springs = spring
        .and_then(|s| s["springs"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| Some(s["joints"][0]["node"].as_u64()? as usize))
        .collect();
    (humanoid, springs)
}

fn load_primitive(prim: &gltf::Primitive, buffers: &[gltf::buffer::Data], joint_offset: usize, skinned: bool) -> Result<Primitive, String> {
    let reader = prim.reader(|b| Some(&buffers[b.index()]));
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
    let indices = match reader.read_indices() {
        Some(i) => i.into_u32().collect(),
        None => (0..vertices.len() as u32).collect(),
    };

    let mat = prim.material();
    let pbr = mat.pbr_metallic_roughness();
    let alpha = match mat.alpha_mode() {
        gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
        gltf::material::AlphaMode::Mask => AlphaMode::Mask(mat.alpha_cutoff().unwrap_or(0.5)),
        gltf::material::AlphaMode::Blend => AlphaMode::Blend,
    };
    let material = Material {
        color: pbr.base_color_factor(),
        image: pbr.base_color_texture().map(|t| t.texture().index()),
        alpha,
    };
    Ok(Primitive { vertices, indices, material })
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
        assert_eq!(m.primitives.len(), 20);
        assert_eq!(m.images.len(), 5);
        let masks = m.primitives.iter().filter(|p| matches!(p.material.alpha, AlphaMode::Mask(_))).count();
        assert_eq!(masks, 1);
        assert!(m.images.iter().all(|i| i.pixels.len() == (i.width * i.height * 4) as usize));
        assert!(m.vrm0);
        assert_eq!(m.humanoid.len(), 54);
        assert_eq!(m.humanoid["leftEye"], 22);
        assert_eq!(m.spring_roots.len(), 12 + 8 + 2);
        assert_eq!(m.joints.len(), 279 + 276 * 3);
        let max = m.primitives.iter().flat_map(|p| &p.vertices).flat_map(|v| v.joints).max().unwrap();
        assert!((max as usize) < m.joints.len());
    }

    #[test]
    fn rejects_plain_gltf() {
        let (doc, buffers, images) = gltf::import_slice(br#"{"asset":{"version":"2.0"}}"#).unwrap();
        let Err(e) = Model::from_gltf(doc, buffers, images) else { panic!("plain glTF accepted as VRM") };
        assert!(e.contains("not a VRM"), "{e}");
    }
}
