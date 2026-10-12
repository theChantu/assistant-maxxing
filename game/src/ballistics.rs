use bevy::prelude::Vec2;

/// Swept point against an expanded box. The fraction and outward normal identify
/// the first surface, including shots that cross an entire obstacle in one tick.
pub(crate) fn box_impact(
    start: Vec2,
    movement: Vec2,
    center: Vec2,
    half: Vec2,
) -> Option<(f32, Vec2)> {
    let minimum = center - half;
    let maximum = center + half;
    let mut enter = 0.0_f32;
    let mut exit = 1.0_f32;
    let mut normal = -movement.normalize_or_zero();
    for axis in 0..2 {
        if movement[axis].abs() < 0.00001 {
            if start[axis] < minimum[axis] || start[axis] > maximum[axis] {
                return None;
            }
            continue;
        }
        let a = (minimum[axis] - start[axis]) / movement[axis];
        let b = (maximum[axis] - start[axis]) / movement[axis];
        let near = a.min(b);
        if near >= enter {
            enter = near;
            normal = Vec2::ZERO;
            normal[axis] = -movement[axis].signum();
        }
        exit = exit.min(a.max(b));
        if enter > exit {
            return None;
        }
    }
    (exit >= 0.0 && enter <= 1.0).then_some((enter, normal))
}

pub(crate) fn reflect(velocity: Vec2, normal: Vec2) -> Vec2 {
    velocity - 2.0 * velocity.dot(normal) * normal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_shots_hit_the_near_face_and_reflect_without_gaining_speed() {
        let velocity = Vec2::new(1000.0, 100.0);
        let (fraction, normal) = box_impact(
            Vec2::new(-100.0, 0.0),
            velocity,
            Vec2::ZERO,
            Vec2::splat(20.0),
        )
        .unwrap();
        assert!((fraction - 0.08).abs() < 0.00001);
        assert_eq!(normal, -Vec2::X);
        assert_eq!(reflect(velocity, normal), Vec2::new(-1000.0, 100.0));
    }

    #[test]
    fn parallel_misses_and_boxes_behind_the_shot_do_not_collide() {
        assert!(
            box_impact(
                Vec2::new(-100.0, 30.0),
                Vec2::new(200.0, 0.0),
                Vec2::ZERO,
                Vec2::splat(20.0)
            )
            .is_none()
        );
        assert!(
            box_impact(
                Vec2::new(100.0, 0.0),
                Vec2::X * 200.0,
                Vec2::ZERO,
                Vec2::splat(20.0)
            )
            .is_none()
        );
    }
}
