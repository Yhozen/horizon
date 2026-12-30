//! The acceleration structures of [`super::RayShadows`], and what its shaders read of them.

use super::{NO_SHADOW, Setup};
use crate::fast_hash::{FxHashMap, FxHashSet};
use crate::gfx::{
    SectionGpu, SectionKey, TerrainVertex, Vertex, arena::Arena, resident, upload::Uploads,
};
use glam::{DVec3, Vec3};

/// Quads whose structures are built per frame at most, unless one section has more: a world that
/// just loaded builds over a few frames, the nearest sections first.
const QUADS_PER_FRAME: usize = 1 << 17;
/// Chunks around the camera with shadows, unless `HORIZON_RT_CHUNKS` says otherwise.
const REACH: i32 = 8;
/// Entities farther than this many blocks cast no shadow.
const ENTITY_REACH: f32 = 64.0;
/// The share of the sky light that is left in a shadow.
const SHADOW_SKY: f32 = 0.45;
/// The moon's shadows against the sun's.
const MOON: f32 = 0.6;
const STRIDE: u64 = std::mem::size_of::<TerrainVertex>() as u64;

/// `query.wgsl`'s `Rays`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
    light: [f32; 4],
    place: [f32; 4],
    tone: [f32; 4],
    entities_low: [f32; 4],
    entities_high: [f32; 4],
}

/// The body whose light casts the shadows: the direction towards it, and how dark they are.
/// Zero near the horizon, where the sun and the moon take over from each other. `sunlight`: how
/// much of the light the weather lets through.
fn light(sun_degrees: f32, sunlight: f32) -> (Vec3, f32) {
    let angle = sun_degrees.to_radians();
    // The sky turns around z: the sun rises in the east (+x) at -90 degrees.
    let sun = Vec3::new(-angle.sin(), angle.cos(), 0.0);
    let (towards, full) = if sun.y >= 0.0 {
        (sun, 1.0)
    } else {
        (-sun, MOON)
    };
    let t = (towards.y / 0.15).clamp(0.0, 1.0);
    // No component is 0: the shader divides by them.
    let towards = Vec3::select(
        towards.abs().cmplt(Vec3::splat(1e-5)),
        Vec3::splat(1e-5),
        towards,
    );
    (
        towards,
        full * sunlight.clamp(0.0, 1.0) * t * t * (3.0 - 2.0 * t),
    )
}

/// A section's solid quads as its structure takes them.
struct Quads {
    /// Quad numbers in the section's vertices: opaque ones, then those with see-through texels.
    order: Vec<u32>,
    opaque: u32,
    /// The second kind, for the shader's texel test (`cutout`).
    cutouts: Vec<[u32; 4]>,
}

/// A cut-out quad for the shader: the UVs of corners 0, 1 and 2, and the sprite's layer.
fn cutout(quad: &[TerrainVertex; 4]) -> [u32; 4] {
    let uv = |v: &TerrainVertex| u32::from(v.uv[0]) | u32::from(v.uv[1]) << 16;
    [
        uv(&quad[0]),
        uv(&quad[1]),
        uv(&quad[2]),
        u32::from(quad[0].layer & 0x7fff),
    ]
}

/// Sorts a section's solid quads. `see_through[layer]`: the sprite has texels a ray passes.
/// Layers past the list (a pack's or a mod's second sprite array) are taken as opaque.
///
/// Quads without sky light are left out, which is most of the ground: a ray that reaches the sky
/// last crosses a surface open to it, so one without them is blocked all the same.
fn sort_quads(solid: &[TerrainVertex], see_through: &[bool]) -> Quads {
    let quads = solid.as_chunks::<4>().0;
    let mut order = Vec::with_capacity(quads.len());
    let mut last = Vec::new();
    let mut cutouts = Vec::new();
    for (i, quad) in quads.iter().enumerate() {
        if quad.iter().all(|v| v.light & 0xff == 0) {
            continue;
        }
        let layer = quad[0].layer;
        // Bit 15: leaves drawn opaque.
        let through = layer & 0x8000 == 0 && see_through.get(layer as usize) == Some(&true);
        if through {
            last.push(i as u32);
            cutouts.push(cutout(quad));
        } else {
            order.push(i as u32);
        }
    }
    let opaque = order.len() as u32;
    order.extend(last);
    Quads {
        order,
        opaque,
        cutouts,
    }
}

/// Which sprites have texels a ray passes.
fn see_through(pixels: &[u8], size: u32, layers: u32) -> Vec<bool> {
    pixels
        .chunks_exact((size * size * 4) as usize)
        .take(layers as usize)
        .map(|sprite| sprite.as_chunks::<4>().0.iter().any(|p| p[3] < 128))
        .collect()
}

/// A section's structure, and its cut-out quads in the store.
struct Built {
    blas: wgpu::Blas,
    cutouts: Option<(u64, u64)>,
}

pub(in crate::gfx) struct Scene {
    quads: FxHashMap<SectionKey, Quads>,
    built: FxHashMap<SectionKey, Built>,
    /// Sections uploaded or removed since their structure was built.
    dirty: FxHashSet<SectionKey>,
    terrain: wgpu::Tlas,
    /// The camera's chunk column when `terrain` was built.
    anchor: Option<(i32, i32)>,
    reach: i32,
    /// Built last frame: to measure for compaction, now submitted.
    to_compact: Vec<(SectionKey, wgpu::Blas)>,
    compacting: Vec<(SectionKey, wgpu::Blas)>,
    /// The cut-out quads of every structure, in its first page.
    cutouts: Arena,
    cutouts_full: bool,
    entities: wgpu::Tlas,
    entity_blas: Option<(wgpu::Blas, wgpu::BlasTriangleGeometrySizeDescriptor)>,
    entity_indices: wgpu::Buffer,
    entity_scratch: Vec<u32>,
    /// `entities` was built and has none.
    entities_empty: bool,
    see_through: Vec<bool>,
    uniform: wgpu::Buffer,
    sprites: wgpu::TextureView,
    sampler: wgpu::Sampler,
    pub(super) layout: wgpu::BindGroupLayout,
    /// The bind group and the cut-out buffer it holds.
    group: Option<(wgpu::BindGroup, wgpu::Buffer)>,
}

impl Scene {
    pub fn new(device: &wgpu::Device, s: &Setup<'_>) -> Self {
        Self {
            quads: FxHashMap::default(),
            built: FxHashMap::default(),
            dirty: FxHashSet::default(),
            terrain: tlas(device, "Terrain sections", 1024),
            anchor: None,
            reach: std::env::var("HORIZON_RT_CHUNKS")
                .ok()
                .and_then(|v| v.parse().ok())
                .map_or(REACH, |v: i32| v.clamp(1, 32)),
            to_compact: Vec::new(),
            compacting: Vec::new(),
            cutouts: Arena::cutouts(device, 1 << 16),
            cutouts_full: false,
            entities: tlas(device, "Entities", 1),
            entity_blas: None,
            entity_indices: index_buffer(device, 1024),
            entity_scratch: Vec::new(),
            entities_empty: false,
            see_through: see_through(s.pixels, s.size, s.layers),
            uniform: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Shadow rays"),
                size: std::mem::size_of::<Uniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sprites: s.sprites.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("Shadow ray texels"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                ..Default::default()
            }),
            layout: layout(device),
            group: None,
        }
    }

    /// Section `key` got `solid` as its solid quads.
    pub fn upload(&mut self, key: SectionKey, solid: &[TerrainVertex]) {
        let quads = sort_quads(solid, &self.see_through);
        if quads.order.is_empty() {
            self.remove(key);
        } else {
            self.quads.insert(key, quads);
            self.dirty.insert(key);
        }
    }
    /// Section `key` lost its mesh.
    pub fn remove(&mut self, key: SectionKey) {
        if self.quads.remove(&key).is_some() {
            self.dirty.insert(key);
        }
    }
    /// Every section is gone (a new world, another dimension).
    pub fn clear(&mut self) {
        self.quads.clear();
        self.built.clear();
        self.dirty.clear();
        self.to_compact.clear();
        self.compacting.clear();
        self.cutouts.clear();
        self.group = None;
        self.anchor = None;
    }
    /// The frame's commands are submitted.
    pub fn submitted(&mut self) {
        self.cutouts.free_retired();
    }
    /// The bind group of this frame's shadows, after `prepare`.
    pub fn group(&self) -> &wgpu::BindGroup {
        &self.group.as_ref().expect("prepared rays").0
    }

    /// Records the frame's builds in `encoder`, before its first pass. False when nothing casts
    /// shadows (the light is at the horizon or behind clouds): the plain pipelines then draw.
    pub fn prepare(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        uploads: &mut Uploads,
        view: &View<'_>,
    ) -> bool {
        let (towards, strength) = light(view.sun_degrees, view.sunlight);
        if strength <= 0.0 {
            return false;
        }
        let column = resident::camera_column(view.camera);
        self.build_sections(device, queue, encoder, uploads, view, column);
        let [low, high] = self.build_entities(device, encoder, uploads, view);
        let uniform = Uniform {
            light: towards.extend(strength).to_array(),
            place: [
                (view.camera.x - f64::from(column.0 * 16)) as f32,
                view.camera.y as f32,
                (view.camera.z - f64::from(column.1 * 16)) as f32,
                (self.reach * 16) as f32,
            ],
            tone: [SHADOW_SKY, 0.0, 0.0, 0.0],
            entities_low: low.extend(0.0).to_array(),
            entities_high: high.extend(0.0).to_array(),
        };
        uploads.buffer(encoder, &self.uniform, 0, bytemuck::bytes_of(&uniform));
        self.bind(device);
        true
    }

    /// Swaps structures built on earlier frames for compacted copies, made once the GPU has
    /// measured them. Whether any was.
    fn compact(&mut self, queue: &wgpu::Queue) -> bool {
        let mut changed = false;
        let built = &mut self.built;
        self.compacting.retain(|(key, blas)| {
            let Some(now) = built.get_mut(key).filter(|b| b.blas == *blas) else {
                return false;
            };
            if !blas.ready_for_compaction() {
                return true;
            }
            now.blas = queue.compact_blas(blas);
            changed = true;
            false
        });
        for (key, blas) in std::mem::take(&mut self.to_compact) {
            if self.built.get(&key).is_some_and(|b| b.blas == blas) {
                blas.prepare_compaction_async(|_| {});
                self.compacting.push((key, blas));
            }
        }
        changed
    }

    fn drop_built(&mut self, key: SectionKey) -> bool {
        let Some(old) = self.built.remove(&key) else {
            return false;
        };
        if let Some((start, len)) = old.cutouts {
            self.cutouts.release(0, start, len);
        }
        true
    }

    /// Room for `len` cut-out quads in the store's first page, the only one the shader binds.
    fn store_cutouts(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        len: u64,
    ) -> Option<u64> {
        let range = self.cutouts.alloc(device, encoder, len);
        match range {
            // An instance's custom data has 24 bits.
            Some((0, start)) if start < 1 << 24 => return Some(start),
            Some((page, start)) => self.cutouts.release(page, start, len),
            None => {}
        }
        if !std::mem::replace(&mut self.cutouts_full, true) {
            log::warn!("Horizon: no room for more cut-out blocks: rays take some leaves as solid");
        }
        None
    }

    /// Builds the structures of sections that changed, and the one that places them.
    fn build_sections(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        uploads: &mut Uploads,
        view: &View<'_>,
        column: (i32, i32),
    ) {
        let mut changed = self.compact(queue);
        if self.anchor != Some(column) {
            // A margin, so walking along a chunk border doesn't build the same ones again.
            let keep = self.reach + 2;
            let far: Vec<_> = (self.built.keys().copied())
                .filter(|k| away(*k, column) > keep)
                .collect();
            for key in far {
                changed |= self.drop_built(key);
            }
            for &key in self.quads.keys() {
                if away(key, column) <= self.reach && !self.built.contains_key(&key) {
                    self.dirty.insert(key);
                }
            }
        }
        let mut waiting: Vec<_> = std::mem::take(&mut self.dirty).into_iter().collect();
        waiting.sort_unstable_by_key(|&k| (away(k, column), k));
        let mut indices: Vec<u32> = Vec::new();
        let mut builds = Vec::new();
        for key in waiting {
            let section = view.sections.find(key).filter(|s| s.solid > 0);
            let near = away(key, column) <= self.reach;
            let (Some(section), Some(quads)) = (section.filter(|_| near), self.quads.get(&key))
            else {
                // Gone, or out of reach: built when the camera comes near.
                changed |= self.drop_built(key);
                continue;
            };
            let count = quads.order.len();
            if !indices.is_empty() && indices.len() / 6 + count > QUADS_PER_FRAME {
                self.dirty.insert(key);
                continue;
            }
            let first = indices.len() as u32;
            indices.extend(quads.order.iter().flat_map(|q| quad_indices(q * 4)));
            let mut opaque = quads.opaque;
            let cutouts = (!quads.cutouts.is_empty())
                .then(|| bytemuck::cast_slice::<_, u8>(&quads.cutouts).to_vec());
            changed |= self.drop_built(key);
            let mut stored = None;
            if let Some(bytes) = cutouts {
                let len = bytes.len() as u64 / 16;
                match self.store_cutouts(device, encoder, len) {
                    Some(start) => {
                        uploads.buffer(encoder, self.cutouts.buffer(0), start * 16, &bytes);
                        stored = Some((start, len));
                    }
                    None => opaque = count as u32,
                }
            }
            let sizes = geometry_sizes(section.solid * 4, opaque, count as u32 - opaque);
            let blas = section_blas(device, &sizes);
            builds.push(Build {
                blas: blas.clone(),
                sizes,
                first,
                page: section.page,
                start: section.start,
            });
            self.to_compact.push((key, blas.clone()));
            self.built.insert(
                key,
                Built {
                    blas,
                    cutouts: stored,
                },
            );
        }
        if builds.is_empty() && !changed && self.anchor == Some(column) {
            return;
        }
        self.place_sections(device, column);
        self.anchor = Some(column);
        let indices = wgpu::util::DeviceExt::create_buffer_init(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("Section structure indices"),
                contents: bytemuck::cast_slice(if indices.is_empty() { &[0] } else { &indices }),
                usage: wgpu::BufferUsages::BLAS_INPUT,
            },
        );
        let entries: Vec<_> = builds
            .iter()
            .map(|b| b.entry(view.arena, &indices))
            .collect();
        encoder.build_acceleration_structures(&entries, [&self.terrain]);
    }

    /// Lists the sections within reach in the terrain's structure.
    fn place_sections(&mut self, device: &wgpu::Device, column: (i32, i32)) {
        let near: Vec<_> = (self.built.iter())
            .filter(|(k, _)| away(**k, column) <= self.reach)
            .collect();
        if near.len() > self.terrain.get().len() {
            let room = (near.len() as u32).next_power_of_two();
            self.terrain = tlas(device, "Terrain sections", room);
            self.group = None;
        }
        let slots = self.terrain.get().len();
        let slots = self.terrain.get_mut_slice(0..slots).expect("every slot");
        slots.fill(None);
        for (slot, (key, built)) in slots.iter_mut().zip(near) {
            let first = built.cutouts.map_or(0, |(start, _)| start as u32);
            *slot = Some(instance(&built.blas, instance_origin(*key, column), first));
        }
    }

    /// The entities' structure, from the vertices the frame draws them with, and the box around
    /// those that cast.
    fn build_entities(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        uploads: &mut Uploads,
        view: &View<'_>,
    ) -> [Vec3; 2] {
        let [mut low, mut high] = [Vec3::INFINITY, Vec3::NEG_INFINITY];
        self.entity_scratch.clear();
        for (i, quad) in view.entities.as_chunks::<4>().0.iter().enumerate() {
            if entity_casts(quad) {
                self.entity_scratch.extend(quad_indices(i as u32 * 4));
                for v in quad {
                    low = low.min(v.pos.into());
                    high = high.max(v.pos.into());
                }
            }
        }
        let count = self.entity_scratch.len() as u32;
        if count == 0 {
            if !self.entities_empty {
                self.entities[0] = None;
                encoder.build_acceleration_structures([], [&self.entities]);
                self.entities_empty = true;
            }
            // A finite box that holds nothing.
            return [Vec3::ONE, Vec3::NEG_ONE];
        }
        self.entities_empty = false;
        let vertices = view.entities.len() as u32;
        let fits = |s: &wgpu::BlasTriangleGeometrySizeDescriptor| {
            s.vertex_count >= vertices && s.index_count >= Some(count)
        };
        if !self.entity_blas.as_ref().is_some_and(|(_, s)| fits(s)) {
            let (vertices, count) = (vertices.next_power_of_two(), room_for(count));
            let size = geometry_size(vertices, count, OPAQUE);
            let blas = device.create_blas(
                &wgpu::CreateBlasDescriptor {
                    label: Some("Entities"),
                    flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
                    update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                },
                wgpu::BlasGeometrySizeDescriptors::Triangles {
                    descriptors: vec![size.clone()],
                },
            );
            self.entity_indices = index_buffer(device, count);
            self.entity_blas = Some((blas, size));
        }
        let (blas, _) = self.entity_blas.as_ref().expect("just made");
        uploads.buffer(
            encoder,
            &self.entity_indices,
            0,
            bytemuck::cast_slice(&self.entity_scratch),
        );
        self.entities[0] = Some(instance(blas, [0.0; 3], 0));
        let size = geometry_size(vertices, count, OPAQUE);
        let entry = wgpu::BlasBuildEntry {
            blas,
            geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                size: &size,
                vertex_buffer: view.entity_buffer,
                first_vertex: 0,
                vertex_stride: std::mem::size_of::<Vertex>() as u64,
                index_buffer: Some(&self.entity_indices),
                first_index: Some(0),
                transform_buffer: None,
                transform_buffer_offset: None,
            }]),
        };
        encoder.build_acceleration_structures([&entry], [&self.entities]);
        [low, high]
    }

    /// The bind group again when something in it was replaced.
    fn bind(&mut self, device: &wgpu::Device) {
        let cutouts = if self.cutouts.has_page(0) {
            self.cutouts.buffer(0).clone()
        } else {
            // Nothing cut out near: a buffer to bind.
            match &self.group {
                Some((_, buffer)) => buffer.clone(),
                None => device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("No cut-out quads"),
                    size: 16,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                }),
            }
        };
        if self.group.as_ref().is_some_and(|(_, b)| *b == cutouts) {
            return;
        }
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Shadow rays"),
            layout: &self.layout,
            entries: &[
                entry(0, self.uniform.as_entire_binding()),
                entry(1, self.terrain.as_binding()),
                entry(2, self.entities.as_binding()),
                entry(3, cutouts.as_entire_binding()),
                entry(4, wgpu::BindingResource::TextureView(&self.sprites)),
                entry(5, wgpu::BindingResource::Sampler(&self.sampler)),
            ],
        });
        self.group = Some((group, cutouts));
    }
}

/// What the frame draws, for `Scene::prepare`.
pub(in crate::gfx) struct View<'a> {
    pub camera: DVec3,
    /// `Sky::sun_angle`.
    pub sun_degrees: f32,
    /// `Frame::sunlight`.
    pub sunlight: f32,
    pub sections: &'a resident::Resident<SectionGpu>,
    pub arena: &'a Arena,
    /// The entity quads the world pass draws, camera-relative, as `entity_buffer` starts.
    pub entities: &'a [Vertex],
    pub entity_buffer: &'a wgpu::Buffer,
}

/// A section's structure to build this frame.
struct Build {
    blas: wgpu::Blas,
    sizes: Vec<wgpu::BlasTriangleGeometrySizeDescriptor>,
    /// Its first index.
    first: u32,
    page: u32,
    start: u64,
}
impl Build {
    /// Reads the section's vertices from the arena: the position is `TerrainVertex`'s first field.
    fn entry<'a>(
        &'a self,
        arena: &'a Arena,
        indices: &'a wgpu::Buffer,
    ) -> wgpu::BlasBuildEntry<'a> {
        let mut first = self.first;
        let geometries = self.sizes.iter().map(|size| {
            let geometry = wgpu::BlasTriangleGeometry {
                size,
                vertex_buffer: arena.buffer(self.page),
                first_vertex: self.start as u32,
                vertex_stride: STRIDE,
                index_buffer: Some(indices),
                first_index: Some(first),
                transform_buffer: None,
                transform_buffer_offset: None,
            };
            first += size.index_count.unwrap_or(0);
            geometry
        });
        wgpu::BlasBuildEntry {
            blas: &self.blas,
            geometry: wgpu::BlasGeometries::TriangleGeometries(geometries.collect()),
        }
    }
}

/// How many chunks section `key` is from `column`, along the farther of x and z.
fn away(key: SectionKey, column: (i32, i32)) -> i32 {
    (key.0 - column.0).abs().max((key.2 - column.1).abs())
}
/// Where section `key` sits relative to the corner of chunk column `anchor`.
fn instance_origin(key: SectionKey, anchor: (i32, i32)) -> [f32; 3] {
    [
        ((key.0 - anchor.0) * 16) as f32,
        (crate::chunk::MIN_Y + key.1 * 16) as f32,
        ((key.2 - anchor.1) * 16) as f32,
    ]
}
fn instance(blas: &wgpu::Blas, [x, y, z]: [f32; 3], data: u32) -> wgpu::TlasInstance {
    #[rustfmt::skip]
    let place = [
        1.0, 0.0, 0.0, x,
        0.0, 1.0, 0.0, y,
        0.0, 0.0, 1.0, z,
    ];
    wgpu::TlasInstance::new(blas, place, data, 0xff)
}
/// The triangles of the quad whose first vertex is `v`, as they are drawn.
fn quad_indices(v: u32) -> [u32; 6] {
    [v, v + 1, v + 2, v, v + 2, v + 3]
}
/// Room for `count` indices and for more next frame, in whole triangles.
fn room_for(count: u32) -> u32 {
    (count / 6).next_power_of_two() * 6
}
/// Whether an entity quad casts a shadow: near, and part of a body (not a glint, a beam, a
/// portal or an unlit quad; `Vertex::layer` is its overlay), unless `casts_nothing` marked it.
fn entity_casts(quad: &[Vertex; 4]) -> bool {
    matches!(quad[0].layer, 0 | 1 | 5 | 16..=31)
        && quad[0].light & NO_SHADOW == 0
        && Vec3::from(quad[0].pos).length_squared() < ENTITY_REACH * ENTITY_REACH
}

const OPAQUE: wgpu::AccelerationStructureGeometryFlags =
    wgpu::AccelerationStructureGeometryFlags::OPAQUE;
fn geometry_size(
    vertices: u32,
    indices: u32,
    flags: wgpu::AccelerationStructureGeometryFlags,
) -> wgpu::BlasTriangleGeometrySizeDescriptor {
    wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: vertices,
        index_format: Some(wgpu::IndexFormat::Uint32),
        index_count: Some(indices),
        flags,
    }
}
/// A section's geometries, without the empty one: `opaque` quads, then `cutout` ones, which rays
/// stop at to test their texel.
fn geometry_sizes(
    vertices: u32,
    opaque: u32,
    cutout: u32,
) -> Vec<wgpu::BlasTriangleGeometrySizeDescriptor> {
    [
        (opaque, OPAQUE),
        (cutout, wgpu::AccelerationStructureGeometryFlags::empty()),
    ]
    .into_iter()
    .filter(|(quads, _)| *quads > 0)
    .map(|(quads, flags)| geometry_size(vertices, quads * 6, flags))
    .collect()
}
fn section_blas(
    device: &wgpu::Device,
    sizes: &[wgpu::BlasTriangleGeometrySizeDescriptor],
) -> wgpu::Blas {
    device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Terrain section"),
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE
                | wgpu::AccelerationStructureFlags::ALLOW_COMPACTION,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: sizes.to_vec(),
        },
    )
}
fn tlas(device: &wgpu::Device, label: &str, room: u32) -> wgpu::Tlas {
    device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some(label),
        max_instances: room,
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}
fn index_buffer(device: &wgpu::Device, indices: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Entity structure indices"),
        size: u64::from(indices) * 4,
        usage: wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// `query.wgsl`'s group.
fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let fragment = wgpu::ShaderStages::FRAGMENT;
    let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    };
    let buffer = |ty| wgpu::BindingType::Buffer {
        ty,
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let structure = wgpu::BindingType::AccelerationStructure {
        vertex_return: false,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Shadow rays"),
        entries: &[
            entry(
                0,
                wgpu::ShaderStages::VERTEX_FRAGMENT,
                buffer(wgpu::BufferBindingType::Uniform),
            ),
            entry(1, fragment, structure),
            entry(2, fragment, structure),
            entry(
                3,
                fragment,
                buffer(wgpu::BufferBindingType::Storage { read_only: true }),
            ),
            entry(
                4,
                fragment,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
            ),
            entry(
                5,
                fragment,
                wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            ),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    #[test]
    fn the_light_follows_the_sun_and_then_the_moon() {
        // Noon, straight up; mid-morning, from the east.
        let (up, strength) = light(0.0, 1.0);
        assert!(close(up, Vec3::Y) && strength == 1.0, "{up} {strength}");
        let (morning, strength) = light(-45.0, 1.0);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(morning, Vec3::new(half, half, 0.0)) && strength == 1.0);
        // Midnight: the moon, opposite the sun.
        let (moon, strength) = light(180.0, 1.0);
        assert!(
            close(moon, Vec3::Y) && strength == MOON,
            "{moon} {strength}"
        );
        // None as they swap at the horizon, nor in full rain or without a sun.
        assert!(light(90.0, 1.0).1 < 1e-6 && light(-90.0, 1.0).1 < 1e-6);
        assert_eq!(light(0.0, 0.0).1, 0.0);
        // Never below the ground, and never a component the shader can't divide by.
        for degrees in -180..=180 {
            let (towards, _) = light(degrees as f32, 1.0);
            assert!(towards.y > 0.0 && towards.abs().min_element() >= 1e-5);
        }
    }

    fn quad(layer: u16, light: u16) -> [TerrainVertex; 4] {
        [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
            .map(|uv| TerrainVertex::new([uv[0], 1.0, uv[1]], uv, layer, u32::MAX, light))
    }

    #[test]
    fn quads_sort_by_what_a_ray_does_at_them() {
        let see_through = [false, true];
        let sky = 0xf0;
        let quads = [
            quad(1, sky),          // leaves
            quad(0, sky),          // stone
            quad(0, 0xf000),       // stone lit by a torch alone
            quad(0x8000 | 1, sky), // leaves drawn opaque
            quad(7, sky),          // past the list
        ];
        let sorted = sort_quads(quads.as_flattened(), &see_through);
        assert_eq!(sorted.order, [1, 3, 4, 0]);
        assert_eq!(sorted.opaque, 3);
        assert_eq!(sorted.cutouts, [[0, 0x8000, 0x8000_8000, 1]]);
        assert!(sort_quads(&[], &see_through).order.is_empty());
    }

    #[test]
    fn sprites_with_clear_texels_are_see_through() {
        let (solid, clear) = ([9, 9, 9, 255], [0, 0, 0, 0]);
        let pixels = [solid, solid, solid, solid, solid, clear, solid, solid];
        assert_eq!(see_through(pixels.as_flattened(), 2, 2), [false, true]);
        assert_eq!(see_through(pixels.as_flattened(), 2, 1), [false]);
    }

    #[test]
    fn sections_sit_relative_to_the_cameras_column() {
        let bottom = crate::chunk::MIN_Y as f32;
        assert_eq!(instance_origin((5, 0, -3), (5, -3)), [0.0, bottom, 0.0]);
        assert_eq!(
            instance_origin((-2, 4, 1), (1, 0)),
            [-48.0, bottom + 64.0, 16.0]
        );
        assert_eq!(away((-2, 4, 1), (1, 0)), 3);
    }

    #[test]
    fn bodies_cast_and_particles_and_name_tags_do_not() {
        let at = |x: f32, layer| {
            [Vertex {
                pos: [x, 0.0, 0.0],
                uv: [0.0; 2],
                layer,
                color: u32::MAX,
                light: 0,
                normal: [0; 4],
            }; 4]
        };
        assert!(entity_casts(&at(1.0, 0)));
        assert!(entity_casts(&at(1.0, 1)), "hurt");
        assert!(!entity_casts(&at(1.0, 2)), "unlit");
        assert!(!entity_casts(&at(ENTITY_REACH + 1.0, 0)), "far");
        let mut particle = at(1.0, 0);
        super::super::casts_nothing(&mut particle);
        assert!(!entity_casts(&particle), "a particle");
    }
}
