use std::collections::BTreeMap;

use bevy::{
    asset::{embedded_asset, load_embedded_asset, load_internal_asset, uuid_handle},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::{Shader, ShaderRef},
    sprite_render::{AlphaMode2d, Material2d, Material2dPlugin},
};

use crate::item::ItemKind;

const ITEM_EFFECT_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("3a91f47b-d7f9-4f8d-a11d-3fc4f76ca9e2");

pub(crate) struct ItemVisualPlugin;

impl Plugin for ItemVisualPlugin {
    fn build(&self, app: &mut App) {
        load_internal_asset!(
            app,
            ITEM_EFFECT_SHADER_HANDLE,
            "item_effect.wgsl",
            Shader::from_wgsl
        );
        embedded_asset!(app, "src", "item_art/spiked_drink_a_chunky.png");
        embedded_asset!(app, "src", "item_art/spiked_drink_b_grimy.png");
        embedded_asset!(app, "src", "item_art/spiked_drink_c_detailed.png");
        app.add_plugins(Material2dPlugin::<ItemEffectMaterial>::default())
            .add_systems(Startup, initialize_item_visuals)
            .add_systems(Update, animate_item_visuals);
    }
}

#[derive(Clone, Copy, Debug, ShaderType)]
struct ItemEffectUniform {
    base_color: Vec4,
    accent_color: Vec4,
    parameters: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub(crate) struct ItemEffectMaterial {
    #[uniform(0)]
    uniform: ItemEffectUniform,
    #[texture(1)]
    #[sampler(2)]
    texture: Option<Handle<Image>>,
}

impl Material2d for ItemEffectMaterial {
    fn fragment_shader() -> ShaderRef {
        ITEM_EFFECT_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ItemVisualProfile {
    pub(crate) fallback_color: Color,
    pub(crate) fallback_size: Vec2,
    shader_base_color: Vec4,
    shader_accent_color: Vec4,
    shader_profile: f32,
    shader_speed: f32,
    pub(crate) bob_height: f32,
    pub(crate) bob_speed: f32,
    pub(crate) tilt_radians: f32,
}

impl ItemVisualProfile {
    pub(crate) const fn for_kind(kind: ItemKind) -> Self {
        match kind {
            ItemKind::UsedTampon => Self {
                fallback_color: Color::srgb(0.78, 0.72, 0.67),
                fallback_size: Vec2::new(14.0, 34.0),
                shader_base_color: Vec4::new(0.78, 0.7, 0.63, 1.0),
                shader_accent_color: Vec4::new(0.62, 0.025, 0.07, 1.0),
                shader_profile: 0.0,
                shader_speed: 0.75,
                bob_height: 2.4,
                bob_speed: 1.7,
                tilt_radians: 0.045,
            },
            ItemKind::SpikedDrink => Self {
                fallback_color: Color::srgb(0.72, 0.86, 0.95),
                fallback_size: Vec2::new(24.0, 34.0),
                shader_base_color: Vec4::new(0.34, 0.74, 0.92, 1.0),
                shader_accent_color: Vec4::new(0.72, 0.08, 0.94, 1.0),
                shader_profile: 1.0,
                shader_speed: 1.2,
                bob_height: 3.8,
                bob_speed: 2.15,
                tilt_radians: 0.085,
            },
        }
    }

    fn material(self) -> ItemEffectMaterial {
        ItemEffectMaterial {
            uniform: ItemEffectUniform {
                base_color: self.shader_base_color,
                accent_color: self.shader_accent_color,
                parameters: Vec4::new(self.shader_profile, self.shader_speed, 0.0, 0.0),
            },
            texture: None,
        }
    }
}

impl ItemEffectMaterial {
    fn style_test(texture: Handle<Image>, style: usize) -> Self {
        Self {
            uniform: ItemEffectUniform {
                base_color: Vec4::ONE,
                accent_color: Vec4::ONE,
                parameters: Vec4::new(2.0, 1.0, style as f32, 0.0),
            },
            texture: Some(texture),
        }
    }
}

#[derive(Resource)]
pub(crate) struct ItemVisualLibrary {
    mesh: Handle<Mesh>,
    materials: BTreeMap<ItemKind, Handle<ItemEffectMaterial>>,
    style_test_mesh: Handle<Mesh>,
    style_test_materials: Vec<Handle<ItemEffectMaterial>>,
}

impl ItemVisualLibrary {
    pub(crate) fn mesh(&self) -> Mesh2d {
        Mesh2d(self.mesh.clone())
    }

    pub(crate) fn material(&self, kind: ItemKind) -> MeshMaterial2d<ItemEffectMaterial> {
        MeshMaterial2d(
            self.materials
                .get(&kind)
                .expect("every item kind has a visual material")
                .clone(),
        )
    }

    pub(crate) fn style_test_mesh(&self) -> Mesh2d {
        Mesh2d(self.style_test_mesh.clone())
    }

    pub(crate) fn style_test_material(&self, style: usize) -> MeshMaterial2d<ItemEffectMaterial> {
        MeshMaterial2d(
            self.style_test_materials
                .get(style)
                .expect("style test material exists")
                .clone(),
        )
    }
}

#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub(crate) struct ItemVisualMotion {
    base_position: Vec2,
    phase: f32,
    bob_height: f32,
    bob_speed: f32,
    tilt_radians: f32,
}

impl ItemVisualMotion {
    pub(crate) fn new(kind: ItemKind, base_position: Vec2) -> Self {
        let profile = ItemVisualProfile::for_kind(kind);
        Self {
            base_position,
            phase: deterministic_visual_phase(kind, base_position),
            bob_height: profile.bob_height,
            bob_speed: profile.bob_speed,
            tilt_radians: profile.tilt_radians,
        }
    }
}

fn initialize_item_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ItemEffectMaterial>>,
    asset_server: Res<AssetServer>,
) {
    let mesh = meshes.add(Rectangle::new(44.0, 64.0));
    let item_materials = [ItemKind::UsedTampon, ItemKind::SpikedDrink]
        .into_iter()
        .map(|kind| {
            (
                kind,
                materials.add(ItemVisualProfile::for_kind(kind).material()),
            )
        })
        .collect();
    let style_test_mesh = meshes.add(Rectangle::new(96.0, 128.0));
    let style_test_materials = [
        load_embedded_asset!(asset_server.as_ref(), "item_art/spiked_drink_a_chunky.png"),
        load_embedded_asset!(asset_server.as_ref(), "item_art/spiked_drink_b_grimy.png"),
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/spiked_drink_c_detailed.png"
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(style, texture)| materials.add(ItemEffectMaterial::style_test(texture, style)))
    .collect();
    commands.insert_resource(ItemVisualLibrary {
        mesh,
        materials: item_materials,
        style_test_mesh,
        style_test_materials,
    });
}

fn animate_item_visuals(time: Res<Time>, mut visuals: Query<(&ItemVisualMotion, &mut Transform)>) {
    let elapsed = time.elapsed_secs();
    for (motion, mut transform) in &mut visuals {
        let wave = elapsed * motion.bob_speed + motion.phase;
        transform.translation.x = motion.base_position.x;
        transform.translation.y = motion.base_position.y + wave.sin() * motion.bob_height;
        transform.rotation = Quat::from_rotation_z((wave * 0.73).sin() * motion.tilt_radians);
        let scale = 1.0 + (wave * 0.51).cos() * 0.025;
        transform.scale = Vec3::splat(scale);
    }
}

fn deterministic_visual_phase(kind: ItemKind, position: Vec2) -> f32 {
    let kind_seed = match kind {
        ItemKind::UsedTampon => 0.37,
        ItemKind::SpikedDrink => 2.11,
    };
    let position_seed = position.x.mul_add(0.017, position.y * 0.031);
    (kind_seed + position_seed).rem_euclid(std::f32::consts::TAU)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_has_a_distinct_bounded_visual_profile() {
        let tampon = ItemVisualProfile::for_kind(ItemKind::UsedTampon);
        let drink = ItemVisualProfile::for_kind(ItemKind::SpikedDrink);

        assert_ne!(tampon.shader_profile, drink.shader_profile);
        for profile in [tampon, drink] {
            assert!(profile.fallback_size.min_element() > 0.0);
            assert!(profile.bob_height > 0.0 && profile.bob_height <= 8.0);
            assert!(profile.bob_speed > 0.0 && profile.bob_speed <= 4.0);
            assert!(profile.tilt_radians >= 0.0 && profile.tilt_radians <= 0.2);
        }
    }

    #[test]
    fn per_instance_phase_is_deterministic_and_varies_by_item_and_position() {
        let position = Vec2::new(12.0, -40.0);
        let phase = deterministic_visual_phase(ItemKind::UsedTampon, position);

        assert_eq!(
            phase,
            deterministic_visual_phase(ItemKind::UsedTampon, position)
        );
        assert_ne!(
            phase,
            deterministic_visual_phase(ItemKind::SpikedDrink, position)
        );
        assert_ne!(
            phase,
            deterministic_visual_phase(ItemKind::UsedTampon, position + Vec2::X)
        );
    }
}
