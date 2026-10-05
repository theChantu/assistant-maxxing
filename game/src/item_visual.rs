use bevy::{
    asset::{embedded_asset, load_embedded_asset, load_internal_asset, uuid_handle},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::{Shader, ShaderRef},
    sprite_render::{AlphaMode2d, Material2d, Material2dPlugin},
    window::PrimaryWindow,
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
        embedded_asset!(app, "src", "item_art/spiked_drink_glass_back.png");
        embedded_asset!(app, "src", "item_art/spiked_drink_liquid.png");
        embedded_asset!(app, "src", "item_art/spiked_drink_glass_front.png");
        embedded_asset!(app, "src", "item_art/used_tampon_body.png");
        embedded_asset!(app, "src", "item_art/used_tampon_stain.png");
        embedded_asset!(app, "src", "item_art/used_tampon_mold.png");
        embedded_asset!(app, "src", "item_art/used_tampon_string.png");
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
    pub(crate) bob_height: f32,
    pub(crate) bob_speed: f32,
    pub(crate) tilt_radians: f32,
    interaction_size: Vec2,
}

impl ItemVisualProfile {
    pub(crate) const fn for_kind(kind: ItemKind) -> Self {
        match kind {
            ItemKind::UsedTampon => Self {
                fallback_color: Color::srgb(0.78, 0.72, 0.67),
                fallback_size: Vec2::new(14.0, 34.0),
                bob_height: 2.4,
                bob_speed: 1.7,
                tilt_radians: 0.045,
                interaction_size: Vec2::new(44.0, 64.0),
            },
            ItemKind::SpikedDrink => Self {
                fallback_color: Color::srgb(0.58, 0.18, 0.72),
                fallback_size: Vec2::new(22.0, 24.0),
                bob_height: 3.8,
                bob_speed: 2.15,
                tilt_radians: 0.085,
                interaction_size: Vec2::new(52.0, 70.0),
            },
        }
    }
}

impl ItemEffectMaterial {
    fn textured(texture: Handle<Image>, style: usize) -> Self {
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
    spiked_drink_textures: Vec<Handle<Image>>,
    spiked_drink_materials: Vec<Handle<ItemEffectMaterial>>,
    used_tampon_textures: Vec<Handle<Image>>,
}

impl ItemVisualLibrary {
    pub(crate) fn mesh(&self) -> Mesh2d {
        Mesh2d(self.mesh.clone())
    }

    pub(crate) fn spiked_drink_material(
        &self,
        layer: SpikedDrinkVisualLayer,
    ) -> MeshMaterial2d<ItemEffectMaterial> {
        MeshMaterial2d(
            self.spiked_drink_materials
                .get(layer.index())
                .expect("every Spiked Drink layer has a material")
                .clone(),
        )
    }

    pub(crate) fn spiked_drink_sprite(&self, layer: SpikedDrinkVisualLayer) -> Sprite {
        let image = self
            .spiked_drink_textures
            .get(layer.index())
            .expect("every Spiked Drink layer has a texture")
            .clone();
        let mut sprite = Sprite::from_image(image);
        sprite.custom_size = Some(Vec2::new(54.0, 72.0));
        sprite
    }

    pub(crate) fn used_tampon_sprite(&self, layer: UsedTamponVisualLayer) -> Sprite {
        let image = self
            .used_tampon_textures
            .get(layer.index())
            .expect("every Used Tampon layer has a texture")
            .clone();
        let mut sprite = Sprite::from_image(image);
        sprite.custom_size = Some(Vec2::new(48.0, 64.0));
        sprite
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpikedDrinkVisualLayer {
    GlassBack,
    Liquid,
    GlassFront,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsedTamponVisualLayer {
    String,
    Body,
    Stain,
    Mold,
}

impl UsedTamponVisualLayer {
    pub(crate) const ALL: [Self; 4] = [Self::String, Self::Body, Self::Stain, Self::Mold];

    const fn index(self) -> usize {
        match self {
            Self::String => 0,
            Self::Body => 1,
            Self::Stain => 2,
            Self::Mold => 3,
        }
    }
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemVisualLayer {
    SpikedDrink(SpikedDrinkVisualLayer),
    UsedTampon(UsedTamponVisualLayer),
}

impl SpikedDrinkVisualLayer {
    pub(crate) const ALL: [Self; 3] = [Self::GlassBack, Self::Liquid, Self::GlassFront];

    const fn index(self) -> usize {
        match self {
            Self::GlassBack => 0,
            Self::Liquid => 1,
            Self::GlassFront => 2,
        }
    }

    const fn shader_style(self) -> usize {
        match self {
            Self::GlassBack => 3,
            Self::Liquid => 4,
            Self::GlassFront => 5,
        }
    }
}

#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub(crate) struct ItemVisualMotion {
    base_position: Vec2,
    phase: f32,
    bob_height: f32,
    bob_speed: f32,
    tilt_radians: f32,
    display_scale: f32,
    interaction_size: Vec2,
    hover_amount: f32,
    hover_time: f32,
}

impl ItemVisualMotion {
    pub(crate) fn new_scaled(kind: ItemKind, base_position: Vec2, display_scale: f32) -> Self {
        let profile = ItemVisualProfile::for_kind(kind);
        Self {
            base_position,
            phase: deterministic_visual_phase(kind, base_position),
            bob_height: profile.bob_height,
            bob_speed: profile.bob_speed,
            tilt_radians: profile.tilt_radians,
            display_scale,
            interaction_size: profile.interaction_size * display_scale,
            hover_amount: 0.0,
            hover_time: 0.0,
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
    let spiked_drink_textures = vec![
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/spiked_drink_glass_back.png"
        ),
        load_embedded_asset!(asset_server.as_ref(), "item_art/spiked_drink_liquid.png"),
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/spiked_drink_glass_front.png"
        ),
    ];
    let spiked_drink_materials = SpikedDrinkVisualLayer::ALL
        .into_iter()
        .zip(spiked_drink_textures.iter().cloned())
        .map(|(layer, texture)| {
            materials.add(ItemEffectMaterial::textured(texture, layer.shader_style()))
        })
        .collect();
    let used_tampon_textures = vec![
        load_embedded_asset!(asset_server.as_ref(), "item_art/used_tampon_string.png"),
        load_embedded_asset!(asset_server.as_ref(), "item_art/used_tampon_body.png"),
        load_embedded_asset!(asset_server.as_ref(), "item_art/used_tampon_stain.png"),
        load_embedded_asset!(asset_server.as_ref(), "item_art/used_tampon_mold.png"),
    ];
    commands.insert_resource(ItemVisualLibrary {
        mesh,
        spiked_drink_textures,
        spiked_drink_materials,
        used_tampon_textures,
    });
}

fn animate_item_visuals(
    time: Res<Time>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera2d>>,
    mut visuals: Query<(&mut ItemVisualMotion, &mut Transform, Option<&Children>)>,
    mut layers: Query<(&ItemVisualLayer, &mut Transform), Without<ItemVisualMotion>>,
) {
    let elapsed = time.elapsed_secs();
    let delta = time.delta_secs();
    let cursor_world = windows
        .single()
        .ok()
        .and_then(Window::cursor_position)
        .and_then(|cursor| {
            let (camera, camera_transform) = cameras.single().ok()?;
            camera.viewport_to_world_2d(camera_transform, cursor).ok()
        });

    for (mut motion, mut transform, children) in &mut visuals {
        let wave = elapsed * motion.bob_speed + motion.phase;
        let normalized_cursor = cursor_world.map_or(Vec2::ZERO, |cursor| {
            ((cursor - motion.base_position) / (motion.interaction_size * 0.5))
                .clamp(Vec2::splat(-1.0), Vec2::ONE)
        });
        let hovered = cursor_world.is_some_and(|cursor| {
            let distance = (cursor - motion.base_position).abs();
            distance.x <= motion.interaction_size.x * 0.5
                && distance.y <= motion.interaction_size.y * 0.5
        });
        let hover_target = if hovered { 1.0 } else { 0.0 };
        motion.hover_amount +=
            (hover_target - motion.hover_amount).clamp(-delta * 6.0, delta * 6.0);
        if hovered {
            motion.hover_time += delta;
        } else {
            motion.hover_time = 0.0;
        }
        let tilt = normalized_cursor * motion.hover_amount;
        transform.translation.x = motion.base_position.x + tilt.x * 1.5;
        transform.translation.y =
            motion.base_position.y + wave.sin() * motion.bob_height + motion.hover_amount * 2.5;
        transform.rotation =
            Quat::from_rotation_z((wave * 0.73).sin() * motion.tilt_radians + tilt.x * 0.12);
        let scale = 1.0 + (wave * 0.51).cos() * 0.025;
        let hover_scale =
            1.0 + motion.hover_amount * (0.035 + (motion.hover_time * 5.0).sin() * 0.008);
        transform.scale = Vec3::new(
            motion.display_scale * scale * hover_scale * (1.0 - tilt.x.abs() * 0.08),
            motion.display_scale * scale * hover_scale * (1.0 - tilt.y.abs() * 0.06),
            motion.display_scale,
        );

        let Some(children) = children else {
            continue;
        };
        for child in children.iter() {
            let Ok((layer, mut layer_transform)) = layers.get_mut(child) else {
                continue;
            };
            animate_item_layer(
                *layer,
                &mut layer_transform,
                tilt,
                motion.hover_amount,
                motion.hover_time,
            );
        }
    }
}

fn animate_item_layer(
    layer: ItemVisualLayer,
    transform: &mut Transform,
    tilt: Vec2,
    hover_amount: f32,
    hover_time: f32,
) {
    match layer {
        ItemVisualLayer::SpikedDrink(layer) => {
            animate_spiked_drink_layer(layer, transform, tilt, hover_amount, hover_time);
        }
        ItemVisualLayer::UsedTampon(layer) => {
            animate_used_tampon_layer(layer, transform, tilt, hover_amount, hover_time);
        }
    }
}

fn animate_spiked_drink_layer(
    layer: SpikedDrinkVisualLayer,
    transform: &mut Transform,
    tilt: Vec2,
    hover_amount: f32,
    hover_time: f32,
) {
    transform.scale = Vec3::ONE;
    transform.rotation = Quat::IDENTITY;
    match layer {
        SpikedDrinkVisualLayer::GlassBack => {
            transform.translation = Vec3::new(-tilt.x * 1.5, -tilt.y, 0.05);
        }
        SpikedDrinkVisualLayer::Liquid => {
            let slosh = (hover_time * 6.0).sin() * hover_amount;
            transform.translation = Vec3::new(
                tilt.x * 2.5 + slosh * 1.4,
                tilt.y * 1.6 + slosh.abs() * 0.45,
                0.1,
            );
            transform.rotation = Quat::from_rotation_z(slosh * 0.035);
            transform.scale = Vec3::new(1.0 + slosh.abs() * 0.025, 1.0 - slosh.abs() * 0.02, 1.0);
        }
        SpikedDrinkVisualLayer::GlassFront => {
            transform.translation = Vec3::new(tilt.x * 4.0, tilt.y * 2.5, 0.15);
        }
    }
}

fn animate_used_tampon_layer(
    layer: UsedTamponVisualLayer,
    transform: &mut Transform,
    tilt: Vec2,
    hover_amount: f32,
    hover_time: f32,
) {
    let squeeze = hover_amount * (0.12 + (hover_time * 4.2).sin() * 0.015);
    transform.rotation = Quat::IDENTITY;
    transform.scale = Vec3::ONE;
    match layer {
        UsedTamponVisualLayer::String => {
            transform.translation = Vec3::new(-tilt.x, -squeeze * 10.0, 0.05);
            transform.scale = Vec3::new(1.0 + squeeze * 0.25, 1.0 - squeeze * 0.35, 1.0);
        }
        UsedTamponVisualLayer::Body => {
            transform.translation = Vec3::new(-tilt.x * 1.2, -squeeze * 2.0, 0.1);
            transform.scale = Vec3::new(1.0 + squeeze * 0.55, 1.0 - squeeze, 1.0);
        }
        UsedTamponVisualLayer::Stain => {
            transform.translation = Vec3::new(tilt.x * 1.5, squeeze * 25.0, 0.15);
            transform.scale = Vec3::new(1.0 + squeeze * 0.9, 1.0 + squeeze * 0.7, 1.0);
        }
        UsedTamponVisualLayer::Mold => {
            transform.translation = Vec3::new(tilt.x * 3.0, tilt.y * 2.0 + squeeze * 4.0, 0.2);
            transform.scale = Vec3::splat(1.0 + squeeze * 0.2);
        }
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

        assert_ne!(tampon.bob_speed, drink.bob_speed);
        for profile in [tampon, drink] {
            assert!(profile.fallback_size.min_element() > 0.0);
            assert!(profile.bob_height > 0.0 && profile.bob_height <= 8.0);
            assert!(profile.bob_speed > 0.0 && profile.bob_speed <= 4.0);
            assert!(profile.tilt_radians >= 0.0 && profile.tilt_radians <= 0.2);
            assert!(profile.interaction_size.min_element() > 0.0);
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

    #[test]
    fn spiked_drink_liquid_only_sloshes_while_hovered() {
        let mut transform = Transform::default();
        animate_spiked_drink_layer(
            SpikedDrinkVisualLayer::Liquid,
            &mut transform,
            Vec2::ZERO,
            0.0,
            1.0,
        );
        assert_eq!(transform.rotation, Quat::IDENTITY);
        assert_eq!(transform.scale, Vec3::ONE);

        animate_spiked_drink_layer(
            SpikedDrinkVisualLayer::Liquid,
            &mut transform,
            Vec2::ZERO,
            1.0,
            std::f32::consts::FRAC_PI_2 / 6.0,
        );
        assert_ne!(transform.rotation, Quat::IDENTITY);
        assert_ne!(transform.scale, Vec3::ONE);
    }

    #[test]
    fn used_tampon_squeeze_compresses_cotton_and_redistributes_stain() {
        let mut body = Transform::default();
        animate_used_tampon_layer(UsedTamponVisualLayer::Body, &mut body, Vec2::ZERO, 1.0, 0.0);
        assert!(body.scale.x > 1.0);
        assert!(body.scale.y < 1.0);

        let mut stain = Transform::default();
        animate_used_tampon_layer(
            UsedTamponVisualLayer::Stain,
            &mut stain,
            Vec2::ZERO,
            1.0,
            0.0,
        );
        assert!(stain.translation.y > 0.0);
        assert!(stain.scale.x > 1.0);
        assert!(stain.scale.y > 1.0);
    }
}
