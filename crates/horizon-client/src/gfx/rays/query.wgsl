// Shadow rays (gfx/rays.rs): goes after terrain.wgsl and entity.wgsl where the device has
// ray queries and the player turned ray-traced shadows on. Everything here is in group 2.
struct Rays {
    // xyz: towards the sun or the moon; w: how dark its shadows are, 0 to 1.
    light: vec4<f32>,
    // xyz: from camera-relative to the terrain structure's space; w: the distance shadows reach.
    place: vec4<f32>,
    // x: the share of the sky light that is left in a shadow.
    tone: vec4<f32>,
    // The box around the entities that cast shadows, camera-relative; nothing is inside when the
    // low corner is past the high one.
    entities_low: vec4<f32>,
    entities_high: vec4<f32>,
}
@group(2) @binding(0) var<uniform> rays: Rays;
@group(2) @binding(1) var ray_terrain: acceleration_structure;
@group(2) @binding(2) var ray_entities: acceleration_structure;
// The quads with see-through texels, as scene.rs's `cutout` packs them: the UVs of corners 0, 1
// and 2 (terrain.wgsl's fixed point), then the sprite's layer.
@group(2) @binding(3) var<storage, read> ray_cutouts: array<vec4<u32>>;
@group(2) @binding(4) var ray_sprites: texture_2d_array<f32>;
@group(2) @binding(5) var ray_sampler: sampler;

fn ray_uv(packed: u32) -> vec2<f32> {
    return vec2(f32(packed & 0xffffu), f32(packed >> 16u)) / 32768.0;
}
// Whether the texel a ray crosses on triangle `primitive` of a cut-out quad is there. A quad is
// the triangles 0 1 2 and 0 2 3; its corner 3 is 0 + 2 - 1.
fn ray_texel(quads: u32, primitive: u32, at: vec2<f32>) -> bool {
    let quad = ray_cutouts[quads + primitive / 2u];
    let a = ray_uv(quad.x);
    let b = ray_uv(quad.y);
    let c = ray_uv(quad.z);
    var uv = a + (b - a) * at.x + (c - a) * at.y;
    if primitive % 2u == 1u {
        uv = a + (c - a) * at.x + (c - b) * at.y;
    }
    return textureSampleLevel(ray_sprites, ray_sampler, uv, i32(quad.w), 0.0).a >= 0.5;
}
// Whether terrain stands between `start` (camera-relative) and the light.
fn terrain_blocks(start: vec3<f32>) -> bool {
    var query: ray_query;
    rayQueryInitialize(&query, ray_terrain, RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0xffu, 0.0,
        rays.place.w * 2.0, start + rays.place.xyz, rays.light.xyz));
    // Stops only at cut-out quads: the others are opaque to the structure.
    while rayQueryProceed(&query) {
        let hit = rayQueryGetCandidateIntersection(&query);
        if ray_texel(hit.instance_custom_data, hit.primitive_index, hit.barycentrics) {
            return true;
        }
    }
    return rayQueryGetCommittedIntersection(&query).kind != RAY_QUERY_INTERSECTION_NONE;
}
// Whether a mob or another entity stands there. All of its quads are opaque to rays.
fn entity_blocks(start: vec3<f32>) -> bool {
    // Most rays miss the box: they need no structure.
    let a = (rays.entities_low.xyz - start) / rays.light.xyz;
    let b = (rays.entities_high.xyz - start) / rays.light.xyz;
    let near = min(a, b);
    let away = max(a, b);
    if max(max(near.x, near.y), max(near.z, 0.0)) > min(min(away.x, away.y), away.z) { return false; }
    var query: ray_query;
    rayQueryInitialize(&query, ray_entities, RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0xffu, 0.0,
        rays.place.w * 2.0, start, rays.light.xyz));
    while rayQueryProceed(&query) {}
    return rayQueryGetCommittedIntersection(&query).kind != RAY_QUERY_INTERSECTION_NONE;
}
// How much of the shadow's colour a surface at camera-relative `pos` takes. `normal` faces the
// camera and needs no unit length.
fn ray_shadow(pos: vec3<f32>, normal: vec3<f32>, entities: bool) -> f32 {
    let far = rays.place.w;
    let away = max(length(pos.xz), abs(pos.y));
    let strength = rays.light.w * (1.0 - smoothstep(far * 0.8, far, away));
    if strength <= 0.0 { return 0.0; }
    let n = normalize(normal);
    let facing = dot(n, rays.light.xyz);
    // A block's side turned from the light is in its own shadow. Plants and other slanted quads
    // are thin: light reaches both of their sides.
    let square = max(max(abs(n.x), abs(n.y)), abs(n.z)) > 0.999;
    if square && facing < -0.001 { return strength; }
    // Off the surface, towards the light: more with the distance, as floats get coarser.
    let start = pos + n * select(1.0, -1.0, facing < -0.001) * (0.004 + away * 0.0002);
    if terrain_blocks(start) || (entities && entity_blocks(start)) { return strength; }
    return 0.0;
}
