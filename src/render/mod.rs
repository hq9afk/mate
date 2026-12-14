use std::ptr::NonNull;

use glam::{Mat4, Vec3};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use wgpu::util::DeviceExt;

use crate::{
    avatar::expression::MAX_ACTIVE,
    avatar::model::{AlphaMode, Image, Model},
    shell::settings::Settings,
};

pub const SAMPLES: u32 = 4; // MSAA; every GPU supports 1 and 4
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const VERTEX_STRIDE: u64 = 12 + 8 + 8 + 16; // `position`, `uv`, `joints`, `weights`
const MORPH_UNIFORM: usize = 16 + 8 * MAX_ACTIVE; // count, active, pad, indices, weights

struct GpuMesh {
    vertices: wgpu::Buffer,
    vertex_count: u32,
    morphs: Option<wgpu::Buffer>, // `None` without targets
    morph_bind_group: wgpu::BindGroup,
}

struct GpuPrimitive {
    mesh: usize, // into `Renderer::meshes`
    indices: wgpu::Buffer,
    index_count: u32,
    bind_group: wgpu::BindGroup,
    blend: bool,
}

/**
Raw Wayland pointers for a surface to draw on.

# Safety
Both must be live `wl_display` / `wl_surface` pointers that outlive the `Target` made from them.
*/
#[derive(Clone, Copy)]
pub struct WaylandHandles {
    pub display: NonNull<std::ffi::c_void>,
    pub surface: NonNull<std::ffi::c_void>,
}

/// One Wayland surface's swapchain and attachments.
pub struct Target {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    msaa_view: Option<wgpu::TextureView>, // `None` at 1 sample
    depth_view: wgpu::TextureView,
}

/// GPU state shared by every surface: device, pipelines and the model.
pub struct Renderer {
    instance: wgpu::Instance,
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    samples: u32, // MSAA
    opaque_pipeline: wgpu::RenderPipeline,
    blend_pipeline: wgpu::RenderPipeline,
    joints: wgpu::Buffer,
    camera: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    meshes: Vec<GpuMesh>,
    primitives: Vec<GpuPrimitive>, // opaque, mask, blend
}

impl Renderer {
    /**
    Sets up the GPU for `first` and uploads `model`, framed so the view-space box `min..max` fills a target, with the
    MSAA samples and texture cap of `settings`.

    # Safety
    See [`WaylandHandles`].
    */
    pub unsafe fn new(
        first: WaylandHandles,
        model: &Model,
        (min, max): (Vec3, Vec3),
        settings: &Settings,
    ) -> (Renderer, Target) {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = unsafe { create_surface(&instance, first) };
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("no GPU adapter can present to this Wayland surface");

        let caps = surface.get_capabilities(&adapter);
        // Textures are sampled as sRGB, so the target must encode back to sRGB or colours come out dark.
        let format = caps.formats.iter().copied().find(|f| f.remove_srgb_suffix() != *f).unwrap_or(caps.formats[0]);
        // Counts other than 1 and 4 need the adapter's own format features.
        let specific = wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        let supported = |n| {
            [format, DEPTH_FORMAT]
                .iter()
                .all(|f| adapter.get_texture_format_features(*f).flags.sample_count_supported(n))
        };
        let samples = match settings.msaa {
            1 | 4 => settings.msaa,
            n if adapter.features().contains(specific) && supported(n) => n,
            n => {
                log::warn!("{n}x MSAA unsupported by this GPU, using {SAMPLES}x");
                SAMPLES
            }
        };
        let features = if matches!(samples, 1 | 4) { wgpu::Features::empty() } else { specific };
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor { required_features: features, ..Default::default() }),
        )
        .expect("request GPU device");

        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            log::warn!("PreMultiplied alpha unsupported, using {:?}; transparency may break", caps.alpha_modes[0]);
            caps.alpha_modes[0]
        };

        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera"),
            entries: &[
                layout_entry(0, wgpu::ShaderStages::VERTEX, buffer_binding(wgpu::BufferBindingType::Uniform)),
                layout_entry(
                    1,
                    wgpu::ShaderStages::VERTEX,
                    buffer_binding(wgpu::BufferBindingType::Storage { read_only: true }),
                ),
            ],
        });
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material"),
            entries: &[
                layout_entry(0, wgpu::ShaderStages::FRAGMENT, buffer_binding(wgpu::BufferBindingType::Uniform)),
                layout_entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                layout_entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let morph_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("morphs"),
            entries: &[
                layout_entry(0, wgpu::ShaderStages::VERTEX, buffer_binding(wgpu::BufferBindingType::Uniform)),
                layout_entry(
                    1,
                    wgpu::ShaderStages::VERTEX,
                    buffer_binding(wgpu::BufferBindingType::Storage { read_only: true }),
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("model"),
            bind_group_layouts: &[Some(&camera_layout), Some(&material_layout), Some(&morph_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let pipeline = |blend: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(if blend { "blend" } else { "opaque" }),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: VERTEX_STRIDE,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Uint16x4, 3 => Float32x4],
                    })],
                },
                primitive: wgpu::PrimitiveState::default(), // no culling: MToon is two-sided
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(!blend),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let opaque_pipeline = pipeline(false);
        let blend_pipeline = pipeline(true);

        let camera = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("camera"),
            contents: &f32_bytes(&view_proj(min, max).to_cols_array()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let joints = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("joints"),
            size: (model.joints.len() * 64) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("camera"),
            layout: &camera_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: camera.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: joints.as_entire_binding() },
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let white = Image { width: 1, height: 1, pixels: vec![255; 4] };
        let views: Vec<wgpu::TextureView> = model
            .images
            .iter()
            .chain([&white])
            .map(|img| upload_texture(&device, &queue, img, settings.max_texture))
            .collect();
        let white_view = views.last().unwrap();

        let meshes = model
            .meshes
            .iter()
            .map(|mesh| {
                let vertex_bytes: Vec<u8> = mesh
                    .vertices
                    .iter()
                    .flat_map(|v| {
                        let mut b = f32_bytes(&v.position);
                        b.extend(f32_bytes(&v.uv));
                        b.extend(v.joints.iter().flat_map(|j| j.to_ne_bytes()));
                        b.extend(f32_bytes(&v.weights));
                        b
                    })
                    .collect();
                // Deltas at `target × vertex count + vertex`; a mesh without targets binds a placeholder.
                let mut deltas: Vec<u8> =
                    mesh.targets.iter().flatten().flat_map(|d| f32_bytes(&d.to_array())).collect();
                deltas.resize(deltas.len().max(16), 0);
                let vertex_count = mesh.vertices.len() as u32;
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("morphs"),
                    contents: &morph_uniform(vertex_count, &[]),
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                });
                let deltas = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("morph deltas"),
                    contents: &deltas,
                    usage: wgpu::BufferUsages::STORAGE,
                });
                let morph_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("morphs"),
                    layout: &morph_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: deltas.as_entire_binding() },
                    ],
                });
                GpuMesh {
                    vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("vertices"),
                        contents: &vertex_bytes,
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
                    vertex_count,
                    morphs: (!mesh.targets.is_empty()).then_some(uniform),
                    morph_bind_group,
                }
            })
            .collect();

        let mut order: Vec<_> =
            model.meshes.iter().enumerate().flat_map(|(m, mesh)| mesh.primitives.iter().map(move |p| (m, p))).collect();
        order.sort_by_key(|(_, p)| match p.material.alpha {
            AlphaMode::Opaque => 0,
            AlphaMode::Mask(_) => 1,
            // Blend primitives are drawn unsorted; sort back to front if a model overlaps wrongly.
            AlphaMode::Blend => 2,
        });
        let primitives = order
            .into_iter()
            .map(|(mesh, p)| {
                let (mode, cutoff) = match p.material.alpha {
                    AlphaMode::Opaque => (0u32, 0.0f32),
                    AlphaMode::Mask(c) => (1, c),
                    AlphaMode::Blend => (2, 0.0),
                };
                let mut uniform = f32_bytes(&p.material.color);
                uniform.extend(mode.to_ne_bytes());
                uniform.extend(cutoff.to_ne_bytes());
                uniform.resize(32, 0);
                let material = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("material"),
                    contents: &uniform,
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let view = p.material.image.map_or(white_view, |i| &views[i]);
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("material"),
                    layout: &material_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: material.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
                    ],
                });
                let index_bytes: Vec<u8> = p.indices.iter().flat_map(|i| i.to_ne_bytes()).collect();
                GpuPrimitive {
                    mesh,
                    indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("indices"),
                        contents: &index_bytes,
                        usage: wgpu::BufferUsages::INDEX,
                    }),
                    index_count: p.indices.len() as u32,
                    bind_group,
                    blend: p.material.alpha == AlphaMode::Blend,
                }
            })
            .collect();

        let renderer = Renderer {
            instance,
            device,
            queue,
            format,
            alpha_mode,
            samples,
            opaque_pipeline,
            blend_pipeline,
            joints,
            camera,
            camera_bind_group,
            meshes,
            primitives,
        };
        let target = renderer.wrap(surface);
        (renderer, target)
    }

    /**
    # Safety
    See [`WaylandHandles`].
    */
    pub unsafe fn create_target(&self, handles: WaylandHandles) -> Target {
        self.wrap(unsafe { create_surface(&self.instance, handles) })
    }

    fn wrap(&self, surface: wgpu::Surface<'static>) -> Target {
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            width: 1,
            height: 1,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: self.alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let (msaa_view, depth_view) = attachments(&self.device, &config, self.samples);
        Target { surface, config, msaa_view, depth_view }
    }

    /// `width` and `height` are in buffer (physical) pixels.
    pub fn resize(&self, target: &mut Target, width: u32, height: u32) {
        target.config.width = width.max(1);
        target.config.height = height.max(1);
        target.surface.configure(&self.device, &target.config);
        (target.msaa_view, target.depth_view) = attachments(&self.device, &target.config, self.samples);
    }

    /// Frames the view-space box `min..max` to fill every target from the next draw on.
    pub fn set_frame(&self, min: Vec3, max: Vec3) {
        self.queue.write_buffer(&self.camera, 0, &f32_bytes(&view_proj(min, max).to_cols_array()));
    }

    pub fn update_joints(&self, joints: &[Mat4]) {
        let bytes: Vec<u8> = joints.iter().flat_map(|m| f32_bytes(&m.to_cols_array())).collect();
        self.queue.write_buffer(&self.joints, 0, &bytes);
    }

    /// Per mesh, the active `(target, weight)` pairs, at most `MAX_ACTIVE` each.
    pub fn update_morphs(&self, weights: &[Vec<(usize, f32)>]) {
        for (mesh, w) in self.meshes.iter().zip(weights) {
            if let Some(buffer) = &mesh.morphs {
                self.queue.write_buffer(buffer, 0, &morph_uniform(mesh.vertex_count, w));
            }
        }
    }

    fn frame(&self, target: &Target) -> Option<wgpu::SurfaceTexture> {
        match target.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                target.surface.configure(&self.device, &target.config);
                None
            }
            other => {
                log::debug!("skipping frame: {other:?}");
                None
            }
        }
    }

    /// Clears to transparent and draws the model filling the target.
    pub fn draw(&self, target: &Target) {
        let Some(frame) = self.frame(target) else { return };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        // With MSAA, draw into the samples and resolve into the frame; without, straight into the frame.
        let (draw_view, resolve_target, store) = match &target.msaa_view {
            Some(msaa) => (msaa, Some(&view), wgpu::StoreOp::Discard),
            None => (&view, None, wgpu::StoreOp::Store),
        };
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("model"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: draw_view,
                    depth_slice: None,
                    resolve_target,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            let mut blending = None;
            for p in &self.primitives {
                if blending != Some(p.blend) {
                    pass.set_pipeline(if p.blend { &self.blend_pipeline } else { &self.opaque_pipeline });
                    blending = Some(p.blend);
                }
                let mesh = &self.meshes[p.mesh];
                pass.set_bind_group(1, &p.bind_group, &[]);
                pass.set_bind_group(2, &mesh.morph_bind_group, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(p.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..p.index_count, 0, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
    }

    /// Presents a fully transparent frame.
    pub fn clear(&self, target: &Target) {
        let Some(frame) = self.frame(target) else { return };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
    }
}

unsafe fn create_surface(instance: &wgpu::Instance, handles: WaylandHandles) -> wgpu::Surface<'static> {
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(handles.display))),
        raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(handles.surface)),
    };
    unsafe { instance.create_surface_unsafe(target) }.expect("create wgpu surface")
}

fn buffer_binding(ty: wgpu::BufferBindingType) -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None }
}

fn layout_entry(binding: u32, visibility: wgpu::ShaderStages, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None }
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|f| f.to_ne_bytes()).collect()
}

/**
Orthographic projection fitting `min..max`. Near and far are negated because the camera looks down -Z: the
front (+Z) gets depth 0.
*/
fn view_proj(min: Vec3, max: Vec3) -> Mat4 {
    glam::camera::rh::proj::directx::orthographic(min.x, max.x, min.y, max.y, -max.z - 0.1, -min.z + 0.1)
}

/// The shader's `Morphs` uniform: vertex count, active count, then target indices and weights in `vec4`s.
fn morph_uniform(vertex_count: u32, active: &[(usize, f32)]) -> Vec<u8> {
    let active = &active[..active.len().min(MAX_ACTIVE)];
    let mut targets = [0u32; MAX_ACTIVE];
    let mut weights = [0f32; MAX_ACTIVE];
    for (i, &(t, w)) in active.iter().enumerate() {
        (targets[i], weights[i]) = (t as u32, w);
    }
    let mut b: Vec<u8> = [vertex_count, active.len() as u32, 0, 0].iter().flat_map(|u| u.to_ne_bytes()).collect();
    b.extend(targets.iter().flat_map(|u| u.to_ne_bytes()));
    b.extend(f32_bytes(&weights));
    debug_assert_eq!(b.len(), MORPH_UNIFORM);
    b
}

/// Multisampled colour target (none at 1 sample) and depth buffer matching the surface size.
fn attachments(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
    samples: u32,
) -> (Option<wgpu::TextureView>, wgpu::TextureView) {
    let make = |format, label| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
            .create_view(&Default::default())
    };
    ((samples > 1).then(|| make(config.format, "msaa")), make(DEPTH_FORMAT, "depth"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("shader.wgsl"))
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("shader.wgsl"))));
        naga::valid::Validator::new(Default::default(), naga::valid::Capabilities::empty())
            .validate(&module)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("shader.wgsl"))));
    }
}

/**
Uploads an sRGB texture with a full mip chain, so the model doesn't shimmer when drawn far smaller than its textures.
Levels with a side over `max` (0: none) are left out, which halves the texture until it fits.
*/
fn upload_texture(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image, max: u32) -> wgpu::TextureView {
    // Box filter in sRGB space on the CPU; a GPU blit would load faster.
    let (mut w, mut h) = (img.width, img.height);
    let mut level = img.pixels.clone();
    let mut data = Vec::new();
    let mut levels = 0;
    let mut size = None; // largest kept level
    loop {
        if max == 0 || w.max(h) <= max {
            size.get_or_insert((w, h));
            data.extend_from_slice(&level);
            levels += 1;
        }
        if w == 1 && h == 1 {
            break;
        }
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let at = |dx: u32, dy: u32| {
                        let (sx, sy) = ((2 * x + dx).min(w - 1), (2 * y + dy).min(h - 1));
                        level[((sy * w + sx) * 4 + c) as usize] as u32
                    };
                    next[((y * nw + x) * 4 + c) as usize] = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8;
                }
            }
        }
        (w, h, level) = (nw, nh, next);
    }
    let (width, height) = size.expect("1x1 always fits");
    device
        .create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("base colour"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &data,
        )
        .create_view(&Default::default())
}
