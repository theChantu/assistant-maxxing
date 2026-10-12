use bevy::prelude::*;

// A 20 x 40 pixel stone monument. Coordinates are top-left canvas pixels;
// every cluster is drawn at an integer scale, including its full collision plinth.
const CANVAS: Vec2 = Vec2::new(20.0, 40.0);
const CLUSTERS: &[(u8, u8, u8, u8, usize)] = &[
    (0, 0, 20, 40, 0),
    (1, 1, 18, 38, 1),
    (2, 2, 16, 1, 2),
    (18, 2, 1, 36, 0),
    (3, 35, 14, 3, 0),
    (2, 34, 16, 2, 3),
    (3, 34, 13, 1, 5),
    // Shaft and stepped cap silhouette.
    (6, 7, 8, 25, 0),
    (5, 5, 10, 6, 0),
    (7, 3, 6, 2, 0),
    (7, 11, 6, 21, 3),
    (7, 12, 2, 18, 4),
    (7, 13, 1, 14, 5),
    (12, 12, 1, 18, 2),
    (6, 6, 8, 4, 4),
    (8, 4, 4, 2, 4),
    (7, 6, 3, 2, 5),
    (10, 5, 1, 3, 3),
    (6, 10, 8, 1, 2),
    // Paired stone lobes and an unambiguously sculpted central seam.
    (3, 28, 6, 6, 0),
    (11, 28, 6, 6, 0),
    (2, 29, 8, 4, 0),
    (10, 29, 8, 4, 0),
    (3, 29, 6, 4, 3),
    (11, 29, 6, 4, 3),
    (4, 29, 3, 2, 4),
    (12, 29, 3, 2, 4),
    // A few chips, not texture noise.
    (10, 19, 2, 1, 2),
    (11, 20, 1, 2, 2),
    (2, 24, 1, 3, 0),
];

const PALETTE: [Color; 6] = [
    Color::srgb(0.13, 0.12, 0.18),
    Color::srgb(0.23, 0.22, 0.29),
    Color::srgb(0.34, 0.29, 0.37),
    Color::srgb(0.52, 0.40, 0.47),
    Color::srgb(0.70, 0.56, 0.59),
    Color::srgb(0.85, 0.73, 0.70),
];

pub(crate) fn spawn_pillar(commands: &mut Commands, owner: Entity, size: Vec2) {
    let scale = (size / CANVAS).min_element().floor().max(1.0);
    commands.entity(owner).with_children(|parent| {
        for (layer, &(x, y, width, height, color)) in CLUSTERS.iter().enumerate() {
            let cluster_size = Vec2::new(f32::from(width), f32::from(height));
            let canvas_center = Vec2::new(f32::from(x), f32::from(y)) + cluster_size * 0.5;
            let offset = (canvas_center - CANVAS * 0.5) * Vec2::new(1.0, -1.0) * scale;
            parent.spawn((
                Sprite::from_color(PALETTE[color], cluster_size * scale),
                Transform::from_xyz(offset.x, offset.y, 0.001 * (layer + 1) as f32),
            ));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stone_clusters_fit_fixed_canvas_and_palette() {
        assert!(CLUSTERS.len() <= 32);
        for &(x, y, width, height, color) in CLUSTERS {
            assert!(width > 0 && height > 0);
            assert!(u16::from(x) + u16::from(width) <= CANVAS.x as u16);
            assert!(u16::from(y) + u16::from(height) <= CANVAS.y as u16);
            assert!(color < PALETTE.len());
        }
    }
}
