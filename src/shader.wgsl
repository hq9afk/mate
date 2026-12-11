// Unlit glTF base colour: the KHR_materials_unlit fallback VRM exporters write for MToon.

@group(0) @binding(0) var<uniform> view_proj: mat4x4<f32>;
// `world × inverse bind` for every joint, in view space.
@group(0) @binding(1) var<storage, read> joints: array<mat4x4<f32>>;

struct Material {
    color: vec4<f32>,
    // 0 opaque, 1 mask, 2 blend
    mode: u32,
    cutoff: f32,
}

@group(1) @binding(0) var<uniform> material: Material;
@group(1) @binding(1) var base_tex: texture_2d<f32>;
@group(1) @binding(2) var base_sampler: sampler;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) joint: vec4<u32>,
    @location(3) weight: vec4<f32>,
) -> VertexOut {
    let skin = joints[joint.x] * weight.x + joints[joint.y] * weight.y + joints[joint.z] * weight.z + joints[joint.w] * weight.w;
    var out: VertexOut;
    out.clip = view_proj * skin * vec4<f32>(position, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let c = textureSample(base_tex, base_sampler, in.uv) * material.color;
    if material.mode == 1u && c.a < material.cutoff {
        discard;
    }
    if material.mode == 2u {
        return vec4<f32>(c.rgb * c.a, c.a);
    }
    return vec4<f32>(c.rgb, 1.0);
}
