// Erweitertes PBR-Material: prozedurale Oberflächen (Asphalt, Pflaster, Gras, Putz, Ziegel, Dachziegel ...),
// Schnee (nur auf nach oben gerichteten Flächen), Nässe, nachts beleuchtete Fenster/Lampen.
#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::alpha_discard,
}
#ifdef PREPASS_PIPELINE
#import bevy_pbr::{
    prepass_io::{VertexOutput, FragmentOutput},
    pbr_deferred_functions::deferred_output,
}
#else
#import bevy_pbr::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
}
#endif

struct WeatherParams {
    v: vec4<f32>, // x = Schnee, y = Nässe, z = Nacht, w = Art (0 Boden, 1 Fassade, 2 Props/Dach, 3 Gehweg)
    t: vec4<f32>,
}
@group(2) @binding(100) var<uniform> weather: WeatherParams;
@group(2) @binding(101) var class_tex: texture_2d<f32>;
@group(2) @binding(102) var class_samp: sampler;

fn h21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    q += dot(q, q + 45.32);
    return fract(q.x * q.y);
}
fn h22(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(h21(p), h21(p + vec2<f32>(19.19, 7.77)));
}
fn vn(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(h21(i), h21(i + vec2<f32>(1.0, 0.0)), u.x), mix(h21(i + vec2<f32>(0.0, 1.0)), h21(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}
// Voronoi: x = Abstand zum nächsten Punkt, y = zum zweitnächsten, z = Zell-ID
fn voro(p: vec2<f32>) -> vec3<f32> {
    let i = floor(p);
    let f = fract(p);
    var d1 = 8.0;
    var d2 = 8.0;
    var id = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let g = vec2<f32>(f32(x), f32(y));
            let o = h22(i + g);
            let d = length(g + o - f);
            if (d < d1) { d2 = d1; d1 = d; id = h21(i + g + 3.1); } else if (d < d2) { d2 = d; }
        }
    }
    return vec3<f32>(d1, d2, id);
}
// Anti-Aliasing: Detailstufe ausblenden, wenn Wellenlänge < Pixelgröße
fn lw(fp: f32, freq: f32) -> f32 { return 1.0 - smoothstep(0.22, 0.6, fp * freq); }

struct Surf {
    col: vec3<f32>,   // multiplikativ (oder per mixw gemischt)
    mixw: f32,        // Anteil der direkten Farbe (Fugen)
    mixc: vec3<f32>,
    rough: f32,
    metal: f32,
    h: f32,           // Höhe (m) für Bump
    bump: f32,        // Stärke
}

fn surf_ground(cls: i32, p: vec2<f32>, fp: f32, t: f32) -> Surf {
    var s: Surf;
    s.col = vec3<f32>(1.0); s.mixw = 0.0; s.mixc = vec3<f32>(0.0); s.rough = 0.9; s.metal = 0.0; s.h = 0.0; s.bump = 1.0;
    if (cls == 1) { // Asphalt
        let g1 = vn(p * 45.0); let g2 = vn(p * 170.0);
        var a = 1.0 + (g1 - 0.5) * 0.24 * lw(fp, 45.0) + (g2 - 0.5) * 0.34 * lw(fp, 170.0);
        a += step(0.965, h21(floor(p * 95.0))) * 0.30 * lw(fp, 95.0);
        a *= 0.9 + 0.2 * vn(p * 0.45);
        let cr = abs(vn(p * 1.9 + vn(p * 0.7) * 2.0) - 0.5);
        let crack = (1.0 - smoothstep(0.0, 0.006, cr)) * smoothstep(0.62, 0.72, vn(p * 0.23 + 7.0)) * lw(fp, 5.0);
        a *= 1.0 - 0.3 * crack;
        // Flickstellen
        let repair = smoothstep(0.62, 0.64, vn(p * 0.35 + 31.0));
        a *= 1.0 - 0.13 * repair;
        s.col = vec3<f32>(a); s.h = (g2 - 0.5) * 0.006 * lw(fp, 170.0) - crack * 0.004; s.rough = 0.93 - 0.12 * repair;
    } else if (cls == 2) { // Gehwegplatten
        let sz = 0.35;
        let c = floor(p / sz); let f = fract(p / sz);
        let dm = min(min(f.x, 1.0 - f.x), min(f.y, 1.0 - f.y)) * sz;
        let joint = (1.0 - smoothstep(0.004, 0.011, dm)) * lw(fp, 1.0 / 0.011 * 0.25);
        let tint = 0.9 + 0.2 * h21(c) + (vn(p * 70.0) - 0.5) * 0.12 * lw(fp, 70.0);
        s.col = vec3<f32>(tint * (1.0 - 0.38 * joint)); s.h = -joint * 0.009 + (vn(p * 120.0) - 0.5) * 0.002; s.rough = 0.85 + 0.1 * joint;
    } else if (cls == 12) { // Kopfsteinpflaster
        let q = p / 0.11;
        let v = voro(q);
        let d = v.y - v.x;
        let joint = (1.0 - smoothstep(0.03, 0.2, d)) * lw(fp, 1.0 / 0.11 * 1.2);
        let tint = 0.62 + 0.55 * v.z + (vn(p * 60.0) - 0.5) * 0.15 * lw(fp, 60.0);
        s.col = vec3<f32>(tint * (1.0 - 0.55 * joint));
        s.h = smoothstep(0.0, 0.45, d) * 0.035 - 0.012; s.rough = 0.8; s.bump = 1.4 * lw(fp, 1.0 / 0.11);
    } else if (cls == 0) { // Gras
        let a = vn(p * 190.0); let b = vn(p * 55.0); let c = vn(p * 7.5); let dd = vn(p * 0.9);
        var g = 0.72 + 0.28 * c + (a - 0.5) * 0.55 * lw(fp, 190.0) + (b - 0.5) * 0.35 * lw(fp, 55.0);
        let dry = smoothstep(0.45, 0.8, dd);
        s.col = vec3<f32>(g * mix(1.0, 1.12, dry), g * mix(1.04, 0.98, dry), g * mix(0.92, 0.7, dry));
        s.h = (a - 0.5) * 0.05 * lw(fp, 190.0) + (b - 0.5) * 0.03; s.rough = 0.96; s.bump = 1.0;
        // Gänseblümchen / Klee-Tupfer
        let fl = step(0.992, h21(floor(p * 38.0))) * lw(fp, 38.0);
        s.mixw = fl * 0.75; s.mixc = vec3<f32>(0.9, 0.88, 0.7);
    } else if (cls == 3) { // Kies / unbefestigter Weg
        let v = voro(p * 48.0);
        let n = vn(p * 9.0);
        let t2 = 0.6 + 0.6 * v.z;
        s.col = vec3<f32>(t2 * (0.85 + 0.3 * n) * (1.0 - 0.3 * smoothstep(0.5, 0.0, v.y - v.x) * 0.0));
        s.h = (1.0 - v.x) * 0.03 * lw(fp, 48.0) + (vn(p * 3.0) - 0.5) * 0.02; s.rough = 0.95;
    } else if (cls == 4) { // Waldboden
        let n = vn(p * vec2<f32>(70.0, 28.0)); let m = vn(p * 12.0); let r = vn(p * 3.0);
        s.col = vec3<f32>(0.62 + 0.7 * m, 0.58 + 0.6 * m, 0.45 + 0.5 * m) * (0.8 + 0.4 * n * lw(fp, 70.0));
        s.h = (n - 0.5) * 0.04 + (r - 0.5) * 0.05; s.rough = 0.97;
    } else if (cls == 5) { // Sand
        let rip = sin(p.x * 11.0 + vn(p * 2.3) * 7.0) * 0.5 + 0.5;
        s.col = vec3<f32>(0.92 + 0.12 * vn(p * 110.0) * lw(fp, 110.0) + 0.06 * rip);
        s.h = rip * 0.012 + (vn(p * 140.0) - 0.5) * 0.003; s.rough = 0.98;
    } else if (cls == 6) { // Wasser
        let w1 = vn(p * 1.1 + vec2<f32>(t * 0.3, t * 0.2)); let w2 = vn(p * 3.3 - vec2<f32>(t * 0.4, -t * 0.25)); let w3 = vn(p * 9.0 + vec2<f32>(t * 0.8, 0.0));
        s.col = vec3<f32>(0.72 + 0.35 * w1);
        s.h = (w1 * 0.05 + w2 * 0.02 + w3 * 0.006) * lw(fp, 3.3); s.rough = 0.06; s.metal = 0.0; s.bump = 2.0;
    } else if (cls == 8) { // Acker
        let d = dot(p, vec2<f32>(0.8, 0.6)) / 0.75;
        let fur = 0.5 + 0.5 * sin(d * 6.2832);
        s.col = vec3<f32>(0.78 + 0.3 * fur + (vn(p * 60.0) - 0.5) * 0.2 * lw(fp, 60.0));
        s.h = fur * 0.08 * lw(fp, 1.3) + (vn(p * 25.0) - 0.5) * 0.02; s.rough = 0.97;
    } else if (cls == 9) { // Beton / Industrie
        let c = floor(p / 3.2); let f = fract(p / 3.2);
        let dm = min(min(f.x, 1.0 - f.x), min(f.y, 1.0 - f.y)) * 3.2;
        let joint = (1.0 - smoothstep(0.004, 0.014, dm)) * lw(fp, 20.0);
        s.col = vec3<f32>((0.88 + 0.2 * h21(c) + (vn(p * 30.0) - 0.5) * 0.18 * lw(fp, 30.0)) * (1.0 - 0.4 * joint));
        s.h = -joint * 0.01 + (vn(p * 90.0) - 0.5) * 0.003; s.rough = 0.88;
    } else if (cls == 11) { // Gleisschotter
        let v = voro(p * 16.0);
        s.col = vec3<f32>((0.55 + 0.7 * v.z) * (0.85 + 0.3 * vn(p * 40.0)));
        s.h = (1.0 - v.x) * 0.07 * lw(fp, 16.0); s.rough = 0.97;
    } else if (cls == 7) { // Fels
        let v = voro(p * 2.2);
        s.col = vec3<f32>(0.6 + 0.5 * vn(p * 5.0) + 0.2 * v.z);
        s.h = (v.y - v.x) * 0.25 + (vn(p * 16.0) - 0.5) * 0.04; s.rough = 0.92;
    }
    return s;
}


fn rect(f: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 { return step(a.x, f.x) * step(f.x, b.x) * step(a.y, f.y) * step(f.y, b.y); }
/// Fensterlayout je Fassadenstil. Rückgabe: x = Glas, y = Rahmen, z = Gesims/Sohlbank
fn win_mask(style: i32, shop: i32, cell: vec2<f32>, f: vec2<f32>) -> vec3<f32> {
    let row = i32(cell.y);
    if (shop == 1 && row == 1) {
        let inner = rect(f, vec2<f32>(0.04, 0.0), vec2<f32>(0.96, 0.76));
        let mu = rect(f, vec2<f32>(0.485, 0.0), vec2<f32>(0.515, 0.76)) + rect(f, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0));
        let sign_band = rect(f, vec2<f32>(0.04, 0.78), vec2<f32>(0.96, 0.95));
        let g = inner * (1.0 - clamp(mu, 0.0, 1.0));
        return vec3<f32>(g, clamp(inner * mu + sign_band, 0.0, 1.0), 0.0);
    }
    if (style == 4) { return vec3<f32>(0.0); }
    if (style == 1) {
        let outer = rect(f, vec2<f32>(0.27, 0.1), vec2<f32>(0.73, 0.82));
        let inner = rect(f, vec2<f32>(0.3, 0.13), vec2<f32>(0.7, 0.79));
        let vm = rect(f, vec2<f32>(0.485, 0.0), vec2<f32>(0.515, 1.0));
        let hm = rect(f, vec2<f32>(0.0, 0.57), vec2<f32>(1.0, 0.6));
        let tr = rect(f, vec2<f32>(0.23, 0.82), vec2<f32>(0.77, 0.9)) + rect(f, vec2<f32>(0.23, 0.06), vec2<f32>(0.77, 0.1));
        let g = inner * (1.0 - vm) * (1.0 - hm);
        return vec3<f32>(g, clamp(outer - g, 0.0, 1.0), clamp(tr, 0.0, 1.0));
    }
    if (style == 2) {
        let outer = rect(f, vec2<f32>(0.05, 0.25), vec2<f32>(0.95, 0.7));
        let inner = rect(f, vec2<f32>(0.08, 0.28), vec2<f32>(0.92, 0.67));
        let vm = rect(f, vec2<f32>(0.32, 0.0), vec2<f32>(0.34, 1.0)) + rect(f, vec2<f32>(0.65, 0.0), vec2<f32>(0.67, 1.0));
        let g = inner * (1.0 - clamp(vm, 0.0, 1.0));
        return vec3<f32>(g, clamp(outer - g, 0.0, 1.0), 0.0);
    }
    if (style == 3) {
        let outer = rect(f, vec2<f32>(0.02, 0.04), vec2<f32>(0.98, 0.96));
        let inner = rect(f, vec2<f32>(0.04, 0.06), vec2<f32>(0.96, 0.94));
        let vm = rect(f, vec2<f32>(0.488, 0.0), vec2<f32>(0.512, 1.0));
        let hm = rect(f, vec2<f32>(0.0, 0.485), vec2<f32>(1.0, 0.515));
        let g = inner * (1.0 - vm) * (1.0 - hm);
        return vec3<f32>(g, clamp(outer - g, 0.0, 1.0), 0.0);
    }
    if (style == 5) {
        if (fract(cell.x * 0.5) < 0.5 && row >= 1 && row <= 2) {
            let outer = rect(f, vec2<f32>(0.37, 0.08), vec2<f32>(0.63, 0.94));
            let inner = rect(f, vec2<f32>(0.4, 0.11), vec2<f32>(0.6, 0.91));
            return vec3<f32>(inner, clamp(outer - inner, 0.0, 1.0), 0.0);
        }
        return vec3<f32>(0.0);
    }
    let outer = rect(f, vec2<f32>(0.22, 0.16), vec2<f32>(0.78, 0.74));
    let inner = rect(f, vec2<f32>(0.25, 0.1875), vec2<f32>(0.75, 0.719));
    let vm = rect(f, vec2<f32>(0.485, 0.0), vec2<f32>(0.515, 1.0));
    let g = inner * (1.0 - vm);
    let tr = rect(f, vec2<f32>(0.2, 0.12), vec2<f32>(0.8, 0.16));
    return vec3<f32>(g, clamp(outer - g, 0.0, 1.0), tr);
}

fn surf_facade(cls: i32, pm: vec2<f32>, fp: f32, seed: f32, base: vec3<f32>) -> Surf {
    var s: Surf;
    s.col = vec3<f32>(1.0); s.mixw = 0.0; s.mixc = vec3<f32>(0.0); s.rough = 0.88; s.metal = 0.0; s.h = 0.0; s.bump = 1.0;
    let stain = vn(vec2<f32>(pm.x * 1.6, pm.y * 0.14 + seed * 9.0));
    let soil = (0.45 + 0.55 * (1.0 - clamp(pm.y / 9.0, 0.0, 1.0)));
    let dirt = 1.0 - 0.2 * smoothstep(0.55, 0.9, stain) * soil;
    let sockel = mix(0.62, 1.0, smoothstep(0.0, 0.85, pm.y));
    if (cls == 1) { // Backstein
        let row = pm.y / 0.0705;
        let r = floor(row); let fr = fract(row);
        let col = pm.x / 0.235 + 0.5 * (r - 2.0 * floor(r / 2.0));
        let c = floor(col); let fc = fract(col);
        let mort = max(1.0 - smoothstep(0.0, 0.12, fr), 1.0 - smoothstep(0.0, 0.05, fc)) * lw(fp, 14.0);
        let tint = 0.78 + 0.45 * h21(vec2<f32>(c, r + seed * 40.0));
        s.col = base * 0.0 + vec3<f32>(tint * (0.92 + 0.16 * vn(pm * 120.0)) * dirt * sockel);
        s.mixw = mort * 0.85; s.mixc = vec3<f32>(0.5, 0.48, 0.44) * dirt;
        s.h = -mort * 0.008 + (vn(pm * 150.0) - 0.5) * 0.002; s.rough = 0.9; s.bump = 1.3;
    } else if (cls == 3) { // Naturstein-Quader
        let row = pm.y / 0.32; let r = floor(row);
        let col = pm.x / 0.62 + h21(vec2<f32>(r, seed)) * 3.0; let c = floor(col);
        let f = vec2<f32>(fract(col), fract(row));
        let dm = min(min(f.x, 1.0 - f.x) * 0.62, min(f.y, 1.0 - f.y) * 0.32);
        let joint = (1.0 - smoothstep(0.004, 0.014, dm)) * lw(fp, 14.0);
        s.col = vec3<f32>((0.82 + 0.3 * h21(vec2<f32>(c, r)) + (vn(pm * 40.0) - 0.5) * 0.15) * dirt * sockel * (1.0 - 0.35 * joint));
        s.h = -joint * 0.01 + (vn(pm * 70.0) - 0.5) * 0.004; s.rough = 0.9; s.bump = 1.2;
    } else if (cls == 2) { // Beton-/Fassadenplatten
        let f = vec2<f32>(fract(pm.x / 2.4), fract(pm.y / 1.2));
        let dm = min(min(f.x, 1.0 - f.x) * 2.4, min(f.y, 1.0 - f.y) * 1.2);
        let joint = (1.0 - smoothstep(0.005, 0.02, dm)) * lw(fp, 10.0);
        s.col = vec3<f32>((0.9 + 0.12 * vn(pm * 30.0)) * dirt * sockel * (1.0 - 0.32 * joint));
        s.h = -joint * 0.008 + (vn(pm * 80.0) - 0.5) * 0.002; s.rough = 0.8;
    } else { // Putz
        let a = vn(pm * 85.0); let b = vn(pm * 24.0);
        s.col = vec3<f32>((1.0 + (a - 0.5) * 0.14 * lw(fp, 85.0) + (b - 0.5) * 0.1) * dirt * sockel);
        s.h = (a - 0.5) * 0.004 * lw(fp, 85.0) + (b - 0.5) * 0.002; s.rough = 0.93; s.bump = 1.0;
    }
    return s;
}

fn surf_prop(cls: i32, wp: vec3<f32>, n: vec3<f32>, fp: f32, seed: f32) -> Surf {
    var s: Surf;
    s.col = vec3<f32>(1.0); s.mixw = 0.0; s.mixc = vec3<f32>(0.0); s.rough = 0.8; s.metal = 0.0; s.h = 0.0; s.bump = 1.0;
    if (cls == 0) { // Dachziegel
        let dn = normalize(vec3<f32>(n.x, -(n.x * n.x + n.z * n.z) / max(n.y, 0.25), n.z));
        let ac = normalize(cross(n, dn));
        let sl = dot(wp, dn) / 0.36;
        let r = floor(sl);
        let tc = dot(wp, ac) / 0.21 + 0.5 * (r - 2.0 * floor(r / 2.0));
        let fr = fract(sl); let fc = fract(tc);
        let tile = h21(vec2<f32>(floor(tc), r) + seed * 31.0);
        let shade = 0.68 + 0.32 * smoothstep(0.0, 0.85, fr);
        let joint = (1.0 - smoothstep(0.0, 0.07, fc)) * 0.35 * lw(fp, 5.0);
        let moss = smoothstep(0.62, 0.8, vn(wp.xz * 0.9 + seed * 5.0)) * 0.22;
        s.col = vec3<f32>(shade * (0.82 + 0.3 * tile) * (1.0 - joint) * (1.0 - moss * 0.5));
        s.col.g += moss * 0.12;
        s.h = fr * 0.045 * lw(fp, 2.8) - joint * 0.01; s.rough = 0.72; s.bump = 1.4;
    } else if (cls == 1) { // Flachdach (Bitumen/Kies)
        let v = voro(wp.xz * 26.0);
        let g = 0.7 + 0.5 * v.z;
        let gpatch = vn(wp.xz * 0.5 + seed * 11.0);
        s.col = vec3<f32>(mix(0.85, g, 0.6 * lw(fp, 26.0)) * (0.85 + 0.3 * gpatch));
        s.h = (1.0 - v.x) * 0.02 * lw(fp, 26.0); s.rough = 0.92;
    } else if (cls == 2) { // Laub
        let a = vn(wp.xz * 3.0 + wp.y * 2.1); let b = vn(wp.xz * 11.0 + wp.y * 7.0);
        s.col = vec3<f32>(0.62 + 0.7 * a) * (0.8 + 0.4 * b * lw(fp, 11.0)); s.col.r *= 0.95; s.col.b *= 0.9;
        s.h = (b - 0.5) * 0.08 * lw(fp, 11.0); s.rough = 0.8; s.bump = 1.6;
    } else if (cls == 3) { // lackiertes Metall
        s.col = vec3<f32>(0.9 + 0.15 * vn(wp.xz * 40.0 + wp.y * 30.0)); s.rough = 0.42; s.metal = 0.35;
    } else if (cls == 4) { // Holz
        let g = vn(vec2<f32>((wp.x + wp.z) * 3.0, wp.y * 38.0));
        s.col = vec3<f32>(0.7 + 0.5 * g); s.rough = 0.78; s.h = (g - 0.5) * 0.004;
    } else if (cls == 5) { // Glas
        s.col = vec3<f32>(0.6); s.rough = 0.04; s.metal = 0.0;
    } else if (cls == 6) { // Autolack
        s.col = vec3<f32>(1.0); s.rough = 0.24; s.metal = 0.55;
    } else if (cls == 7) { // Gummi
        s.col = vec3<f32>(0.9); s.rough = 0.92;
    } else if (cls == 9) { // Mauerwerk / Beton
        let v = voro(wp.xz * 3.0 + wp.y * 3.0);
        s.col = vec3<f32>(0.8 + 0.3 * v.z + (vn(wp.xz * 30.0 + wp.y * 25.0) - 0.5) * 0.15); s.rough = 0.9;
        s.h = (vn(wp.xz * 60.0 + wp.y * 50.0) - 0.5) * 0.004;
    }
    return s;
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = alpha_discard(pbr_input.material, pbr_input.material.base_color);

    let snow = weather.v.x;
    let wet = weather.v.y;
    let night = weather.v.z;
    let kind = i32(weather.v.w + 0.5);
    let tm = weather.t.x;

    let wp = in.world_position.xyz;
    var n = normalize(pbr_input.N);
    let dpx = dpdx(wp);
    let dpy = dpdy(wp);
    let fp = max(length(dpx), length(dpy));
#ifdef VERTEX_COLORS
    let va = in.color.a;
#else
    let va = 0.0;
#endif
    let acls = i32(floor(va));
    let seed = fract(va);

    var col = pbr_input.material.base_color.rgb;
    var s: Surf;
    s.col = vec3<f32>(1.0); s.mixw = 0.0; s.mixc = vec3<f32>(0.0); s.rough = pbr_input.material.perceptual_roughness; s.metal = 0.0; s.h = 0.0; s.bump = 0.0;
    var have = false;
    var inwin = 0.0;
    if (kind == 0) {
        let cv = textureSampleLevel(class_tex, class_samp, in.uv, 0.0).r;
        let cls = i32(floor(cv * 255.0 / 16.0 + 0.001));
        if (cls < 14) { s = surf_ground(cls, wp.xz, fp, tm); have = true; }
    } else if (kind == 1) {
        let pm = vec2<f32>(in.uv.x * 3.6, in.uv.y * 3.2);
        let f = fract(in.uv);
        let fmat = acls & 3;
        let fstyle = (acls >> 2) & 7;
        let fshop = (acls >> 5) & 1;
        let wm = win_mask(fstyle, fshop, floor(in.uv), f);
        inwin = wm.x;
        s = surf_facade(fmat, pm, fp, seed, col);
        if (inwin > 0.5) { s.rough = 0.07; s.col = vec3<f32>(1.0); s.mixw = 0.0; s.h = -0.03 * lw(fp, 3.0); s.bump = 1.0; s.metal = 0.0; }
        else if (wm.y > 0.5) {
            s.mixw = 1.0; s.mixc = select(vec3<f32>(0.78, 0.77, 0.74), vec3<f32>(0.07, 0.075, 0.085), fstyle == 3 || fshop == 1); s.rough = 0.5; s.h = 0.012 * lw(fp, 3.0); s.bump = 1.0;
        } else if (wm.z > 0.5) { s.col = s.col * 1.14; s.h = 0.02 * lw(fp, 3.0); s.bump = 1.0; }
        have = true;
    } else if (kind == 2) {
        s = surf_prop(acls, wp, n, fp, seed); have = true;
    } else if (kind == 3) {
        if (n.y > 0.6) { s = surf_ground(2, wp.xz, fp, tm); } else { s = surf_ground(9, vec2<f32>(wp.x + wp.z, wp.y) * 1.0, fp, tm); }
        have = true;
    }
    if (have) {
        col = mix(col * s.col, s.mixc, s.mixw);
        pbr_input.material.perceptual_roughness = s.rough;
        pbr_input.material.metallic = s.metal;
        // Bump-Mapping per Bildschirm-Ableitungen
        if (s.bump > 0.0) {
            let dh = vec2<f32>(dpdx(s.h), dpdy(s.h));
            let r1 = cross(dpy, n);
            let r2 = cross(n, dpx);
            let det = dot(dpx, r1);
            let grad = sign(det) * (dh.x * r1 + dh.y * r2);
            n = normalize(abs(det) * n - s.bump * 1.0 * grad);
            pbr_input.N = n;
        }
    }

    // Nässe + Schnee
    let up = clamp(n.y, 0.0, 1.0);
    let gr = h21(floor(wp.xz * 2.0));
    let sn = snow * smoothstep(0.45, 0.8, up) * (0.82 + 0.18 * gr) * select(1.0, 0.0, kind == 1 && inwin > 0.5);
    let ww = wet * (1.0 - sn) * (select(1.0, 0.0, kind == 2 && acls == 2));
    col = col * (1.0 - 0.34 * ww);
    col = mix(col, vec3<f32>(0.80, 0.84, 0.90), sn);
    var rough = pbr_input.material.perceptual_roughness;
    rough = mix(rough, 0.2, ww * 0.85);
    rough = mix(rough, 0.82, sn);
    pbr_input.material.perceptual_roughness = rough;
    pbr_input.material.base_color = vec4<f32>(col, pbr_input.material.base_color.a);

    // Nacht: beleuchtete Fenster, Lampenköpfe
    if (kind == 1 && inwin > 0.5 && night > 0.01) {
        let id = floor(in.uv);
        let lit = step(0.52, h21(id + vec2<f32>(seed * 97.0, seed * 31.0)));
        pbr_input.material.emissive = vec4<f32>(vec3<f32>(1.0, 0.76, 0.46) * lit * night * 2600.0, 1.0);
    }
    if (kind == 2 && acls == 8) {
        pbr_input.material.emissive = vec4<f32>(vec3<f32>(1.0, 0.85, 0.6) * (200.0 + 14000.0 * night), 1.0);
    }

#ifdef PREPASS_PIPELINE
    let out = deferred_output(in, pbr_input);
#else
    var out: FragmentOutput;
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
#endif
    return out;
}
