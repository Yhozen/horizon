//! Draws with the real pipelines and reads the picture back. Skipped without ray queries.

use super::*;
use crate::gfx::{Globals, Renderer, arena::Arena, resident::Resident, upload::Uploads};
use bytemuck::Zeroable;
use wgpu::util::DeviceExt;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
/// A see-through texel, white as in the firefly bush's glowing layer.
const CLEAR: [u8; 4] = [255, 255, 255, 0];
const WHITE: [u8; 4] = [255; 4];

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let features = features(&adapter, true);
    if features.is_empty() {
        return None;
    }
    let descriptor = wgpu::DeviceDescriptor {
        required_features: features,
        required_limits: adapter.limits(),
        experimental_features: experimental(features),
        ..Default::default()
    };
    Some(pollster::block_on(adapter.request_device(&descriptor)).expect("a device with rays"))
}

/// A quad that fills the picture, at the same depth whatever its layer.
fn quad(layer: u16) -> [TerrainVertex; 4] {
    [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[x, y]| {
        let pos = [x * 2.0 - 1.0, y * 2.0 - 1.0, 0.5];
        TerrainVertex::new(pos, [x, 1.0 - y], layer, u32::MAX, 0xf0)
    })
}

/// A grass block's side is dirt with grass on it in a second quad at the same depth: where the
/// grass has no texel, the dirt has to stay.
#[test]
fn a_quad_on_another_shows_it_through_its_clear_texels() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU with ray queries: skipped");
        return;
    };
    let texture = |pixels: &[[u8; 4]], width, layers| {
        device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width,
                    height: width,
                    depth_or_array_layers: layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            pixels.as_flattened(),
        )
    };
    // Layer 0: dirt. Layer 1: grass on the left, nothing on the right.
    let pixels = [RED, RED, RED, RED, GREEN, CLEAR, GREEN, CLEAR];
    let sprites = texture(&pixels, 2, 2);
    let sprites_view = sprites.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    let lightmap = texture(&[WHITE], 1, 1).create_view(&Default::default());
    let sampler = device.create_sampler(&Default::default());
    // The identity: positions are the clip space's.
    let mut globals = Globals::zeroed();
    globals.view_proj = glam::Mat4::IDENTITY.to_cols_array_2d();
    let globals = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::bytes_of(&globals),
        usage: wgpu::BufferUsages::UNIFORM,
    });

    // The renderer's layouts of terrain.wgsl's and entity.wgsl's group 0.
    let layout = |types: &[wgpu::BindingType]| {
        let entries: Vec<_> = (0..)
            .zip(types)
            .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty,
                count: None,
            })
            .collect();
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &entries,
        })
    };
    let uniform = wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let image = |view_dimension| wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension,
        multisampled: false,
    };
    let array = image(wgpu::TextureViewDimension::D2Array);
    let flat = image(wgpu::TextureViewDimension::D2);
    let filter = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
    let mut types = vec![uniform, array, filter, flat, filter];
    types.resize(12, array);
    let terrain = layout(&types);
    let entity = layout(&[uniform, flat, filter, flat, filter]);
    let mut resources = vec![
        globals.as_entire_binding(),
        wgpu::BindingResource::TextureView(&sprites_view),
        wgpu::BindingResource::Sampler(&sampler),
        wgpu::BindingResource::TextureView(&lightmap),
        wgpu::BindingResource::Sampler(&sampler),
    ];
    resources.resize(12, wgpu::BindingResource::TextureView(&sprites_view));
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
        .collect();
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &terrain,
        entries: &entries,
    });

    let entity_attributes = wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x2,2=>Uint32,3=>Unorm8x4,4=>Uint8x4,5=>Snorm8x4];
    let mut rays = RayShadows::new(
        &device,
        &Setup {
            format: wgpu::TextureFormat::Rgba8Unorm,
            terrain: &terrain,
            flat: None,
            entity: &entity,
            entity_vertex: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &entity_attributes,
            })],
            constants: &[
                ("SPRITE_GRID", 1.0),
                ("SPRITE_ARRAYS", 1.0),
                ("SPRITE_SPLIT", 2048.0),
            ],
            sprites: &sprites,
            pixels: pixels.as_flattened(),
            size: 2,
            layers: 2,
        },
    )
    .expect("a device with ray queries");

    let size = wgpu::Extent3d {
        width: 2,
        height: 2,
        depth_or_array_layers: 1,
    };
    let target = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
            view_formats: &[],
        })
    };
    let picture = target(
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureUsages::COPY_SRC,
    );
    let depth = target(
        wgpu::TextureFormat::Depth32Float,
        wgpu::TextureUsages::empty(),
    );
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 512,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let origin = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::bytes_of(&[0.0, 0.0, 0.0, 1.0 / crate::mesher::UV_STEPS]),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let indices = Renderer::quad_indices(&device, 2);
    let mut uploads = Uploads::new(&device);
    let arena = Arena::new(&device, size_of::<TerrainVertex>() as u64, 1024);

    // Dirt, then a quad of `layer` on it, as the world pass draws them at noon: the left and the
    // right pixel.
    let mut draw = |layer: u16| -> [[u8; 4]; 2] {
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&[quad(0), quad(layer)]),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        let view = View {
            camera: glam::DVec3::ZERO,
            sun_degrees: 0.0,
            sunlight: 1.0,
            sections: &Resident::default(),
            arena: &arena,
            entities: &[],
            entity_buffer: &vertices,
        };
        assert!(
            rays.scene
                .prepare((&device, &queue), &mut encoder, &mut uploads, &view)
        );
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &picture.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth.create_view(&Default::default()),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &group, &[]);
            pass.set_bind_group(2, rays.scene.group(), &[]);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.set_vertex_buffer(1, origin.slice(..));
            pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
            for pipeline in [&rays.sections.depth, &rays.sections.solid] {
                pass.set_pipeline(pipeline);
                pass.draw_indexed(0..12, 0, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            picture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &read,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(2),
                },
            },
            size,
        );
        uploads.finish(&encoder);
        queue.submit([encoder.finish()]);
        read.slice(..)
            .map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let row: [[u8; 4]; 2] =
            bytemuck::pod_read_unaligned(&read.slice(..).get_mapped_range().unwrap()[..8]);
        read.unmap();
        row
    };
    assert_eq!(draw(1), [GREEN, RED], "grass on dirt");
    // Leaves drawn opaque have no see-through texels.
    assert_eq!(draw(0x8000 | 1), [GREEN, WHITE], "opaque leaves on dirt");
}
