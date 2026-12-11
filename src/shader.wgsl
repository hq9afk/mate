// Draws one rectangle given in normalized device coordinates.
struct Quad {
    // x0, y0, x1, y1 in NDC
    bounds: vec4<f32>,
    // premultiplied RGBA
    color: vec4<f32>,
}

@group(0) @binding(0) var<uniform> quad: Quad;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // Triangle strip corners: (0,0) (1,0) (0,1) (1,1)
    let x = select(quad.bounds.x, quad.bounds.z, (i & 1u) == 1u);
    let y = select(quad.bounds.y, quad.bounds.w, (i & 2u) == 2u);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return quad.color;
}
