//! The pack's uniform block for a frame: one copy for the camera's passes,
//! one for the shadow map (the light's matrices as the camera's) and one for
//! the hand (its own projection). The maths is `horizon_glsl_pack::frame_math`.

use glam::Mat4;
use horizon_glsl_pack::frame_math::{self, EyeBrightnessSmooth, FrameClock, PreviousFrame};
use horizon_glsl_pack::{PackPlan, PackUniforms};

/// What the uniforms remember between frames.
pub(crate) struct History {
    clock: FrameClock,
    previous: PreviousFrame,
    eye: EyeBrightnessSmooth,
    wetness: Option<f32>,
    /// The terrain sprites' and the shared atlas's sizes (`atlasSize`).
    pub atlas: [[i32; 2]; 2],
    /// `centerDepthSmooth` so far.
    center_depth: Option<f32>,
    start: web_time::Instant,
}

impl Default for History {
    fn default() -> Self {
        Self {
            clock: FrameClock::default(),
            previous: PreviousFrame::default(),
            eye: EyeBrightnessSmooth::default(),
            wetness: None,
            center_depth: None,
            atlas: [[0; 2]; 2],
            start: web_time::Instant::now(),
        }
    }
}

/// What the uniforms read besides the frame (worked out in `draw_frame`).
pub(crate) struct PackUniformInputs<'a> {
    pub state: &'a crate::gfx::PackFrame,
    /// Horizon's clip matrix (projection × bob × view), camera-relative.
    pub view_proj: Mat4,
    /// The hand's (projection × bob × view).
    pub hand_view_proj: Mat4,
    pub size: [u32; 2],
    /// The brightness option, 0..1 (`screenBrightness`).
    pub gamma: f32,
    pub fog_color: [f32; 4],
    /// Environmental start/end, render-distance start/end (`Globals::fog`).
    pub fog: [f32; 4],
}

/// The three copies of a frame's block.
pub(crate) struct FrameUniforms {
    pub main: PackUniforms,
    pub shadow: PackUniforms,
    pub hand: PackUniforms,
}

/// GL clip space from Horizon's: reversed-Z 0..1 depth to GL's -1..1 with
/// 1 - d (`horizon_glsl_pack`'s `hz_to_gl`); y as GL has it, so packs see
/// GL's own projection (a positive `[1][1]`). The host negates clip y on
/// output instead: pack targets are stored bottom row first, as in GL.
pub(crate) fn gl_clip() -> Mat4 {
    Mat4::from_cols(
        glam::Vec4::new(1.0, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, 1.0, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, -2.0, 0.0),
        glam::Vec4::new(0.0, 0.0, 1.0, 1.0),
    )
}

/// The hand's depth squeezed as `MC_HAND_DEPTH` (0.125) does to GL's clip z:
/// in reversed Z, d' = 0.4375 + 0.125 d, so the hand reads as GL depth
/// 0.4375..0.5625, nearer than any world surface.
fn hand_depth() -> Mat4 {
    Mat4::from_cols(
        glam::Vec4::new(1.0, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, 1.0, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, 0.125, 0.0),
        glam::Vec4::new(0.0, 0.0, 0.4375, 1.0),
    )
}

fn m4(m: Mat4) -> [[f32; 4]; 4] {
    m.to_cols_array_2d()
}

fn glam4(m: [[f32; 4]; 4]) -> Mat4 {
    Mat4::from_cols_array_2d(&m)
}

/// `gbufferModelView` and `gbufferProjection` from Horizon's clip matrix
/// (projection × bob × view). The view bob and hurt tilt go in the model-view,
/// after the camera's rotation, as OptiFine and Iris have them
/// (`gbufferModelViewInverse[3]` is the way from the head to the bobbing
/// camera), so the projection is a plain perspective matrix. Vanilla keeps the
/// bob in the projection; packs that shortcut the inverse projection (only its
/// diagonal, or no perspective divide) then read a view direction that swings
/// with every step: a sky that pulses while the player walks.
fn camera_matrices(view_proj: Mat4, bob: Mat4, yaw: f32, pitch: f32) -> (Mat4, Mat4) {
    let model_view = bob * crate::camera::view_matrix(yaw, pitch);
    (model_view, gl_clip() * view_proj * model_view.inverse())
}

impl PackUniformInputs<'_> {
    pub fn uniforms(
        &self,
        frame: &crate::gfx::Frame,
        plan: &PackPlan,
        history: &mut History,
    ) -> FrameUniforms {
        let s = self.state;
        let (model_view, projection) =
            camera_matrices(self.view_proj, frame.bob, frame.yaw, frame.pitch);
        let celestial = frame_math::celestial(
            frame.sky.sun_angle,
            frame.sky.moon_angle,
            plan.shadow.sun_path_rotation,
            &m4(model_view),
        );
        let camera = frame.camera.to_array();
        let shadow = frame_math::shadow_camera(camera, celestial.shadow_angle, &plan.shadow);
        let times = history
            .clock
            .advance(history.start.elapsed().as_millis() as u64);
        let dt = times.frame_time;
        let previous = history
            .previous
            .advance(camera, m4(model_view), m4(projection));
        let wetness = match history.wetness {
            Some(w) => frame_math::wetness_step(w, s.rain_strength, dt, plan),
            None => s.rain_strength,
        };
        history.wetness = Some(wetness);
        let eye_smooth = history
            .eye
            .update(s.eye_brightness, dt, plan.eye_brightness_half_life);
        // The view-axis distance as the pack's projection's depth (0..1), smoothed
        // with centerDepthHalflife's default (1, i.e. 0.1 s).
        let center = if s.center_distance.is_finite() {
            let clip = projection * glam::Vec4::new(0.0, 0.0, -s.center_distance, 1.0);
            (clip.z / clip.w * 0.5 + 0.5).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let center_depth = match history.center_depth {
            Some(c) => frame_math::smooth(c, center, dt, frame_math::half_life_seconds(1.0)),
            None => center,
        };
        history.center_depth = Some(center_depth);
        let [w, h] = self.size;
        let split = |p: [f32; 3]| {
            let int = p.map(|c| c.floor());
            (
                int.map(|c| c as i32),
                [p[0] - int[0], p[1] - int[1], p[2] - int[2]],
            )
        };
        let (camera_int, camera_fract) = split(previous.camera_position);
        let (previous_int, previous_fract) = split(previous.previous_camera_position);
        // Where the player looks, in world space (vanilla's view vector).
        let (yaw, pitch) = (frame.yaw.to_radians(), frame.pitch.to_radians());
        let look = [
            -yaw.sin() * pitch.cos(),
            -pitch.sin(),
            yaw.cos() * pitch.cos(),
        ];
        let main = PackUniforms {
            camera_position_int: camera_int,
            camera_position_fract: camera_fract,
            previous_camera_position_int: previous_int,
            previous_camera_position_fract: previous_fract,
            // The camera is the eye in first person.
            eye_position: previous.camera_position,
            relative_eye_position: [0.0; 3],
            player_look_vector: look,
            player_body_vector: [-yaw.sin(), 0.0, yaw.cos()],
            biome: s.biome,
            biome_category: s.biome_category,
            biome_precipitation: s.biome_precipitation,
            temperature: s.temperature,
            rainfall: s.rainfall,
            thunder_strength: s.thunder_strength,
            current_player_health: s.health[0],
            max_player_health: s.health[1],
            current_player_hunger: s.hunger[0],
            max_player_hunger: s.hunger[1],
            current_player_air: s.air[0],
            max_player_air: s.air[1],
            player_mood: s.mood,
            // TODO(packs): Iris's mood that holds at 1; the plain mood for now.
            constant_mood: s.mood,
            is_spectator: i32::from(s.spectator),
            is_sneaking: i32::from(s.sneaking),
            is_sprinting: i32::from(s.sprinting),
            is_hurt: i32::from(s.hurt),
            is_invisible: i32::from(s.invisible),
            is_burning: i32::from(s.burning),
            is_on_ground: i32::from(s.on_ground),
            lightning_bolt_position: s.lightning,
            darkness_factor: s.darkness[0],
            darkness_light_factor: s.darkness[1],
            center_depth_smooth: center_depth,
            // TODO(packs): cloudTime (undocumented), the Distant Horizons
            // planes: 0.
            hz_view_proj: m4(self.view_proj),
            gbuffer_model_view: m4(model_view),
            gbuffer_model_view_inverse: m4(model_view.inverse()),
            gbuffer_projection: m4(projection),
            gbuffer_projection_inverse: m4(projection.inverse()),
            gbuffer_previous_model_view: previous.previous_model_view,
            gbuffer_previous_projection: previous.previous_projection,
            shadow_model_view: shadow.model_view,
            shadow_model_view_inverse: shadow.model_view_inverse,
            shadow_projection: shadow.projection,
            shadow_projection_inverse: shadow.projection_inverse,
            model_view_matrix: m4(model_view),
            projection_matrix: m4(projection),
            camera_position: previous.camera_position,
            previous_camera_position: previous.previous_camera_position,
            eye_altitude: previous.eye_altitude,
            sun_position: celestial.sun_position,
            moon_position: celestial.moon_position,
            shadow_light_position: celestial.shadow_light_position,
            up_position: celestial.up_position,
            fog_color: [self.fog_color[0], self.fog_color[1], self.fog_color[2]],
            sky_color: frame.sky.sky_color,
            entity_color: [0.0; 4],
            eye_brightness: s.eye_brightness,
            eye_brightness_smooth: eye_smooth,
            fog_start: pack_fog(self.fog)[0],
            fog_end: pack_fog(self.fog)[1],
            near: 0.05,
            far: frame.distance,
            rain_strength: s.rain_strength.clamp(0.0, 1.0),
            wetness,
            screen_brightness: self.gamma,
            frame_time: dt,
            frame_time_counter: times.frame_time_counter,
            frame_counter: times.frame_counter,
            view_width: w as f32,
            view_height: h as f32,
            aspect_ratio: w as f32 / h.max(1) as f32,
            sun_angle: celestial.sun_angle,
            shadow_angle: celestial.shadow_angle,
            night_vision: s.night_vision,
            blindness: s.blindness,
            is_eye_in_water: s.eye_in_fluid,
            world_time: s.world_time,
            world_day: s.world_day,
            moon_phase: s.moon_phase,
            // Cylindrical fog, as vanilla's terrain fog.
            fog_shape: 1,
            // GL_LINEAR.
            fog_mode: 9729,
            held_block_light_value: s.held_light[0],
            held_block_light_value2: s.held_light[1],
            held_item_id: -1,
            held_item_id2: -1,
            entity_id: -1,
            block_entity_id: -1,
            hide_gui: i32::from(s.hide_gui),
            // Terrain samples sprite arrays with sprite-local UVs: its
            // "atlas" is one sprite; entities sample the shared atlas.
            atlas_size: history.atlas[0],
            gtexture_size: history.atlas[0],
            entity_atlas_size: history.atlas[1],
            ..Default::default()
        };
        // The light's matrices as the camera's; Horizon's clip matrix is the
        // one that gives GL's after `gl_clip`.
        let mut light = main;
        let (light_view, light_projection) = (glam4(shadow.model_view), glam4(shadow.projection));
        light.hz_view_proj = m4(gl_clip().inverse() * light_projection * light_view);
        light.gbuffer_model_view = shadow.model_view;
        light.gbuffer_model_view_inverse = shadow.model_view_inverse;
        light.gbuffer_projection = shadow.projection;
        light.gbuffer_projection_inverse = shadow.projection_inverse;
        light.model_view_matrix = shadow.model_view;
        light.projection_matrix = shadow.projection;
        // The hand: its own projection, depth squeezed in front of the world.
        let mut hand = main;
        let hand_clip = hand_depth() * self.hand_view_proj;
        hand.hz_view_proj = m4(hand_clip);
        hand.projection_matrix = m4(gl_clip() * hand_clip * model_view.inverse());
        FrameUniforms {
            main,
            shadow: light,
            hand,
        }
    }
}

/// The shadow map's clip matrix in Horizon's conventions (camera-relative,
/// reversed Z), the same the shadow pass draws with.
pub(super) fn shadow_clip(frame: &crate::gfx::Frame, plan: &PackPlan) -> Mat4 {
    let model_view = crate::camera::view_matrix(frame.yaw, frame.pitch);
    let celestial = frame_math::celestial(
        frame.sky.sun_angle,
        frame.sky.moon_angle,
        plan.shadow.sun_path_rotation,
        &m4(model_view),
    );
    let shadow = frame_math::shadow_camera(
        frame.camera.to_array(),
        celestial.shadow_angle,
        &plan.shadow,
    );
    gl_clip().inverse() * glam4(shadow.projection) * glam4(shadow.model_view)
}

/// A pack's `fogStart` and `fogEnd` (and `gl_Fog`'s start and end) from the
/// frame's environmental and render-distance fog: the environmental pair alone,
/// as Iris passes it. Packs add their own render-distance fog from `far`.
fn pack_fog(fog: [f32; 4]) -> [f32; 2] {
    [fog[0], fog[1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pack_gets_the_environmental_fog_without_the_render_distance_fog() {
        // A clear overworld day at 4 chunks: the two fogs differ widely.
        assert_eq!(pack_fog([0.0, 1024.0, 57.6, 64.0]), [0.0, 1024.0]);
        // Under water at 12 chunks: the environmental fog ends first.
        assert_eq!(pack_fog([-8.0, 96.0, 172.8, 192.0]), [-8.0, 96.0]);
    }

    #[test]
    fn the_view_bob_is_in_the_model_view_and_the_projection_stays_plain() {
        let perspective = Mat4::perspective_rh(70f32.to_radians(), 16.0 / 9.0, 0.05, 512.0);
        // A step's bob: a roll, a pitch and a shift of the eye.
        let bob = Mat4::from_translation(glam::Vec3::new(0.05, -0.1, 0.0))
            * Mat4::from_rotation_z(0.03)
            * Mat4::from_rotation_x(0.05);
        let (yaw, pitch) = (37.0, -12.0);
        let view = crate::camera::view_matrix(yaw, pitch);
        let view_proj = perspective * bob * view;
        let (model_view, projection) = camera_matrices(view_proj, bob, yaw, pitch);
        // The product draws the same picture.
        let product = projection * model_view;
        let expected = gl_clip() * view_proj;
        for (a, b) in product.to_cols_array().iter().zip(expected.to_cols_array()) {
            assert!((a - b).abs() < 1e-4, "{product:?} != {expected:?}");
        }
        // The projection has no rotation and no shift left: the same as with no bob.
        let (_, still) = camera_matrices(perspective * view, Mat4::IDENTITY, yaw, pitch);
        for (a, b) in projection.to_cols_array().iter().zip(still.to_cols_array()) {
            assert!((a - b).abs() < 1e-4, "{projection:?} != {still:?}");
        }
        // The eye's shift is the model-view's translation (gbufferModelViewInverse[3]).
        let shift = model_view.inverse().w_axis.truncate();
        assert!(shift.length() > 0.05, "{shift:?}");
        // A pixel's view direction from the inverse projection, without the
        // divide (as packs take it), does not move with the bob.
        let inverse = projection.inverse();
        let direction = |m: Mat4| {
            (m * glam::Vec4::new(0.3, 0.6, -1.0, 1.0))
                .truncate()
                .normalize()
        };
        assert!((direction(inverse) - direction(still.inverse())).length() < 1e-4);
    }
}
