//! Which sections a shader pack's shadow map needs: those whose shadow can
//! fall into the camera's view.
//!
//! A section casts into the view when it, moved away from the light, crosses
//! the camera's frustum: when it is in the volume the frustum covers on its
//! way to the light. That volume's planes are the frustum's own that the
//! light is inside of, and one along the light through each edge between such
//! a plane and one the light is outside of.

use glam::{Vec3, Vec4};

/// Blocks a section reaches past its box: packs sway plants and water in the
/// shadow map, and blur what they read from it.
const MARGIN: f32 = 4.0;

pub(super) struct Casters {
    planes: Vec<Vec4>,
    /// Sections within this many blocks of the camera, on every axis, count
    /// wherever it looks.
    near: f32,
}

impl Casters {
    /// `view`: the camera's planes, facing in, of length 1. `to_light`: of length 1.
    pub fn new(view: &[Vec4; 6], to_light: Vec3, near: f32) -> Self {
        let along = |p: &Vec4| p.truncate().dot(to_light);
        let (kept, left): (Vec<Vec4>, Vec<Vec4>) = view.iter().partition(|p| along(p) >= 0.0);
        let mut planes = kept.clone();
        for a in &kept {
            for b in &left {
                // Both hold in the frustum, so any sum of them does; in this
                // one the light's direction cancels out. Planes without a
                // common edge give one that holds as well, and culls nothing more.
                let p = *a * -along(b) + *b * along(a);
                let length = p.truncate().length();
                if length > 1e-4 {
                    planes.push(p / length);
                }
            }
        }
        Self { planes, near }
    }

    /// Whether the camera-relative box `min..max` may cast into the view.
    pub fn reaches(&self, min: Vec3, max: Vec3) -> bool {
        let near = min.cmple(Vec3::splat(self.near)) & max.cmpge(Vec3::splat(-self.near));
        if self.near > 0.0 && near.all() {
            return true;
        }
        let (center, half) = ((min + max) * 0.5, (max - min) * 0.5);
        self.planes.iter().all(|p| {
            let n = p.truncate();
            n.dot(center) + p.w + n.abs().dot(half) + MARGIN >= 0.0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{frustum, world_projection};

    fn view(yaw: f32, pitch: f32) -> [Vec4; 6] {
        frustum(world_projection(70.0, 16.0 / 9.0, 192.0) * crate::camera::view_matrix(yaw, pitch))
    }

    /// Every box that a ray from a point in view to the light passes through is kept.
    #[test]
    fn no_shadow_in_view_is_lost() {
        let mut random = 1u32;
        let mut next = || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 8) as f32 / 16_777_216.0
        };
        let mut culled = 0;
        for _ in 0..200 {
            let planes = view(next() * 360.0, next() * 180.0 - 90.0);
            let light = Vec3::new(next() - 0.5, next() * 0.5, next() - 0.5).normalize();
            let casters = Casters::new(&planes, light, 0.0);
            for _ in 0..200 {
                let mut point = || Vec3::new(next(), next(), next()) * 384.0 - 192.0;
                let (seen, other) = (point(), point());
                culled += usize::from(!casters.reaches(other, other + Vec3::splat(16.0)));
                if planes.iter().all(|p| p.truncate().dot(seen) + p.w >= 0.0) {
                    let min = seen + light * (next() * 300.0) - Vec3::splat(next() * 16.0);
                    assert!(casters.reaches(min, min + Vec3::splat(16.0)));
                }
            }
        }
        assert!(culled > 10_000, "{culled} of 40000 boxes culled");
    }

    #[test]
    fn sections_behind_the_camera_go_unless_the_pack_wants_them() {
        // Looking south (+z) at noon.
        let (planes, up) = (view(0.0, 0.0), Vec3::Y);
        let at = |z: f32, near| {
            let min = Vec3::new(-8.0, 0.0, z);
            Casters::new(&planes, up, near).reaches(min, min + Vec3::splat(16.0))
        };
        assert!(at(40.0, 0.0) && !at(-60.0, 0.0));
        assert!(at(-60.0, 64.0) && !at(-90.0, 64.0));
    }

    #[test]
    fn a_tree_above_the_view_still_casts_into_it() {
        // Straight down, the sun low in the east: the caster is out of view.
        let planes = view(0.0, 90.0);
        let light = Vec3::new(1.0, 0.4, 0.0).normalize();
        let min = Vec3::new(90.0, -20.0, -8.0);
        let max = min + Vec3::splat(16.0);
        assert!(planes.iter().any(|p| p.truncate().dot(max) + p.w < 0.0));
        assert!(Casters::new(&planes, light, 0.0).reaches(min, max));
    }
}
