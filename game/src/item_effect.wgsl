#import bevy_sprite::{
    mesh2d_vertex_output::VertexOutput,
    mesh2d_view_bindings::globals,
}

struct ItemEffectUniform {
    base_color: vec4<f32>,
    accent_color: vec4<f32>,
    parameters: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> effect: ItemEffectUniform;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var art_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var art_sampler: sampler;

fn pixel_hash(cell: vec2<f32>) -> f32 {
    return fract(sin(dot(cell, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

fn authored_overlay(uv: vec2<f32>, time: f32, style: f32) -> vec4<f32> {
    let art = textureSample(art_texture, art_sampler, uv);
    if art.a <= 0.01 {
        return vec4<f32>(0.0);
    }

    let pixel = floor(uv * vec2<f32>(24.0, 32.0));
    let stepped_time = floor(time * 5.0) / 5.0;
    let diagonal = fract((pixel.x + pixel.y * 0.5) / 13.0 + stepped_time * 0.32);
    let glint = step(0.86, diagonal);
    let dither = step(0.72, pixel_hash(pixel + floor(stepped_time * 3.0)));

    if style < 3.5 {
        let alpha = art.a * glint * 0.18;
        return vec4<f32>(vec3<f32>(0.68, 0.96, 1.0), alpha);
    }

    if style < 4.5 {
        let pulse = select(0.0, 1.0, fract(stepped_time * 0.5) > 0.5);
        let alpha = art.a * dither * (0.045 + pulse * 0.035);
        return vec4<f32>(vec3<f32>(0.95, 0.42, 0.78), alpha);
    }

    let alpha = art.a * glint * 0.24;
    return vec4<f32>(vec3<f32>(0.9, 1.0, 1.0), alpha);
}

@fragment
fn fragment(mesh: VertexOutput) -> @location(0) vec4<f32> {
    let position_phase = floor(mesh.world_position.x / 8.0) * 0.07;
    let time = globals.time * effect.parameters.y + position_phase;
    return authored_overlay(mesh.uv, time, effect.parameters.z);
}
