// Appended to terrain.wgsl after query.wgsl: terrain in the sun's and the moon's
// ray-traced shadows. A pixel no shadow reaches is exactly fs_solid's.
struct RayTerrainOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) layer: u32,
    @location(2) color: vec4<f32>,
    @location(3) spherical: f32,
    @location(4) cylindrical: f32,
    @location(5) @interpolate(flat) tile: vec3<f32>,
    // `color` as it is in a shadow: with less sky light, and the same block light.
    @location(6) shade: vec3<f32>,
    @location(7) pos: vec3<f32>,
}
fn ray_terrain_vertex(position: vec3<f32>, uv: vec2<f32>, layer: u32, color: vec4<f32>,
    light: vec2<u32>, origin: vec3<f32>) -> RayTerrainOut {
    let lit = terrain_vertex(position, uv, layer, color, light, origin);
    let pos = position + origin;
    let block = max(f32(light.y), dynamic_block_light(pos));
    var out: RayTerrainOut;
    out.clip = lit.clip;
    out.uv = lit.uv;
    out.layer = lit.layer;
    out.color = lit.color;
    out.spherical = lit.spherical;
    out.cylindrical = lit.cylindrical;
    out.tile = lit.tile;
    out.shade = (color * sample_lightmap(f32(light.x) / 16.0 * rays.tone.x, block / 16.0)).rgb;
    out.pos = pos;
    return out;
}
@vertex fn vs_terrain_rays(
    @location(0) position: vec3<f32>, @location(1) uv: vec2<u32>,
    @location(2) layer: u32, @location(3) color: vec4<f32>, @location(4) light: vec2<u32>,
    @location(5) origin: vec4<f32>) -> RayTerrainOut {
    return ray_terrain_vertex(position, terrain_uv(uv, origin.w), layer, color, light, origin.xyz);
}
@vertex fn vs_terrain_flat_rays(
    @builtin(vertex_index) vertex: u32,
    @location(0) position: vec3<f32>, @location(1) uv: vec2<u32>,
    @location(2) layer: u32, @location(3) color: vec4<f32>, @location(4) light: vec2<u32>
) -> RayTerrainOut {
    let origin = slot_origins[block_slots[vertex >> 8u]];
    return ray_terrain_vertex(position, terrain_uv(uv, origin.w), layer, color, light, origin.xyz);
}
fn ray_terrain_color(in: RayTerrainOut, normal: vec3<f32>) -> vec3<f32> {
    // No sky light, no sun to lose: caves trace nothing.
    if all(in.color.rgb - in.shade < vec3(0.002)) { return in.color.rgb; }
    return mix(in.color.rgb, in.shade, ray_shadow(in.pos, normal, true));
}
// The face's normal towards the camera, which sits at the origin.
fn ray_normal(dx: vec3<f32>, dy: vec3<f32>, pos: vec3<f32>) -> vec3<f32> {
    let n = cross(dx, dy);
    return select(n, -n, dot(n, pos) > 0.0);
}
// Only at the depth `fs_solid_depth` left, so hidden surfaces trace no ray. A quad may lie on another
// at that very depth, as the grass on a grass block's side does: its see-through texels are clear, and
// the pipeline blends them away. A `discard` here costs an M1 an eighth of its frames.
@fragment fn fs_solid_rays(in: RayTerrainOut) -> @location(0) vec4<f32> {
    let texel = sprite(in.uv, in.layer & 0x7fffu, in.tile);
    let normal = ray_normal(dpdx(in.pos), dpdy(in.pos), in.pos);
    if texel.a * in.color.a < 0.5 && (in.layer & 0x8000u) == 0u { return vec4(0.0); }
    let color = texel.rgb * ray_terrain_color(in, normal);
    return apply_fog(vec4(color, 1.0), in.spherical, in.cylindrical);
}
@fragment fn fs_translucent_rays(in: RayTerrainOut) -> @location(0) vec4<f32> {
    let texel = sprite(in.uv, in.layer & 0x7fffu, in.tile);
    let normal = ray_normal(dpdx(in.pos), dpdy(in.pos), in.pos);
    let alpha = texel.a * in.color.a;
    if alpha < 0.01 { discard; }
    let color = texel.rgb * ray_terrain_color(in, normal);
    return apply_fog(vec4(color, alpha), in.spherical, in.cylindrical);
}
// The depth of solid terrain, drawn before its colour: a ray is then traced once a pixel, however
// many leaves lie behind each other.
struct RayDepthOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) layer: u32,
    @location(2) alpha: f32,
    @location(3) @interpolate(flat) tile: vec3<f32>,
}
fn ray_depth_vertex(position: vec3<f32>, uv: vec2<f32>, layer: u32, alpha: f32,
    origin: vec3<f32>) -> RayDepthOut {
    var out: RayDepthOut;
    // As terrain_vertex places it.
    let pos = position + origin;
    out.clip = globals.view_proj * vec4(pos, 1.0);
    out.uv = uv;
    out.layer = layer;
    out.alpha = alpha;
    out.tile = sprite_tile(layer & 0x7fffu);
    return out;
}
@vertex fn vs_terrain_depth(
    @location(0) position: vec3<f32>, @location(1) uv: vec2<u32>,
    @location(2) layer: u32, @location(3) color: vec4<f32>, @location(4) light: vec2<u32>,
    @location(5) origin: vec4<f32>) -> RayDepthOut {
    return ray_depth_vertex(position, terrain_uv(uv, origin.w), layer, color.a, origin.xyz);
}
@vertex fn vs_terrain_flat_depth(
    @builtin(vertex_index) vertex: u32,
    @location(0) position: vec3<f32>, @location(1) uv: vec2<u32>,
    @location(2) layer: u32, @location(3) color: vec4<f32>, @location(4) light: vec2<u32>
) -> RayDepthOut {
    let origin = slot_origins[block_slots[vertex >> 8u]];
    return ray_depth_vertex(position, terrain_uv(uv, origin.w), layer, color.a, origin.xyz);
}
@fragment fn fs_solid_depth(in: RayDepthOut) -> @location(0) vec4<f32> {
    let alpha = sprite(in.uv, in.layer & 0x7fffu, in.tile).a * in.alpha;
    if alpha < 0.5 && (in.layer & 0x8000u) == 0u { discard; }
    return vec4(0.0);
}
