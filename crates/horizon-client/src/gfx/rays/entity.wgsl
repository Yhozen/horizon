// Appended to entity.wgsl after query.wgsl: mobs, items and block entities in the terrain's
// shadows. They do not shade each other or themselves: a hat's clear outer box would darken the
// head inside it.
struct RayEntityOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) back_color: vec4<f32>,
    @location(3) overlay_color: vec4<f32>,
    @location(4) light_color: vec4<f32>,
    // light_color in a shadow.
    @location(5) shade: vec3<f32>,
    @location(6) pos: vec3<f32>,
    @location(7) spherical: f32,
    @location(8) cylindrical: f32,
}
@vertex fn vs_entity_rays(@location(0) position: vec3<f32>, @location(1) uv: vec2<f32>,
    @location(2) overlay: u32, @location(3) color: vec4<f32>, @location(4) light: vec4<u32>,
    @location(5) normal: vec4<f32>) -> RayEntityOut {
    let lit = entity_vertex(position, uv, overlay, color, light, normal);
    let l = vec2(max(f32(light.y), dynamic_block_light(position)), f32(light.x) * rays.tone.x);
    let shade = textureSampleLevel(lightmap, lightmap_sampler,
        clamp(l / 256.0 + 0.5 / 16.0, vec2(0.5 / 16.0), vec2(15.5 / 16.0)), 0.0).rgb;
    let unlit = overlay == 2u || overlay == 4u;
    var out: RayEntityOut;
    out.clip = lit.clip;
    out.uv = lit.uv;
    out.color = lit.color;
    out.back_color = lit.back_color;
    out.overlay_color = lit.overlay_color;
    out.light_color = lit.light_color;
    out.shade = select(shade, vec3(1.0), unlit);
    out.pos = position;
    out.spherical = lit.spherical;
    out.cylindrical = lit.cylindrical;
    return out;
}
@fragment fn fs_entity_rays(in: RayEntityOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var color = textureSample(atlas, atlas_sampler, in.uv) * select(in.back_color, in.color, front);
    if color.a < 0.1 { discard; }
    color = vec4(mix(in.overlay_color.rgb, color.rgb, in.overlay_color.a), color.a);
    var light = in.light_color.rgb;
    if any(light - in.shade >= vec3(0.002)) {
        // Towards the light rather than off the surface: entity_light already shades the sides.
        light = mix(light, in.shade, ray_shadow(in.pos, rays.light.xyz, false));
    }
    color = vec4(color.rgb * light, color.a);
    let f = max(linear_fog(in.spherical, globals.fog.x, globals.fog.y),
                linear_fog(in.cylindrical, globals.fog.z, globals.fog.w));
    return vec4(mix(color.rgb, globals.fog_color.rgb, f * globals.fog_color.a), color.a);
}
