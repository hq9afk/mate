use std::path::Path;

use glam::{Mat4, Vec3};

#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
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

/// CPU-side model in its bind pose, turned to face `+Z` (towards the camera).
pub struct Model {
    pub primitives: Vec<Primitive>,
    pub images: Vec<Image>,
    pub min: Vec3,
    pub max: Vec3,
}

impl Model {
    pub fn load(path: &Path) -> Result<Model, String> {
        let (doc, buffers, images) = gltf::import(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_gltf(doc, buffers, images)
    }

    fn from_gltf(doc: gltf::Document, buffers: Vec<gltf::buffer::Data>, images: Vec<gltf::image::Data>) -> Result<Model, String> {
        let used: Vec<&str> = doc.extensions_used().collect();
        let vrm0 = used.contains(&"VRM");
        if !vrm0 && !used.contains(&"VRMC_vrm") {
            return Err("not a VRM file (no VRM or VRMC_vrm extension)".into());
        }
        // VRM 0.x faces -Z, VRM 1.0 faces +Z.
        let facing = if vrm0 { Mat4::from_rotation_y(std::f32::consts::PI) } else { Mat4::IDENTITY };

        let scene = doc.default_scene().or_else(|| doc.scenes().next()).ok_or("file has no scene")?;
        let mut primitives = Vec::new();
        let mut stack: Vec<(gltf::Node, Mat4)> = scene.nodes().map(|n| (n, facing)).collect();
        while let Some((node, parent)) = stack.pop() {
            let world = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
            stack.extend(node.children().map(|c| (c, world)));
            let Some(mesh) = node.mesh() else { continue };
            // The glTF spec ignores a skinned mesh's node transform; its vertices are already in model space.
            let transform = if node.skin().is_some() { facing } else { world };
            for prim in mesh.primitives() {
                primitives.push(load_primitive(&prim, &buffers, transform)?);
            }
        }
        if primitives.is_empty() {
            return Err("model has no meshes".into());
        }

        let (mut min, mut max) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for v in primitives.iter().flat_map(|p| &p.vertices) {
            min = min.min(v.position.into());
            max = max.max(v.position.into());
        }

        let images = images.into_iter().map(to_rgba8).collect::<Result<_, _>>()?;
        // Materials point at textures; remap them to the image each texture samples.
        let texture_image: Vec<usize> = doc.textures().map(|t| t.source().index()).collect();
        for p in &mut primitives {
            p.material.image = p.material.image.map(|t| texture_image[t]);
        }

        Ok(Model { primitives, images, min, max })
    }

    /// Every vertex as `(x, y)` in `0..1` of the front view, with `y` growing downwards like screen space.
    pub fn front_points(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        let size = self.max - self.min;
        self.primitives.iter().flat_map(|p| &p.vertices).map(move |v| {
            let x = (v.position[0] - self.min.x) / size.x;
            let y = (self.max.y - v.position[1]) / size.y;
            (x as f64, y as f64)
        })
    }
}

fn load_primitive(prim: &gltf::Primitive, buffers: &[gltf::buffer::Data], transform: Mat4) -> Result<Primitive, String> {
    let reader = prim.reader(|b| Some(&buffers[b.index()]));
    let positions = reader.read_positions().ok_or("primitive without positions")?;
    let uvs: Vec<[f32; 2]> = reader.read_tex_coords(0).map(|t| t.into_f32().collect()).unwrap_or_default();
    let vertices: Vec<Vertex> = positions
        .enumerate()
        .map(|(i, p)| Vertex {
            position: transform.transform_point3(p.into()).into(),
            uv: uvs.get(i).copied().unwrap_or([0.0, 0.0]),
        })
        .collect();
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
mod tests {
    use super::*;

    #[test]
    fn loads_keqing() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("asset/keqing.vrm");
        let m = Model::load(&path).unwrap();
        assert_eq!(m.primitives.len(), 20);
        assert_eq!(m.images.len(), 5);
        let masks = m.primitives.iter().filter(|p| matches!(p.material.alpha, AlphaMode::Mask(_))).count();
        assert_eq!(masks, 1);
        assert!((m.max.y - m.min.y - 1.613).abs() < 0.01, "height {}", m.max.y - m.min.y);
        // Turned to face +Z: the front of the body (the old -Z side, 0.248 deep) is now the far +Z side.
        assert!((m.max.z - 0.248).abs() < 0.01, "max z {}", m.max.z);
        assert!(m.images.iter().all(|i| i.pixels.len() == (i.width * i.height * 4) as usize));
    }

    #[test]
    fn rejects_plain_gltf() {
        let (doc, buffers, images) = gltf::import_slice(br#"{"asset":{"version":"2.0"}}"#).unwrap();
        let Err(e) = Model::from_gltf(doc, buffers, images) else { panic!("plain glTF accepted as VRM") };
        assert!(e.contains("not a VRM"), "{e}");
    }
}
