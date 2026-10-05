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

fn hash(position: vec2<f32>) -> f32 {
    return fract(sin(dot(position, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

fn noise(position: vec2<f32>) -> f32 {
    let cell = floor(position);
    let fraction = fract(position);
    let smooth_fraction = fraction * fraction * (3.0 - 2.0 * fraction);
    let bottom = mix(hash(cell), hash(cell + vec2<f32>(1.0, 0.0)), smooth_fraction.x);
    let top = mix(
        hash(cell + vec2<f32>(0.0, 1.0)),
        hash(cell + vec2<f32>(1.0, 1.0)),
        smooth_fraction.x,
    );
    return mix(bottom, top, smooth_fraction.y);
}

fn bubble_ring(position: vec2<f32>, center: vec2<f32>, radius: f32) -> f32 {
    let distance_from_ring = abs(distance(position, center) - radius);
    return 1.0 - smoothstep(0.006, 0.014, distance_from_ring);
}

fn capsule_distance(position: vec2<f32>, start: vec2<f32>, end: vec2<f32>, radius: f32) -> f32 {
    let from_start = position - start;
    let axis = end - start;
    let projection = clamp(dot(from_start, axis) / dot(axis, axis), 0.0, 1.0);
    return length(from_start - axis * projection) - radius;
}

fn tampon(uv: vec2<f32>, time: f32) -> vec4<f32> {
    var position = uv * 2.0 - 1.0;
    position.x += sin(position.y * 7.0 + time * 1.3) * 0.025;

    let body_distance = capsule_distance(
        position,
        vec2<f32>(0.0, -0.38),
        vec2<f32>(0.0, 0.55),
        0.25,
    );
    let string_distance = capsule_distance(
        position,
        vec2<f32>(0.02, -0.58),
        vec2<f32>(0.17 + sin(time) * 0.035, -0.94),
        0.035,
    );
    let body_alpha = smoothstep(0.025, -0.025, body_distance);
    let string_alpha = smoothstep(0.018, -0.018, string_distance);
    let alpha = max(body_alpha, string_alpha);

    let fibers = noise(position * vec2<f32>(12.0, 4.0) + vec2<f32>(0.0, time * 0.2));
    let stain_field = noise(position * 4.5 + vec2<f32>(time * 0.08, -time * 0.11));
    let stain = smoothstep(0.43, 0.72, stain_field - position.y * 0.18) * body_alpha;
    let diagonal = fract(uv.x * 0.7 + uv.y * 0.35 + time * 0.16);
    let shimmer = pow(1.0 - abs(diagonal * 2.0 - 1.0), 12.0) * body_alpha;

    var color = effect.base_color.rgb * mix(0.78, 1.12, fibers);
    color = mix(color, effect.accent_color.rgb, stain * 0.86);
    color += shimmer * vec3<f32>(0.32, 0.24, 0.22);
    color = mix(effect.base_color.rgb * 0.8, color, body_alpha);
    return vec4<f32>(color, alpha * 0.92);
}

fn spiked_drink(uv: vec2<f32>, time: f32) -> vec4<f32> {
    var position = uv * 2.0 - 1.0;
    position.x += sin(position.y * 4.0 + time * 1.7) * 0.018;

    let normalized_height = clamp((position.y + 0.72) / 1.38, 0.0, 1.0);
    let glass_width = mix(0.46, 0.35, normalized_height);
    let glass_edge = glass_width - abs(position.x);
    let glass_vertical = min(position.y + 0.72, 0.66 - position.y);
    let glass_alpha = smoothstep(-0.025, 0.025, min(glass_edge, glass_vertical));

    let liquid_surface = 0.22 + sin(position.x * 9.0 + time * 2.2) * 0.035;
    let liquid_alpha = glass_alpha * smoothstep(0.04, -0.03, position.y - liquid_surface);
    let swirl = noise(position * 5.0 + vec2<f32>(time * 0.35, -time * 0.22));
    let rainbow = 0.5 + 0.5 * cos(
        vec3<f32>(0.0, 2.1, 4.2) +
        (position.x * 4.0 + position.y * 2.5 + time * 1.6 + swirl) * 2.0
    );
    var liquid_color = mix(effect.base_color.rgb, effect.accent_color.rgb, swirl);
    liquid_color = mix(liquid_color, rainbow, 0.42);

    let rim = smoothstep(0.09, 0.0, abs(glass_edge)) * glass_alpha;
    let moving_glint = pow(
        max(0.0, 1.0 - abs(fract(uv.x + uv.y * 0.28 + time * 0.2) * 2.0 - 1.0)),
        16.0,
    );
    let straw_distance = capsule_distance(
        position,
        vec2<f32>(0.12, 0.38),
        vec2<f32>(0.36, 0.95),
        0.045,
    );
    let straw_alpha = smoothstep(0.018, -0.018, straw_distance);

    var color = mix(vec3<f32>(0.24, 0.38, 0.48), liquid_color, liquid_alpha);
    color += rim * vec3<f32>(0.28, 0.4, 0.5);
    color += moving_glint * glass_alpha * vec3<f32>(0.42, 0.55, 0.7);
    color = mix(color, effect.accent_color.rgb, straw_alpha);
    return vec4<f32>(color, max(glass_alpha * 0.78, straw_alpha));
}

fn authored_art(uv: vec2<f32>, time: f32, style: f32) -> vec4<f32> {
    if style < 0.5 {
        let color = textureSample(art_texture, art_sampler, uv);
        let band = step(0.82, fract(uv.x * 0.55 + uv.y * 0.3 + time * 0.18));
        return vec4<f32>(color.rgb + band * color.a * vec3<f32>(0.12, 0.16, 0.13), color.a);
    }

    if style < 1.5 {
        let jitter = vec2<f32>(
            (noise(vec2<f32>(floor(time * 5.0), uv.y * 9.0)) - 0.5) * 0.009,
            sin(uv.x * 15.0 + time) * 0.002,
        );
        let color = textureSample(art_texture, art_sampler, clamp(uv + jitter, vec2<f32>(0.0), vec2<f32>(1.0)));
        let grit = noise(uv * 38.0 + vec2<f32>(time * 0.12, 0.0)) - 0.5;
        return vec4<f32>(color.rgb + grit * 0.11 * color.a, color.a);
    }

    if style < 2.5 {
        let direction = normalize(vec2<f32>(0.8, 0.35));
        let offset = direction * (0.0025 + sin(time * 0.8) * 0.001);
        let red = textureSample(art_texture, art_sampler, clamp(uv + offset, vec2<f32>(0.0), vec2<f32>(1.0)));
        let center = textureSample(art_texture, art_sampler, uv);
        let blue = textureSample(art_texture, art_sampler, clamp(uv - offset, vec2<f32>(0.0), vec2<f32>(1.0)));
        let glint = pow(
            max(0.0, 1.0 - abs(fract(uv.x * 0.7 + uv.y * 0.28 + time * 0.16) * 2.0 - 1.0)),
            18.0,
        );
        let color = vec3<f32>(red.r, center.g, blue.b) + glint * center.a * vec3<f32>(0.2, 0.26, 0.34);
        return vec4<f32>(color, center.a);
    }

    if style < 3.5 {
        let center = textureSample(art_texture, art_sampler, uv);
        let edge_offset = vec2<f32>(0.002 + sin(time) * 0.0008, 0.0);
        let red = textureSample(art_texture, art_sampler, clamp(uv + edge_offset, vec2<f32>(0.0), vec2<f32>(1.0)));
        let blue = textureSample(art_texture, art_sampler, clamp(uv - edge_offset, vec2<f32>(0.0), vec2<f32>(1.0)));
        let glint = step(0.91, fract(uv.x * 0.65 + uv.y * 0.2 + time * 0.15));
        return vec4<f32>(vec3<f32>(red.r, center.g, blue.b) + glint * center.a * 0.15, center.a);
    }

    if style < 4.5 {
        let wave = sin(uv.x * 12.0 + time * 2.4) * 0.006;
        let liquid_uv = clamp(uv + vec2<f32>(wave, sin(time * 1.6) * 0.002), vec2<f32>(0.0), vec2<f32>(1.0));
        let center = textureSample(art_texture, art_sampler, uv);
        let warped = textureSample(art_texture, art_sampler, liquid_uv);
        let liquid = vec4<f32>(mix(center.rgb, warped.rgb, warped.a), center.a);
        let pulse = 0.92 + 0.08 * sin(time * 2.0 + uv.y * 7.0);
        let color_shift = vec3<f32>(0.07, -0.02, 0.1) * sin(time + uv.x * 5.0);
        let depth = smoothstep(0.46, 0.84, uv.y);
        let depth_tint = mix(vec3<f32>(0.12, 0.035, 0.16), vec3<f32>(-0.08, -0.025, 0.08), depth);

        let chunky_uv = floor(uv * vec2<f32>(48.0, 64.0)) / vec2<f32>(48.0, 64.0);
        let caustic_field =
            sin(chunky_uv.x * 24.0 + time * 1.4) +
            sin(chunky_uv.x * 14.0 + chunky_uv.y * 18.0 - time * 1.1);
        let caustic = smoothstep(1.35, 1.82, caustic_field) * liquid.a;

        let bubble_one = bubble_ring(
            liquid_uv,
            vec2<f32>(0.43 + sin(time * 0.7) * 0.035, fract(0.84 - time * 0.075)),
            0.023,
        );
        let bubble_two = bubble_ring(
            liquid_uv,
            vec2<f32>(0.59 + sin(time * 0.5 + 1.7) * 0.025, fract(0.72 - time * 0.052)),
            0.016,
        );
        let bubbles = min(1.0, bubble_one + bubble_two) * liquid.a;
        let meniscus =
            (1.0 - smoothstep(0.0, 0.018, abs(uv.y - 0.465))) * liquid.a;

        var liquid_color = liquid.rgb * pulse + (color_shift + depth_tint) * liquid.a;
        liquid_color += caustic * vec3<f32>(0.24, 0.09, 0.34);
        liquid_color += bubbles * vec3<f32>(0.65, 0.5, 0.78);
        liquid_color += meniscus * vec3<f32>(0.42, 0.19, 0.34);
        return vec4<f32>(liquid_color, liquid.a);
    }

    let foreground = textureSample(art_texture, art_sampler, uv);
    let sparkle = step(0.965, fract(uv.x * 0.5 + uv.y * 0.4 + time * 0.12));
    return vec4<f32>(foreground.rgb + sparkle * foreground.a * 0.12, foreground.a);
}

@fragment
fn fragment(mesh: VertexOutput) -> @location(0) vec4<f32> {
    let position_phase = mesh.world_position.x * 0.013 + mesh.world_position.y * 0.019;
    let time = globals.time * effect.parameters.y + position_phase;
    if effect.parameters.x < 0.5 {
        return tampon(mesh.uv, time);
    }
    if effect.parameters.x < 1.5 {
        return spiked_drink(mesh.uv, time);
    }
    return authored_art(mesh.uv, time, effect.parameters.z);
}
