// SPDX-License-Identifier: AGPL-3.0-or-later

//! Off-screen layers and blend-mode shaders on wgpu: each layer is drawn
//! (4x MSAA) into a texture of its own, then combined with what is under it
//! by a full-screen pass, ping-ponging between two pictures.

use wgpu::util::DeviceExt;

pub const FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SAMPLES: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 2],
    /// Premultiplied.
    pub colour: [f32; 4],
}

pub struct Layer {
    pub mode: u32,
    pub opacity: f32,
    pub verts: Vec<Vertex>,
}

/// `layers` × `discs` discs in a 1000 × 600 field, deterministic.
pub fn scene(layers: usize, discs: usize) -> Vec<Layer> {
    let mut seed = 1u32;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % 10_000) as f32 / 10_000.0
    };
    (0..layers)
        .map(|l| {
            let mut verts = Vec::with_capacity(discs * 48 * 3);
            for _ in 0..discs {
                let (x, y, r) = (rnd() * 1000.0, rnd() * 600.0, 3.0 + rnd() * 12.0);
                let c = [rnd(), rnd(), rnd(), 1.0];
                let at = |k: usize| {
                    let a = k as f32 / 48.0 * std::f32::consts::TAU;
                    Vertex {
                        pos: [x + r * a.cos(), y + r * a.sin()],
                        colour: c,
                    }
                };
                for k in 0..48 {
                    verts.push(Vertex {
                        pos: [x, y],
                        colour: c,
                    });
                    verts.push(at(k));
                    verts.push(at(k + 1));
                }
            }
            Layer {
                mode: (l % 12) as u32,
                opacity: if l == 0 { 1.0 } else { 0.8 },
                verts,
            }
        })
        .collect()
}

struct Target {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    layer: wgpu::TextureView,
    views: [wgpu::TextureView; 2],
}

struct Uploaded {
    buffer: wgpu::Buffer,
    count: u32,
    uniform: wgpu::Buffer,
}

pub struct Blender {
    scene_pipe: wgpu::RenderPipeline,
    blend_pipe: wgpu::RenderPipeline,
    show_pipe: wgpu::RenderPipeline,
    view_bind: wgpu::BindGroup,
    view_buf: wgpu::Buffer,
    layers: Vec<Uploaded>,
    target: Option<Target>,
    show_bind: Option<wgpu::BindGroup>,
    /// What the targets take, bytes.
    pub bytes: u64,
}

fn texture(
    device: &wgpu::Device,
    (w, h): (u32, u32),
    samples: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format: FMT,
        usage,
        view_formats: &[],
    })
}

fn view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor::default())
}

impl Blender {
    pub fn new(device: &wgpu::Device, out: wgpu::TextureFormat) -> Self {
        let module = |src: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Wgsl(src.into()),
            })
        };
        let pipe = |src: &str, buffers: &[wgpu::VertexBufferLayout<'_>], fmt, samples, blend| {
            let m = module(src);
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: None,
                vertex: wgpu::VertexState {
                    module: &m,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &m,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: fmt,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
        let layout = wgpu::VertexBufferLayout {
            array_stride: size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attrs,
        };
        let scene_pipe = pipe(include_str!("scene.wgsl"), &[layout], FMT, SAMPLES, over);
        let blend_pipe = pipe(include_str!("blend.wgsl"), &[], FMT, 1, None);
        let show_pipe = pipe(include_str!("show.wgsl"), &[], out, 1, over);
        let view_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &scene_pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view_buf.as_entire_binding(),
            }],
        });
        Self {
            scene_pipe,
            blend_pipe,
            show_pipe,
            view_bind,
            view_buf,
            layers: Vec::new(),
            target: None,
            show_bind: None,
            bytes: 0,
        }
    }

    pub fn upload(&mut self, device: &wgpu::Device, layers: &[Layer]) {
        self.layers = layers
            .iter()
            .map(|l| Uploaded {
                buffer: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::cast_slice(&l.verts),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                count: l.verts.len() as u32,
                uniform: uniform(device, l.mode, l.opacity),
            })
            .collect();
    }

    pub fn resize(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        use wgpu::TextureUsages as U;
        let shown = U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST;
        let msaa = texture(device, size, SAMPLES, U::RENDER_ATTACHMENT);
        let layer = texture(device, size, 1, shown);
        let acc = [
            texture(device, size, 1, shown),
            texture(device, size, 1, shown),
        ];
        self.bytes = u64::from(size.0) * u64::from(size.1) * 4 * (u64::from(SAMPLES) + 3);
        self.target = Some(Target {
            size,
            msaa: view(&msaa),
            layer: view(&layer),
            views: [view(&acc[0]), view(&acc[1])],
        });
        self.show_bind = None;
    }

    /// Draw every layer and combine them; which of the two pictures holds
    /// the result. World → NDC is `scale`, `offset`.
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        scale: [f32; 2],
        offset: [f32; 2],
    ) -> usize {
        let v = [scale[0], scale[1], offset[0], offset[1]];
        queue.write_buffer(&self.view_buf, 0, bytemuck::cast_slice(&v));
        let Some(t) = &self.target else { return 0 };
        fn clear<'a>(
            view: &'a wgpu::TextureView,
            resolve: Option<&'a wgpu::TextureView>,
        ) -> wgpu::RenderPassColorAttachment<'a> {
            wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            }
        }
        let mut at = 0;
        drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(clear(&t.views[0], None))],
            ..Default::default()
        }));
        for l in &self.layers {
            {
                let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(clear(&t.msaa, Some(&t.layer)))],
                    ..Default::default()
                });
                p.set_pipeline(&self.scene_pipe);
                p.set_bind_group(0, &self.view_bind, &[]);
                p.set_vertex_buffer(0, l.buffer.slice(..));
                p.draw(0..l.count, 0..1);
            }
            let bind = self.blend_bind(device, &t.views[at], &t.layer, &l.uniform);
            let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(clear(&t.views[1 - at], None))],
                ..Default::default()
            });
            p.set_pipeline(&self.blend_pipe);
            p.set_bind_group(0, &bind, &[]);
            p.draw(0..3, 0..1);
            at = 1 - at;
        }
        self.show_bind = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.show_pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&t.views[at]),
            }],
        }));
        at
    }

    fn blend_bind(
        &self,
        device: &wgpu::Device,
        dst: &wgpu::TextureView,
        src: &wgpu::TextureView,
        u: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.blend_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(dst),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: u.as_entire_binding(),
                },
            ],
        })
    }

    pub fn show(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(b) = &self.show_bind {
            pass.set_pipeline(&self.show_pipe);
            pass.set_bind_group(0, b, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Combine two given pictures (premultiplied RGBA8) and read the result
    /// back: the accuracy check.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn combine(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: (u32, u32),
        dst: &[u8],
        src: &[u8],
        mode: u32,
        opacity: f32,
    ) -> Vec<u8> {
        use wgpu::TextureUsages as U;
        let make = |data: &[u8]| {
            let t = texture(device, size, 1, U::TEXTURE_BINDING | U::COPY_DST);
            queue.write_texture(
                t.as_image_copy(),
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size.0 * 4),
                    rows_per_image: None,
                },
                t.size(),
            );
            view(&t)
        };
        let out = texture(device, size, 1, U::RENDER_ATTACHMENT | U::COPY_SRC);
        let bind = self.blend_bind(
            device,
            &make(dst),
            &make(src),
            &uniform(device, mode, opacity),
        );
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let v = view(&out);
            let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &v,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            p.set_pipeline(&self.blend_pipe);
            p.set_bind_group(0, &bind, &[]);
            p.draw(0..3, 0..1);
        }
        read(device, queue, enc, &out, size)
    }
}

fn uniform(device: &wgpu::Device, mode: u32, opacity: f32) -> wgpu::Buffer {
    let data = [mode, opacity.to_bits(), 0, 0];
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(&data),
        usage: wgpu::BufferUsages::UNIFORM,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut enc: wgpu::CommandEncoder,
    t: &wgpu::Texture,
    size: (u32, u32),
) -> Vec<u8> {
    // 256-byte rows: sizes here are multiples of 64 pixels.
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(size.0) * u64::from(size.1) * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        t.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 * 4),
                rows_per_image: None,
            },
        },
        t.size(),
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    buf.slice(..).get_mapped_range().to_vec()
}
