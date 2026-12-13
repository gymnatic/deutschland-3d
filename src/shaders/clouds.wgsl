// Prozedurale Wolkenschicht (fBm-Rauschen, Abdeckung/Dunkelheit per Wetter).
#import bevy_pbr::{forward_io::VertexOutput, mesh_view_bindings::view}

struct CloudParams {
    a: vec4<f32>,     // x = Abdeckung, y = Dunkelheit (Gewitter), z = Zeit, w = Blitz
    b: vec4<f32>,     // xy = Wind (m/s)
    light: vec4<f32>, // rgb = Wolkenhelligkeit/-farbe
}
@group(2) @binding(0) var<uniform> p: CloudParams;

fn hash(q: vec2<f32>) -> f32 {
    var x = fract(q * vec2<f32>(0.1031, 0.1030));
    x += dot(x, x.yx + 33.33);
    return fract((x.x + x.y) * x.x);
}
fn noise(q: vec2<f32>) -> f32 {
    let i = floor(q);
    let f = fract(q);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2<f32>(1.0, 0.0)), u.x),
               mix(hash(i + vec2<f32>(0.0, 1.0)), hash(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}
fn fbm(q0: vec2<f32>) -> f32 {
    var q = q0;
    var a = 0.5;
    var s = 0.0;
    for (var i = 0; i < 6; i++) {
        s += a * noise(q);
        q = q * 2.03 + vec2<f32>(17.1, 9.2);
        a *= 0.5;
    }
    return s;
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let wp = in.world_position.xyz;
    let dist = distance(wp, view.world_position);
    let uv = (wp.xz + p.b.xy * p.a.z) / 3200.0;
    let d = fbm(uv) * 0.72 + fbm(uv * 5.0 + vec2<f32>(3.7, 1.3)) * 0.28;
    let thr = 1.0 - p.a.x * 1.05;
    let dens = smoothstep(thr, thr + 0.22, d);
    let fade = 1.0 - smoothstep(14000.0, 34000.0, dist);
    // Unterseiten dichter Wolken sind dunkler
    let core = smoothstep(thr + 0.08, thr + 0.5, d);
    let shade = mix(1.0, 0.42, core * (0.5 + 0.5 * p.a.y));
    var col = p.light.rgb * shade;
    col = mix(col, col * vec3<f32>(0.5, 0.52, 0.58), p.a.y);
    col += vec3<f32>(0.9, 0.95, 1.0) * p.a.w * (0.4 + 0.6 * core);
    let alpha = dens * fade * mix(0.75, 1.0, core);
    return vec4<f32>(col, alpha);
}
