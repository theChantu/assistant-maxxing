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
const PIXEL_ITEM_SIZE: Vec2 = Vec2::new(24.0, 32.0);
const AUTHORED_ITEM_SIZE: Vec2 = Vec2::new(PIXEL_ITEM_SIZE.x * 2.0, PIXEL_ITEM_SIZE.y * 2.0);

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
        embedded_asset!(app, "src", "item_art/found_in_moms_drawer_body.png");
        embedded_asset!(app, "src", "item_art/found_in_moms_drawer_residue.png");
        embedded_asset!(app, "src", "item_art/found_in_moms_drawer_detail.png");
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
            ItemKind::FoundInMomsDrawer => Self {
                fallback_color: Color::srgb(0.88, 0.3, 0.62),
                fallback_size: Vec2::new(18.0, 38.0),
                bob_height: 3.2,
                bob_speed: 2.45,
                tilt_radians: 0.075,
                interaction_size: Vec2::new(48.0, 68.0),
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
#[cfg_attr(test, derive(Default))]
pub(crate) struct ItemVisualLibrary {
    mesh: Handle<Mesh>,
    spiked_drink_textures: Vec<Handle<Image>>,
    spiked_drink_materials: Vec<Handle<ItemEffectMaterial>>,
    used_tampon_textures: Vec<Handle<Image>>,
    moms_drawer_textures: Vec<Handle<Image>>,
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
        sprite.custom_size = Some(AUTHORED_ITEM_SIZE);
        sprite
    }

    pub(crate) fn used_tampon_sprite(&self, layer: UsedTamponVisualLayer) -> Sprite {
        let image = self
            .used_tampon_textures
            .get(layer.index())
            .expect("every Used Tampon layer has a texture")
            .clone();
        let mut sprite = Sprite::from_image(image);
        sprite.custom_size = Some(AUTHORED_ITEM_SIZE);
        sprite
    }

    pub(crate) fn moms_drawer_sprite(&self, layer: MomsDrawerVisualLayer) -> Sprite {
        let image = self
            .moms_drawer_textures
            .get(layer.index())
            .expect("every Found in Mom's Drawer layer has a texture")
            .clone();
        let mut sprite = Sprite::from_image(image);
        sprite.custom_size = Some(AUTHORED_ITEM_SIZE);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MomsDrawerVisualLayer {
    Body,
    Residue,
    Detail,
}

impl MomsDrawerVisualLayer {
    pub(crate) const ALL: [Self; 3] = [Self::Body, Self::Residue, Self::Detail];

    const fn index(self) -> usize {
        match self {
            Self::Body => 0,
            Self::Residue => 1,
            Self::Detail => 2,
        }
    }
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
    FoundInMomsDrawer(MomsDrawerVisualLayer),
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

pub(crate) fn initialize_item_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ItemEffectMaterial>>,
    asset_server: Res<AssetServer>,
) {
    let mesh = meshes.add(Rectangle::new(AUTHORED_ITEM_SIZE.x, AUTHORED_ITEM_SIZE.y));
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
    let moms_drawer_textures = vec![
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/found_in_moms_drawer_body.png"
        ),
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/found_in_moms_drawer_residue.png"
        ),
        load_embedded_asset!(
            asset_server.as_ref(),
            "item_art/found_in_moms_drawer_detail.png"
        ),
    ];
    commands.insert_resource(ItemVisualLibrary {
        mesh,
        spiked_drink_textures,
        spiked_drink_materials,
        used_tampon_textures,
        moms_drawer_textures,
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
            position_item_layer(*layer, &mut layer_transform);
        }
    }
}

fn position_item_layer(layer: ItemVisualLayer, transform: &mut Transform) {
    match layer {
        ItemVisualLayer::SpikedDrink(layer) => {
            position_spiked_drink_layer(layer, transform);
        }
        ItemVisualLayer::UsedTampon(layer) => {
            position_used_tampon_layer(layer, transform);
        }
        ItemVisualLayer::FoundInMomsDrawer(layer) => {
            position_moms_drawer_layer(layer, transform);
        }
    }
}

fn position_spiked_drink_layer(layer: SpikedDrinkVisualLayer, transform: &mut Transform) {
    transform.scale = Vec3::ONE;
    transform.rotation = Quat::IDENTITY;
    transform.translation = Vec3::new(
        0.0,
        0.0,
        match layer {
            SpikedDrinkVisualLayer::GlassBack => 0.05,
            SpikedDrinkVisualLayer::Liquid => 0.1,
            SpikedDrinkVisualLayer::GlassFront => 0.15,
        },
    );
}

fn position_used_tampon_layer(layer: UsedTamponVisualLayer, transform: &mut Transform) {
    transform.rotation = Quat::IDENTITY;
    transform.scale = Vec3::ONE;
    transform.translation = Vec3::new(
        0.0,
        0.0,
        match layer {
            UsedTamponVisualLayer::String => 0.05,
            UsedTamponVisualLayer::Body => 0.1,
            UsedTamponVisualLayer::Stain => 0.15,
            UsedTamponVisualLayer::Mold => 0.2,
        },
    );
}

fn position_moms_drawer_layer(layer: MomsDrawerVisualLayer, transform: &mut Transform) {
    transform.rotation = Quat::IDENTITY;
    transform.scale = Vec3::ONE;
    transform.translation = Vec3::new(
        0.0,
        0.0,
        match layer {
            MomsDrawerVisualLayer::Body => 0.1,
            MomsDrawerVisualLayer::Residue => 0.15,
            MomsDrawerVisualLayer::Detail => 0.2,
        },
    );
}

fn deterministic_visual_phase(kind: ItemKind, position: Vec2) -> f32 {
    let kind_seed = match kind {
        ItemKind::UsedTampon => 0.37,
        ItemKind::SpikedDrink => 2.11,
        ItemKind::FoundInMomsDrawer => 4.73,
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
        let massager = ItemVisualProfile::for_kind(ItemKind::FoundInMomsDrawer);

        assert_ne!(tampon.bob_speed, drink.bob_speed);
        assert_ne!(drink.bob_speed, massager.bob_speed);
        for profile in [tampon, drink, massager] {
            assert!(profile.fallback_size.min_element() > 0.0);
            assert!(profile.bob_height > 0.0 && profile.bob_height <= 8.0);
            assert!(profile.bob_speed > 0.0 && profile.bob_speed <= 4.0);
            assert!(profile.tilt_radians >= 0.0 && profile.tilt_radians <= 0.2);
            assert!(profile.interaction_size.min_element() > 0.0);
        }
    }

    #[test]
    fn authored_item_canvas_is_an_exact_two_x_pixel_scale() {
        assert_eq!(AUTHORED_ITEM_SIZE, PIXEL_ITEM_SIZE * 2.0);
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
    fn spiked_drink_layers_remain_locked_to_one_pixel_canvas() {
        let mut back = Transform::default();
        let mut liquid = Transform::default();
        let mut front = Transform::default();
        position_spiked_drink_layer(SpikedDrinkVisualLayer::GlassBack, &mut back);
        position_spiked_drink_layer(SpikedDrinkVisualLayer::Liquid, &mut liquid);
        position_spiked_drink_layer(SpikedDrinkVisualLayer::GlassFront, &mut front);

        assert_eq!(back.translation.truncate(), Vec2::ZERO);
        assert_eq!(liquid.translation.truncate(), Vec2::ZERO);
        assert_eq!(front.translation.truncate(), Vec2::ZERO);
        assert!(back.translation.z < liquid.translation.z);
        assert!(liquid.translation.z < front.translation.z);
        assert_eq!(liquid.scale, Vec3::ONE);
    }

    #[test]
    fn used_tampon_layers_only_differ_by_depth() {
        let mut body = Transform::default();
        let mut stain = Transform::default();
        position_used_tampon_layer(UsedTamponVisualLayer::Body, &mut body);
        position_used_tampon_layer(UsedTamponVisualLayer::Stain, &mut stain);

        assert_eq!(body.translation.truncate(), Vec2::ZERO);
        assert_eq!(stain.translation.truncate(), Vec2::ZERO);
        assert!(stain.translation.z > body.translation.z);
        assert_eq!(body.scale, stain.scale);
    }

    #[test]
    fn moms_drawer_residue_remains_attached_above_the_authored_body() {
        let mut body = Transform::default();
        let mut residue = Transform::default();
        position_moms_drawer_layer(MomsDrawerVisualLayer::Body, &mut body);
        position_moms_drawer_layer(MomsDrawerVisualLayer::Residue, &mut residue);

        assert_eq!(body.translation.truncate(), Vec2::ZERO);
        assert_eq!(residue.translation.truncate(), Vec2::ZERO);
        assert!(residue.translation.z > body.translation.z);
        assert_eq!(body.scale, residue.scale);
    }
}
