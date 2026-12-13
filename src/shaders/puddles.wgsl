// Pfützen: spiegelnde Wasserflächen (Himmel-Reflexion per Fresnel), Regenringe.
#import bevy_pbr::{forward_io::VertexOutput, mesh_view_bindings::view}
struct PuddleParams {
    a: vec4<f32>,       // x = Nässe, y = Zeit, z = Regenstärke
    horizon: vec4<f32>,
    zenith: vec4<f32>,
}
@group(2) @binding(0) var<uniform> pu: PuddleParams;

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    q += dot(q, q + 45.32);
    return fract(q.x * q.y);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
#ifdef VERTEX_COLORS
    let thr = in.color.a;
#else
    let thr = 0.5;
#endif
    let fill = smoothstep(thr, thr + 0.12, pu.a.x);
    let r = length(in.uv);
    let edge = 1.0 - smoothstep(0.5, 0.98, r);
    let wp = in.world_position.xyz;
    let v = normalize(view.world_position - wp);
    let fres = pow(1.0 - clamp(v.y, 0.0, 1.0), 3.0) * 0.8 + 0.1;
    let refl = mix(pu.zenith.rgb, pu.horizon.rgb, pow(1.0 - clamp(v.y, 0.0, 1.0), 0.6));
    var col = mix(vec3<f32>(0.02, 0.025, 0.03), refl, fres);
    // Regenringe
    if (pu.a.z > 0.02) {
        let cell = floor(wp.xz * 1.6);
        let ph = fract(pu.a.y * (0.8 + hash21(cell)) + hash21(cell + 7.0));
        let c = (fract(wp.xz * 1.6) - 0.5) * 1.4;
        let d = length(c);
        let ring = smoothstep(0.05, 0.0, abs(d - ph * 0.7)) * (1.0 - ph) * pu.a.z;
        col += refl * ring * 0.8;
    }
    return vec4<f32>(col, fill * edge * 0.92);
}
