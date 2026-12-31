//! Ray-traced shadows of the sun and the moon (docs/ray-tracing.md): terrain and entities as
//! acceleration structures, which the terrain and entity shaders trace a ray through towards the
//! light. Off unless the player turns it on; the device is then opened with ray queries, and
//! without them there is no [`RayShadows`] and nothing here runs.
//!
//! Each section within `reach` chunks of the camera has a structure of its solid quads (BLAS),
//! compacted once built, and one structure places them all (TLAS). It is built again only when a
//! section's changes or the camera enters another chunk column: its instances sit relative to
//! that column. The entities' is built every frame from the vertices they are drawn with.
//!
//! The terrain structures come from upstream Horizon's MIT-licensed ones (UPSTREAM.md).

use super::{TERRAIN_ATTRIBUTES, TerrainVertex, Vertex};

mod scene;
pub(super) use scene::{Scene, View};

/// The ray query feature.
const RAY_QUERY: wgpu::Features = wgpu::Features::EXPERIMENTAL_RAY_QUERY;
/// Set in the `light` of an entity quad that casts no shadow. entity.wgsl reads only the sky and
/// block light of such quads, in the bits below.
const NO_SHADOW: u32 = 1 << 31;
/// Marks quads that turn to the camera, as particles and name tags do, or that are light
/// themselves: their shadow would turn too, or make no sense.
pub fn casts_nothing(quads: &mut [Vertex]) {
    for v in quads {
        v.light |= NO_SHADOW;
    }
}
/// Whether ray-traced shadows are asked for: `HORIZON_RAY_TRACING` (`1` on, anything else off)
/// if set, else the player's setting.
pub fn wanted(setting: bool) -> bool {
    resolve(
        std::env::var("HORIZON_RAY_TRACING").ok().as_deref(),
        setting,
    )
}
fn resolve(variable: Option<&str>, setting: bool) -> bool {
    variable.map_or(setting, |v| v == "1")
}

/// The features to open the device with: ray queries, when `wanted` and the GPU has them.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn features(adapter: &wgpu::Adapter, wanted: bool) -> wgpu::Features {
    if !wanted {
        return wgpu::Features::empty();
    }
    let features = adapter.features() & RAY_QUERY;
    if features.is_empty() {
        log::warn!(
            "Horizon renderer: {} has no ray queries: ray-traced shadows stay off",
            adapter.get_info().name
        );
    } else {
        log::info!("Horizon renderer: ray-traced shadows on");
    }
    features
}

/// The device's opt-in to `features`' experimental ones.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn experimental(features: wgpu::Features) -> wgpu::ExperimentalFeatures {
    #[cfg(not(target_arch = "wasm32"))]
    if features.contains(RAY_QUERY) {
        return horizon_ray_query::experimental_features();
    }
    let _ = features;
    wgpu::ExperimentalFeatures::disabled()
}

/// Whether `device` was opened with ray queries.
fn on(device: &wgpu::Device) -> bool {
    device.features().contains(RAY_QUERY)
}

/// What buffers that structures are built from need on top of their own usage: nothing without
/// ray queries.
pub(super) fn blas_input(device: &wgpu::Device) -> wgpu::BufferUsages {
    if on(device) {
        wgpu::BufferUsages::BLAS_INPUT
    } else {
        wgpu::BufferUsages::empty()
    }
}

pub(super) struct RayShadows {
    pub scene: Scene,
    pub sections: Terrain,
    /// The same for flat draws (`flat`), when they are on.
    pub flat: Option<Terrain>,
    pub entity: wgpu::RenderPipeline,
}

/// The terrain's pipelines. Solid terrain is drawn twice, `depth` then `solid`, so that only the
/// nearest surface of a pixel traces a ray: behind a tree, that is one of many leaves.
pub(super) struct Terrain {
    pub depth: wgpu::RenderPipeline,
    pub solid: wgpu::RenderPipeline,
    pub translucent: wgpu::RenderPipeline,
}

/// What `RayShadows::new` takes from the renderer.
pub(super) struct Setup<'a> {
    pub format: wgpu::TextureFormat,
    pub terrain: &'a wgpu::BindGroupLayout,
    pub flat: Option<&'a wgpu::BindGroupLayout>,
    pub entity: &'a wgpu::BindGroupLayout,
    pub entity_vertex: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    /// terrain.wgsl's sprite constants.
    pub constants: &'a [(&'a str, f64)],
    pub sprites: &'a wgpu::Texture,
    pub pixels: &'a [u8],
    pub size: u32,
    /// Sprites in the first array.
    pub layers: u32,
}

/// `body` (terrain.wgsl or entity.wgsl, with `extra`'s entry points) able to trace.
fn shader(body: &str, extra: &str) -> String {
    let query = include_str!("rays/query.wgsl");
    format!("enable wgpu_ray_query;\n{body}\n{query}\n{extra}")
}
fn terrain_shader() -> String {
    shader(
        include_str!("../terrain.wgsl"),
        include_str!("rays/terrain.wgsl"),
    )
}
fn entity_shader() -> String {
    shader(&super::entity_shader(), include_str!("rays/entity.wgsl"))
}

impl RayShadows {
    /// `None` on a device without ray queries.
    pub fn new(device: &wgpu::Device, s: &Setup<'_>) -> Option<Self> {
        if !on(device) {
            return None;
        }
        let scene = Scene::new(device, s);
        let layout = &scene.layout;
        let module = |label, source: String| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let terrain = module("Horizon terrain with shadow rays", terrain_shader());
        let entities = module("Horizon entities with shadow rays", entity_shader());
        let pipeline = |label, groups: &[Option<&wgpu::BindGroupLayout>], draw: Draw<'_>| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                ..Default::default()
            });
            draw.pipeline(device, label, &layout, s.format)
        };
        let origins = wgpu::vertex_attr_array![5 => Float32x4];
        let buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<TerrainVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &TERRAIN_ATTRIBUTES,
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: 16,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &origins,
            }),
        ];
        // `entries`: the vertex shaders of the shadowed and of the depth pipelines.
        let sections = |label, group, buffers: &[_], entries: [&str; 2]| {
            let make = |vertex, fragment, depth, write, blend| {
                pipeline(
                    label,
                    &[Some(s.terrain), group, Some(layout)],
                    Draw {
                        module: &terrain,
                        vertex,
                        fragment,
                        vertex_constants: &s.constants[..1],
                        constants: s.constants,
                        buffers,
                        cull: Some(wgpu::Face::Back),
                        depth,
                        blend,
                        write,
                    },
                )
            };
            use wgpu::{BlendState, ColorWrites as Color, CompareFunction::*};
            let [rays, depth] = entries;
            let blend = Some(BlendState::ALPHA_BLENDING);
            Terrain {
                depth: make(depth, "fs_solid_depth", GreaterEqual, Color::empty(), None),
                // Blended for the see-through texels of a quad that lies on another.
                solid: make(rays, "fs_solid_rays", Equal, Color::ALL, blend),
                translucent: make(rays, "fs_translucent_rays", GreaterEqual, Color::ALL, blend),
            }
        };
        let flat = s.flat.map(|draws| {
            sections(
                "Terrain with shadow rays (flat)",
                Some(draws),
                &buffers[..1],
                ["vs_terrain_flat_rays", "vs_terrain_flat_depth"],
            )
        });
        let sections = sections(
            "Terrain with shadow rays",
            None,
            &buffers,
            ["vs_terrain_rays", "vs_terrain_depth"],
        );
        let entity = pipeline(
            "Entities with shadow rays",
            &[Some(s.entity), None, Some(layout)],
            Draw {
                module: &entities,
                vertex: "vs_entity_rays",
                fragment: "fs_entity_rays",
                vertex_constants: &[],
                constants: &[],
                buffers: s.entity_vertex,
                cull: None,
                depth: wgpu::CompareFunction::GreaterEqual,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write: wgpu::ColorWrites::ALL,
            },
        );
        Some(Self {
            scene,
            sections,
            flat,
            entity,
        })
    }
}

/// A pipeline of the world pass.
struct Draw<'a> {
    module: &'a wgpu::ShaderModule,
    vertex: &'a str,
    fragment: &'a str,
    vertex_constants: &'a [(&'a str, f64)],
    constants: &'a [(&'a str, f64)],
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    cull: Option<wgpu::Face>,
    depth: wgpu::CompareFunction,
    blend: Option<wgpu::BlendState>,
    write: wgpu::ColorWrites,
}
impl Draw<'_> {
    fn pipeline(
        &self,
        device: &wgpu::Device,
        label: &str,
        layout: &wgpu::PipelineLayout,
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        let options = |constants| wgpu::PipelineCompilationOptions {
            constants,
            ..Default::default()
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: self.module,
                entry_point: Some(self.vertex),
                compilation_options: options(self.vertex_constants),
                buffers: self.buffers,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: self.cull,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(self.depth != wgpu::CompareFunction::Equal),
                depth_compare: Some(self.depth),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: self.module,
                entry_point: Some(self.fragment),
                compilation_options: options(self.constants),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: self.blend,
                    write_mask: self.write,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

#[cfg(test)]
mod draw_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use naga::valid::{Capabilities, ValidationFlags, Validator};

    #[test]
    fn the_variable_wins_over_the_setting() {
        assert!(!resolve(None, false) && resolve(None, true));
        assert!(resolve(Some("1"), false));
        assert!(!resolve(Some("0"), true) && !resolve(Some(""), true));
    }

    /// Both composed shaders validate and translate to every backend's language.
    #[test]
    fn the_shaders_translate_for_every_backend() {
        use naga::back::{hlsl, msl, pipeline_constants::process_overrides, spv};
        for (name, source) in [("terrain", terrain_shader()), ("entity", entity_shader())] {
            let module = naga::front::wgsl::parse_str(&source)
                .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&source)));
            let info = Validator::new(ValidationFlags::all(), Capabilities::all())
                .validate(&module)
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            for entry in module
                .entry_points
                .iter()
                .filter(|e| e.name.ends_with("_rays") || e.name.ends_with("_depth"))
            {
                let point = (entry.stage, entry.name.clone());
                let (module, info) = process_overrides(
                    &module,
                    &info,
                    Some((entry.stage, &entry.name)),
                    &Default::default(),
                )
                .unwrap();
                let mut text = String::new();
                let options = hlsl::Options {
                    shader_model: hlsl::ShaderModel::V6_5,
                    ..Default::default()
                };
                let pipeline = hlsl::PipelineOptions {
                    entry_point: Some(point.clone()),
                };
                hlsl::Writer::new(&mut text, &options, &pipeline)
                    .write(&module, &info, None)
                    .unwrap_or_else(|e| panic!("{} as HLSL: {e}", entry.name));
                let options = msl::Options {
                    lang_version: (2, 4),
                    ..Default::default()
                };
                msl::write_string(&module, &info, &options, &Default::default())
                    .unwrap_or_else(|e| panic!("{} as MSL: {e}", entry.name));
                let options = spv::Options {
                    lang_version: (1, 4),
                    ..Default::default()
                };
                let pipeline = spv::PipelineOptions {
                    shader_stage: point.0,
                    entry_point: point.1,
                };
                spv::write_vec(&module, &info, &options, Some(&pipeline))
                    .unwrap_or_else(|e| panic!("{} as SPIR-V: {e}", entry.name));
            }
        }
    }
}
