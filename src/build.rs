//! Erzeugt aus einer Kachel (OSM + DEM) Gelände, Boden-Textur + Oberflächenklassen, Gebäude, Gehwege/Bordsteine,
//! Straßenmöbel, Fahrzeuge, Bäume, Pfützen, Kollisions- und Labeldaten. Läuft auf Worker-Threads.
//!
//! Fehlen Daten in OSM, werden plausible Details prozedural ergänzt (deterministisch per Hash).
use crate::dem;
use crate::geo::*;
use crate::osm::*;
use std::collections::HashMap;
use tiny_skia::*;

pub const TEX: u32 = 1024;
const GRID: usize = 96;
type V2 = [f32; 2];

// Oberflächenklassen (Boden-Textur-Klassenkarte -> Shader)
const C_GRASS: u8 = 0;
const C_ASPH: u8 = 1;
const C_PAVE: u8 = 2;
const C_GRAVEL: u8 = 3;
const C_FOREST: u8 = 4;
const C_SAND: u8 = 5;
const C_WATER: u8 = 6;
const C_ROCK: u8 = 7;
const C_FARM: u8 = 8;
const C_CONC: u8 = 9;
const C_BALLAST: u8 = 11;
const C_SETT: u8 = 12;
// Materialklassen im Vertex-Alpha (Ganzzahlanteil) für Fassaden/Props
const F_PLASTER: u8 = 0;
const F_BRICK: u8 = 1;
const F_CONCRETE: u8 = 2;
const F_STONE: u8 = 3;
const P_TILE: u8 = 0;
const P_FLAT: u8 = 1;
const P_FOLIAGE: u8 = 2;
const P_METAL: u8 = 3;
const P_WOOD: u8 = 4;
const P_GLASS: u8 = 5;
const P_CARPAINT: u8 = 6;
const P_RUBBER: u8 = 7;
const P_LAMP: u8 = 8;
const P_MASONRY: u8 = 9;

#[derive(Default)]
pub struct MeshBuf {
    pub pos: Vec<[f32; 3]>,
    pub nor: Vec<[f32; 3]>,
    pub uv: Vec<[f32; 2]>,
    pub col: Vec<[f32; 4]>,
    pub idx: Vec<u32>,
}
impl MeshBuf {
    fn vert(&mut self, p: [f32; 3], n: [f32; 3], uv: [f32; 2], c: [f32; 4]) -> u32 {
        self.pos.push(p);
        self.nor.push(n);
        self.uv.push(uv);
        self.col.push(c);
        (self.pos.len() - 1) as u32
    }
    /// Flach schattiertes Dreieck; Windung wird so gewählt, dass die Normale zu `want` zeigt.
    fn tri(&mut self, mut p: [[f32; 3]; 3], mut uv: [[f32; 2]; 3], want: [f32; 3], c: [f32; 4]) {
        let (e1, e2) = (sub(p[1], p[0]), sub(p[2], p[0]));
        let mut n = cross(e1, e2);
        let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if l < 1e-7 { return; }
        if dot(n, want) < 0.0 {
            p.swap(1, 2);
            uv.swap(1, 2);
            n = [-n[0], -n[1], -n[2]];
        }
        let n = [n[0] / l, n[1] / l, n[2] / l];
        let a = self.vert(p[0], n, uv[0], c);
        let b = self.vert(p[1], n, uv[1], c);
        let d = self.vert(p[2], n, uv[2], c);
        self.idx.extend_from_slice(&[a, b, d]);
    }
    fn quad(&mut self, q: [[f32; 3]; 4], want: [f32; 3], c: [f32; 4]) {
        self.tri([q[0], q[1], q[2]], [[0.0; 2]; 3], want, c);
        self.tri([q[0], q[2], q[3]], [[0.0; 2]; 3], want, c);
    }
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] }

pub struct Collider {
    pub min: V2,
    pub max: V2,
    pub ring: Vec<V2>,
}
pub struct RoadLocal {
    pub pts: Vec<V2>,
    pub rank: u8,
    pub name: Option<String>,
}
pub struct LabelB {
    pub pos: [f32; 3],
    pub text: String,
    pub major: bool,
}
pub struct BuiltTile {
    pub ground: MeshBuf,
    pub ground_rgba: Vec<u8>,
    pub class_map: Vec<u8>,
    pub walls: MeshBuf,
    pub plain: MeshBuf,
    pub paving: MeshBuf,
    pub puddles: MeshBuf,
    pub lamps: Vec<[f32; 3]>,
    pub colliders: Vec<Collider>,
    pub roads: Vec<RoadLocal>,
    pub water: Vec<Vec<V2>>,
    pub labels: Vec<LabelB>,
}

// ---------------------------------------------------------------- Hilfen
fn hash(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E3779B97F4A7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
    x ^ (x >> 31)
}
fn vnoise(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (fx, fy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let h = |a: f32, b: f32| rnd(((a as i32 as u32 as u64) << 32) | (b as i32 as u32 as u64));
    let (a, b2, c2, d) = (h(ix, iy), h(ix + 1.0, iy), h(ix, iy + 1.0), h(ix + 1.0, iy + 1.0));
    (a * (1.0 - fx) + b2 * fx) * (1.0 - fy) + (c2 * (1.0 - fx) + d * fx) * fy
}
fn rnd(x: u64) -> f32 { (hash(x) >> 40) as f32 / (1u64 << 24) as f32 }
fn lin(c: [u8; 3]) -> [f32; 4] {
    let f = |v: u8| (v as f32 / 255.0).powf(2.2);
    [f(c[0]), f(c[1]), f(c[2]), 1.0]
}
/// Farbe + Materialklasse (+ Zufallssamen) im Alpha-Kanal codiert.
fn tcol(c: [u8; 3], class: u8, seed: f32) -> [f32; 4] {
    let l = lin(c);
    [l[0], l[1], l[2], class as f32 + seed.fract().abs() * 0.97]
}
fn parse_colour(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().to_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let v = |i: usize, l: usize| u8::from_str_radix(h.get(i..i + l)?, 16).ok();
        return match h.len() {
            6 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?]),
            3 => Some([v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17]),
            _ => None,
        };
    }
    Some(match s.as_str() {
        "white" => [236, 234, 228], "red" => [160, 70, 60], "brown" => [130, 95, 70], "grey" | "gray" => [150, 150, 150],
        "yellow" => [225, 205, 130], "beige" => [222, 205, 170], "black" => [60, 60, 62], "blue" => [100, 130, 170],
        "green" => [110, 150, 100], "orange" => [210, 150, 90], "tan" => [205, 180, 140], "cream" => [240, 230, 200],
        _ => return None,
    })
}
fn signed_area(r: &[V2]) -> f32 {
    let mut a = 0.0;
    for i in 0..r.len() {
        let (p, q) = (r[i], r[(i + 1) % r.len()]);
        a += p[0] * q[1] - q[0] * p[1];
    }
    a / 2.0
}
fn dedupe(r: Vec<V2>) -> Vec<V2> {
    let mut o: Vec<V2> = Vec::with_capacity(r.len());
    for p in r {
        if o.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) > 0.05) { o.push(p); }
    }
    while o.len() > 1 && (o[0][0] - o[o.len() - 1][0]).hypot(o[0][1] - o[o.len() - 1][1]) <= 0.05 { o.pop(); }
    o
}
fn is_convex(r: &[V2]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..r.len() {
        let (a, b, c) = (r[i], r[(i + 1) % r.len()], r[(i + 2) % r.len()]);
        let z = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
        if z.abs() < 1e-4 { continue; }
        if sign == 0.0 { sign = z.signum(); } else if z.signum() != sign { return false; }
    }
    true
}
fn pip(p: V2, ring: &[V2]) -> bool {
    let mut inside = false;
    let mut j = ring.len().wrapping_sub(1);
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] { inside = !inside; }
        j = i;
    }
    inside
}

// ---------------------------------------------------------------- Stile
struct RStyle { w: f32, col: [u8; 3], side: bool, rank: u8, class: u8 }
fn road_style(r: &Road) -> Option<RStyle> {
    let k = r.kind.as_str();
    let (w, col, side, rank): (f32, [u8; 3], bool, u8) = match k {
        "motorway" => (11.0, [88, 91, 96], false, 9),
        "trunk" => (10.0, [92, 95, 100], false, 8),
        "primary" => (9.0, [102, 105, 110], true, 7),
        "secondary" => (8.0, [108, 111, 116], true, 6),
        "tertiary" => (7.0, [114, 117, 122], true, 5),
        "unclassified" | "residential" => (6.0, [118, 121, 126], true, 4),
        "living_street" => (5.0, [138, 138, 140], true, 4),
        "motorway_link" | "trunk_link" | "primary_link" | "secondary_link" | "tertiary_link" => (5.0, [105, 108, 113], false, 5),
        "service" => (3.5, [128, 130, 134], false, 3),
        "pedestrian" => (5.0, [196, 188, 172], false, 2),
        "footway" | "path" | "bridleway" | "corridor" => (1.7, [186, 180, 168], false, 1),
        "cycleway" => (2.0, [176, 98, 90], false, 1),
        "track" => (3.0, [150, 130, 100], false, 2),
        "steps" => (2.0, [190, 188, 184], false, 1),
        _ => return None,
    };
    let mut w = w;
    if let Some(l) = r.lanes { if rank >= 4 { w = w.max(l * 3.0); } }
    if let Some(tw) = r.width { if tw > 0.5 && tw < 40.0 { w = tw; } }
    let sf = r.surface.as_deref().unwrap_or("");
    let class = match (sf, k) {
        ("sett" | "cobblestone" | "unhewn_cobblestone" | "cobblestone:flattened", _) => C_SETT,
        ("paving_stones" | "paving_stones:30" | "concrete:plates" | "concrete:lanes" | "paved", "footway" | "path" | "pedestrian" | "cycleway" | "service") | ("paving_stones", _) => C_PAVE,
        ("gravel" | "fine_gravel" | "compacted" | "ground" | "dirt" | "earth" | "unpaved" | "grass", _) => C_GRAVEL,
        ("sand", _) => C_SAND,
        ("concrete", _) => C_CONC,
        (_, "footway" | "pedestrian" | "steps") => C_PAVE,
        (_, "path" | "bridleway" | "track") => C_GRAVEL,
        (_, "living_street") if sf.is_empty() => C_SETT,
        _ => C_ASPH,
    };
    let col = if class == C_SETT { [140, 134, 126] } else if class == C_GRAVEL && !matches!(k, "cycleway") { [162, 148, 122] } else if class == C_PAVE && k == "footway" { [178, 174, 166] } else { col };
    Some(RStyle { w, col, side, rank, class })
}
fn area_style(k: &str) -> ([u8; 3], u8, u8) {
    match k {
        "farm" => ([188, 176, 118], 0, C_FARM), "resid" => ([150, 166, 112], 1, C_GRASS), "commercial" => ([190, 184, 176], 1, C_PAVE),
        "indus" => ([168, 166, 168], 1, C_CONC), "railland" => ([150, 146, 138], 1, C_GRAVEL), "bare" => ([176, 160, 130], 1, C_GRAVEL),
        "grass" => ([124, 164, 88], 2, C_GRASS), "allot" => ([140, 166, 96], 2, C_GRASS), "cemetery" => ([126, 156, 112], 2, C_GRASS),
        "scrub" => ([112, 134, 80], 3, C_GRASS), "wetland" => ([112, 142, 112], 3, C_GRASS), "sand" => ([218, 204, 158], 3, C_SAND), "rock" => ([146, 142, 136], 3, C_ROCK),
        "forest" => ([62, 98, 54], 4, C_FOREST), "park" => ([112, 168, 92], 4, C_GRASS),
        "pitch" => ([112, 160, 108], 5, C_GRASS), "play" => ([196, 180, 146], 5, C_SAND), "parking" => ([140, 140, 146], 5, C_ASPH), "plaza" => ([196, 190, 178], 5, C_PAVE),
        "water" => ([76, 118, 150], 6, C_WATER),
        "terrace" => ([196, 184, 160], 5, C_PAVE),
        _ => ([124, 156, 92], 0, C_GRASS),
    }
}

fn path_of(rings: &[&[[f64; 2]]], f: &impl Fn([f64; 2]) -> (f32, f32), close: bool) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for r in rings {
        for (i, p) in r.iter().enumerate() {
            let (x, y) = f(*p);
            if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) }
        }
        if close { pb.close(); }
    }
    pb.finish()
}

/// Malt gleichzeitig Farbtextur und Oberflächenklassen-Karte.
struct Painter {
    pm: Pixmap,
    cm: Pixmap,
}
impl Painter {
    fn paints(col: [u8; 3], class: u8) -> (Paint<'static>, Paint<'static>) {
        let mut p = Paint::default();
        p.set_color_rgba8(col[0], col[1], col[2], 255);
        p.anti_alias = true;
        let mut c = Paint::default();
        c.set_color_rgba8(class * 16 + 8, 0, 0, 255);
        c.anti_alias = false;
        (p, c)
    }
    fn fill(&mut self, path: &Path, col: [u8; 3], class: u8, rule: FillRule) {
        let (p, c) = Self::paints(col, class);
        self.pm.fill_path(path, &p, rule, Transform::identity(), None);
        self.cm.fill_path(path, &c, rule, Transform::identity(), None);
    }
    fn stroke(&mut self, path: &Path, col: [u8; 3], class: Option<u8>, st: &Stroke) {
        let (p, c) = Self::paints(col, class.unwrap_or(0));
        self.pm.stroke_path(path, &p, st, Transform::identity(), None);
        if let Some(_) = class { self.cm.stroke_path(path, &c, st, Transform::identity(), None); }
    }
}

// ---------------------------------------------------------------- Mipmaps / Texturen
pub fn with_mips(rgba: &[u8], size: usize) -> (Vec<u8>, u32) {
    let mut out = rgba.to_vec();
    let (mut cur, mut s, mut levels) = (rgba.to_vec(), size, 1u32);
    while s > 1 {
        let n = s / 2;
        let mut next = vec![0u8; n * n * 4];
        for y in 0..n {
            for x in 0..n {
                for c in 0..4 {
                    let g = |dx: usize, dy: usize| cur[((y * 2 + dy) * s + x * 2 + dx) * 4 + c] as u32;
                    next[(y * n + x) * 4 + c] = ((g(0, 0) + g(1, 0) + g(0, 1) + g(1, 1)) / 4) as u8;
                }
            }
        }
        out.extend_from_slice(&next);
        cur = next;
        s = n;
        levels += 1;
    }
    (out, levels)
}
/// Fassaden-Textur: eine Zelle = 3,6 m x 3,2 m mit Fenster (Rahmen, Sprossen, Brüstung).
pub fn facade_texture() -> (Vec<u8>, usize, u32) {
    // Fenster/Fassade werden vollständig im Shader erzeugt (Stil je Gebäude); hier nur Weiß.
    let s = 4usize;
    let d = vec![255u8; s * s * 4];
    let (m, l) = with_mips(&d, s);
    (m, s, l)
}

// ---------------------------------------------------------------- Geometrie-Primitive
fn add_box(m: &mut MeshBuf, c: [f32; 3], size: [f32; 3], yaw: f32, col: [f32; 4]) {
    let (s, cn) = yaw.sin_cos();
    let (hx, hz) = (size[0] / 2.0, size[2] / 2.0);
    let r = |x: f32, z: f32, y: f32| [c[0] + x * cn + z * s, c[1] + y, c[2] - x * s + z * cn];
    let (y0, y1) = (0.0, size[1]);
    let q = [(-hx, -hz), (hx, -hz), (hx, hz), (-hx, hz)];
    m.quad([r(q[0].0, q[0].1, y1), r(q[1].0, q[1].1, y1), r(q[2].0, q[2].1, y1), r(q[3].0, q[3].1, y1)], [0.0, 1.0, 0.0], col);
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let nm = [(a.0 + b.0) / 2.0, 0.0, (a.1 + b.1) / 2.0];
        let w = [nm[0] * cn + nm[2] * s, 0.0, -nm[0] * s + nm[2] * cn];
        m.quad([r(a.0, a.1, y0), r(b.0, b.1, y0), r(b.0, b.1, y1), r(a.0, a.1, y1)], w, col);
    }
}
fn add_cyl(m: &mut MeshBuf, base: [f32; 3], r: f32, h: f32, sides: usize, col: [f32; 4]) {
    for i in 0..sides {
        let (a0, a1) = (i as f32 / sides as f32 * std::f32::consts::TAU, (i + 1) as f32 / sides as f32 * std::f32::consts::TAU);
        let (p0, p1) = ([base[0] + a0.cos() * r, base[2] + a0.sin() * r], [base[0] + a1.cos() * r, base[2] + a1.sin() * r]);
        let am = (a0 + a1) / 2.0;
        m.quad([[p0[0], base[1], p0[1]], [p1[0], base[1], p1[1]], [p1[0], base[1] + h, p1[1]], [p0[0], base[1] + h, p0[1]]], [am.cos(), 0.0, am.sin()], col);
        m.tri([[p0[0], base[1] + h, p0[1]], [p1[0], base[1] + h, p1[1]], [base[0], base[1] + h, base[2]]], [[0.0; 2]; 3], [0.0, 1.0, 0.0], col);
    }
}
/// Beam zwischen zwei Punkten (Schienen, Zaunriegel, Hecken, Mauern): Querschnitt w x h.
fn add_beam(m: &mut MeshBuf, a: [f32; 3], b: [f32; 3], w: f32, h: f32, col: [f32; 4]) {
    let (dx, dz) = (b[0] - a[0], b[2] - a[2]);
    let len = dx.hypot(dz);
    if len < 0.02 { return; }
    let yaw = (-dz).atan2(dx);
    add_box(m, [(a[0] + b[0]) / 2.0, a[1].min(b[1]), (a[2] + b[2]) / 2.0], [len, h + (a[1] - b[1]).abs(), w], yaw, col);
}

struct Sample { p: V2, t: V2, s: f32 }
fn resample(pts: &[V2], step: f32) -> Vec<Sample> {
    let mut out: Vec<Sample> = vec![];
    let mut s = 0.0;
    let mut prev_t: Option<V2> = None;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let l = (b[0] - a[0]).hypot(b[1] - a[1]);
        if l < 1e-3 { continue; }
        let t = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
        let n = (l / step).ceil().max(1.0) as usize;
        for i in 0..n {
            let f = i as f32 / n as f32;
            let tt = if i == 0 && prev_t.is_some() {
                let p = prev_t.unwrap();
                let v = [p[0] + t[0], p[1] + t[1]];
                let vl = v[0].hypot(v[1]).max(1e-3);
                [v[0] / vl, v[1] / vl]
            } else { t };
            out.push(Sample { p: [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f], t: tt, s: s + l * f });
        }
        s += l;
        prev_t = Some(t);
    }
    if let (Some(&b), Some(t)) = (pts.last(), prev_t) { out.push(Sample { p: b, t, s }); }
    out
}

// ---------------------------------------------------------------- Hauptfunktion
pub fn build_tile(data: &TileData, key: TileKey, o: Origin) -> BuiltTile {
    let (c, k) = (key.center(), o.k);
    let b = key.bounds();
    let loc = |p: [f64; 2]| -> V2 { [((p[0] - c[0]) * k) as f32, (-(p[1] - c[1])) as f32 * k as f32] };
    // ---- Tunnel: nur Rampen an beiden Enden werden sichtbar (Rest liegt unter dem Gelände)
    struct Ramp { pts: Vec<V2>, w: f32, ls: f32, d: f32 }
    let mut road_list: Vec<Road> = Vec::with_capacity(data.roads.len());
    let mut ramps: Vec<Ramp> = Vec::new();
    for r in &data.roads {
        if !r.tunnel { road_list.push(r.clone()); continue; }
        let Some(st) = road_style(r) else { continue };
        if st.w < 3.0 { continue; }
        let lp: Vec<V2> = r.pts.iter().map(|p| loc(*p)).collect();
        let total: f32 = lp.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum();
        if total < 40.0 { continue; }
        let ls = (total * 0.4).min(60.0);
        let d = if st.rank >= 7 { 6.0 } else { 5.0 };
        for rev in [false, true] {
            let mut order: Vec<usize> = (0..lp.len()).collect();
            if rev { order.reverse(); }
            let (mut pm, mut pl): (Vec<[f64; 2]>, Vec<V2>) = (vec![r.pts[order[0]]], vec![lp[order[0]]]);
            let mut acc = 0.0f32;
            for w in order.windows(2) {
                let (a, b2) = (lp[w[0]], lp[w[1]]);
                let l = (b2[0] - a[0]).hypot(b2[1] - a[1]);
                if l < 1e-4 { continue; }
                if acc + l >= ls {
                    let f = (ls - acc) / l;
                    let (ma, mb) = (r.pts[w[0]], r.pts[w[1]]);
                    pm.push([ma[0] + (mb[0] - ma[0]) * f as f64, ma[1] + (mb[1] - ma[1]) * f as f64]);
                    pl.push([a[0] + (b2[0] - a[0]) * f, a[1] + (b2[1] - a[1]) * f]);
                    break;
                }
                acc += l;
                pm.push(r.pts[w[1]]);
                pl.push(b2);
            }
            if pl.len() >= 2 {
                let mut rr = r.clone();
                rr.pts = pm;
                road_list.push(rr);
                ramps.push(Ramp { pts: pl, w: st.w, ls, d });
            }
        }
    }
    let dem_h = |x: f32, z: f32| dem::height(c[0] + x as f64 / k, c[1] - z as f64 / k);
    let half = (TS * k / 2.0) as f32;
    let seed0 = (key.x as u64) * 73856093 ^ (key.y as u64) * 19349663;

    // ---- Gelände: feines Höhenraster aus DEM + Mikrorelief + Straßenkorridore
    let n = GRID;
    let w = n + 3;
    let step = 2.0 * half / n as f32;
    let cell = |i: usize| -half + (i as f32 - 1.0) * step;
    // Abstand (Rand der Fahrbahn) jeder Rasterzelle zur nächsten befahrbaren Straße
    let mut edge = vec![f32::MAX; w * w];
    for r in road_list.iter().filter(|r| !r.bridge) {
        let Some(st) = road_style(r) else { continue };
        if st.w < 3.0 { continue; }
        let pts: Vec<V2> = r.pts.iter().map(|p| loc(*p)).collect();
        let reach = st.w / 2.0 + 8.0;
        for sgm in pts.windows(2) {
            let (a, b2) = (sgm[0], sgm[1]);
            let (x0, x1, z0, z1) = (a[0].min(b2[0]) - reach, a[0].max(b2[0]) + reach, a[1].min(b2[1]) - reach, a[1].max(b2[1]) + reach);
            if x1 < cell(0) || x0 > cell(w - 1) || z1 < cell(0) || z0 > cell(w - 1) { continue; }
            let gi = |v: f32| (((v + half) / step + 1.0).floor().max(0.0) as usize).min(w - 1);
            let (dx, dz) = (b2[0] - a[0], b2[1] - a[1]);
            let l2 = (dx * dx + dz * dz).max(1e-6);
            for j in gi(z0)..=gi(z1) {
                for i in gi(x0)..=gi(x1) {
                    let (px, pz) = (cell(i), cell(j));
                    let t = (((px - a[0]) * dx + (pz - a[1]) * dz) / l2).clamp(0.0, 1.0);
                    let d = (px - a[0] - t * dx).hypot(pz - a[1] - t * dz) - st.w / 2.0;
                    let e = &mut edge[j * w + i];
                    if d < *e { *e = d; }
                }
            }
        }
    }
    let mut redge = vec![f32::MAX; w * w];
    let mut rdepth = vec![0f32; w * w];
    for rp in &ramps {
        let reach = rp.w / 2.0 + 7.0;
        let mut cum = 0.0f32;
        for sgm in rp.pts.windows(2) {
            let (a, b2) = (sgm[0], sgm[1]);
            let (dx, dz) = (b2[0] - a[0], b2[1] - a[1]);
            let l2 = (dx * dx + dz * dz).max(1e-6);
            let sl = l2.sqrt();
            let (x0, x1, z0, z1) = (a[0].min(b2[0]) - reach, a[0].max(b2[0]) + reach, a[1].min(b2[1]) - reach, a[1].max(b2[1]) + reach);
            let gi = |v: f32| (((v + half) / step + 1.0).floor().max(0.0) as usize).min(w - 1);
            if !(x1 < cell(0) || x0 > cell(w - 1) || z1 < cell(0) || z0 > cell(w - 1)) {
                for j in gi(z0)..=gi(z1) {
                    for i in gi(x0)..=gi(x1) {
                        let (px, pz) = (cell(i), cell(j));
                        let t = (((px - a[0]) * dx + (pz - a[1]) * dz) / l2).clamp(0.0, 1.0);
                        let e = (px - a[0] - t * dx).hypot(pz - a[1] - t * dz) - rp.w / 2.0;
                        if e < redge[j * w + i] { redge[j * w + i] = e; rdepth[j * w + i] = rp.d * ((cum + t * sl) / rp.ls).clamp(0.0, 1.0); }
                    }
                }
            }
            cum += sl;
        }
    }
    let ss = |a: f32, b: f32, x: f32| { let t = ((x - a) / (b - a)).clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) };
    let mut hg = vec![0f32; w * w];
    for j in 0..w {
        for i in 0..w {
            let (x, z) = (cell(i), cell(j));
            let (wx, wz) = (c[0] + x as f64 / k, c[1] - z as f64 / k);
            let base = dem_h(x, z);
            // Mikrorelief (global positionsbasiert -> nahtlos über Kachelränder)
            let micro = (vnoise(wx as f32 * 0.045, wz as f32 * 0.045) - 0.5) * 0.30 + (vnoise(wx as f32 * 0.17, wz as f32 * 0.17) - 0.5) * 0.10;
            let e = edge[j * w + i];
            let wt = if e < 0.5 { 1.0 } else { 1.0 - ss(0.5, 7.0, e) };
            let re = redge[j * w + i];
            let wr = if re < 2.0 { 1.0 } else if re < 6.5 { 1.0 - ss(2.0, 6.5, re) } else { 0.0 };
            hg[j * w + i] = if wt > 0.0 || wr > 0.0 {
                let r = 18.0;
                let smooth = (base + dem_h(x + r, z) + dem_h(x - r, z) + dem_h(x, z + r) + dem_h(x, z - r)) / 5.0;
                let free = base + micro;
                let h0 = free + (smooth - free) * wt;
                h0 + (smooth - rdepth[j * w + i] - h0) * wr
            } else { base + micro };
        }
    }
    let h_loc = |x: f32, z: f32| -> f32 {
        let (gx, gz) = ((x + half) / step + 1.0, (z + half) / step + 1.0);
        if gx < 0.0 || gz < 0.0 || gx >= (w - 1) as f32 || gz >= (w - 1) as f32 { return dem_h(x, z); }
        let (i, j) = (gx.floor() as usize, gz.floor() as usize);
        let (fx, fz) = (gx - i as f32, gz - j as f32);
        let g = |a: usize, b: usize| hg[b * w + a];
        (g(i, j) * (1.0 - fx) + g(i + 1, j) * fx) * (1.0 - fz) + (g(i, j + 1) * (1.0 - fx) + g(i + 1, j + 1) * fx) * fz
    };
    let hh = |i: usize, j: usize| hg[(j + 1) * w + i + 1];
    let mut ground = MeshBuf::default();
    for j in 0..=n {
        for i in 0..=n {
            let dhx = (hh(i + 1, j) - if i > 0 { hh(i - 1, j) } else { hg[(j + 1) * w] }) / (2.0 * step);
            let dhz = (hh(i, j + 1) - if j > 0 { hh(i, j - 1) } else { hg[i + 1] }) / (2.0 * step);
            let l = (dhx * dhx + 1.0 + dhz * dhz).sqrt();
            ground.vert([-half + i as f32 * step, hh(i, j), -half + j as f32 * step], [-dhx / l, 1.0 / l, -dhz / l], [i as f32 / n as f32, j as f32 / n as f32], [1.0; 4]);
        }
    }
    for j in 0..n {
        for i in 0..n {
            let a = (j * (n + 1) + i) as u32;
            let (bb, cc, d) = (a + 1, a + (n + 1) as u32, a + (n + 1) as u32 + 1);
            ground.idx.extend_from_slice(&[a, cc, bb, bb, cc, d]);
        }
    }

    // ---- Boden-Textur + Klassenkarte
    let sc = TEX as f64 / TS;
    let to_px = move |p: [f64; 2]| -> (f32, f32) { (((p[0] - b[0]) * sc) as f32, ((b[3] - p[1]) * sc) as f32) };
    let pxm = (TEX as f64 / (TS * k)) as f32;
    let mut pt = Painter { pm: Pixmap::new(TEX, TEX).unwrap(), cm: Pixmap::new(TEX, TEX).unwrap() };
    pt.pm.fill(Color::from_rgba8(124, 156, 92, 255));
    pt.cm.fill(Color::from_rgba8(C_GRASS * 16 + 8, 0, 0, 255));
    let stroke = |w: f32, dash: Option<Vec<f32>>| Stroke { width: w.max(0.8), line_cap: LineCap::Round, line_join: LineJoin::Round, dash: dash.and_then(|d| StrokeDash::new(d, 0.0)), ..Default::default() };

    let mut areas: Vec<&Area> = data.areas.iter().collect();
    areas.sort_by(|a, b2| {
        let (pa, pb) = (area_style(&a.kind).1, area_style(&b2.kind).1);
        pa.cmp(&pb).then_with(|| {
            let (ba, bb) = (bbox_of(&a.poly.outer), bbox_of(&b2.poly.outer));
            ((bb[2] - bb[0]) * (bb[3] - bb[1])).partial_cmp(&((ba[2] - ba[0]) * (ba[3] - ba[1]))).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    for a in &areas {
        let mut rings: Vec<&[[f64; 2]]> = vec![&a.poly.outer];
        rings.extend(a.poly.holes.iter().map(|h| h.as_slice()));
        let (col, _, cl) = area_style(&a.kind);
        if let Some(p) = path_of(&rings, &to_px, true) { pt.fill(&p, col, cl, FillRule::EvenOdd); }
    }
    for bl in data.buildings.iter().filter(|b| !b.part) {
        if let Some(p) = path_of(&[&bl.poly.outer], &to_px, true) { pt.fill(&p, [150, 146, 140], C_CONC, FillRule::Winding); }
    }
    let water_rings: Vec<&Vec<[f64; 2]>> = data.areas.iter().filter(|a| a.kind == "water").map(|a| &a.poly.outer).collect();
    for l in &data.lines {
        if let Some(w) = l.kind.strip_prefix("water:") {
            // Gräben/Drainagen sind oft trocken oder verrohrt; Flüsse/Kanäle mit Uferpolygon nicht doppelt malen
            if matches!(w, "ditch" | "drain") { continue; }
            if !l.pts.is_empty() {
                let mid = l.pts[l.pts.len() / 2];
                if water_rings.iter().any(|r| point_in_ring(mid, r)) { continue; }
            }
        }
        let (col, wm, cl) = if let Some(w) = l.kind.strip_prefix("water:") {
            ([76u8, 118, 150], l.width.unwrap_or(match w { "river" => 12.0, "canal" => 8.0, "stream" => 2.0, _ => 1.5 }).min(40.0), C_WATER)
        } else if l.kind == "rail:tram" { ([120, 116, 110], 2.6, C_PAVE) } else { ([112, 106, 100], 3.4, C_BALLAST) };
        if let Some(p) = path_of(&[&l.pts], &to_px, false) { pt.stroke(&p, col, Some(cl), &stroke(wm * pxm, None)); }
    }
    // Straßen: Gehweg-Rand, Fahrbahn, wichtige oben; Brücken zuletzt
    let mut roads: Vec<(&Road, RStyle)> = road_list.iter().filter(|r| r.foot.as_deref() != Some("crossing")).filter_map(|r| road_style(r).map(|s| (r, s))).collect();
    roads.sort_by_key(|(r, s)| (r.bridge, s.rank));
    for (r, s) in &roads {
        if let Some(p) = path_of(&[&r.pts], &to_px, false) {
            if s.side || r.bridge { pt.stroke(&p, if r.bridge { [90, 90, 92] } else { [176, 172, 164] }, Some(C_PAVE), &stroke((s.w + if r.bridge { 1.2 } else { 4.0 }) * pxm, None)); }
        }
    }
    // ---- Kreuzungen: Knoten mit >= 3 Straßenarmen
    struct Arm { d: [f64; 2], w: f32, rank: u8, col: [u8; 3], class: u8, side: bool }
    struct Jn { p: [f64; 2], arms: Vec<Arm>, maxw: f32, rad: f32 }
    let mut jmap: HashMap<(i64, i64), Jn> = HashMap::new();
    for (r, s) in roads.iter().filter(|(r, s)| !r.bridge && !r.tunnel && s.w >= 3.0 && s.rank >= 3) {
        for i in 0..r.pts.len() {
            let p = r.pts[i];
            let key = ((p[0] * 50.0).round() as i64, (p[1] * 50.0).round() as i64);
            for j in [i.wrapping_sub(1), i + 1] {
                if j >= r.pts.len() { continue; }
                let q = r.pts[j];
                let l = (q[0] - p[0]).hypot(q[1] - p[1]);
                if l < 1e-9 { continue; }
                let e = jmap.entry(key).or_insert_with(|| Jn { p, arms: vec![], maxw: 0.0, rad: 0.0 });
                e.arms.push(Arm { d: [(q[0] - p[0]) / l, (q[1] - p[1]) / l], w: s.w, rank: s.rank, col: s.col, class: s.class, side: s.side });
                e.maxw = e.maxw.max(s.w);
            }
        }
    }
    let mut junctions: Vec<Jn> = jmap.into_values().filter(|j| j.arms.len() >= 3).collect();
    for j in &mut junctions { j.rad = j.maxw / 2.0 + 1.0; }
    let jn_box = [b[0] - 60.0 / k, b[1] - 60.0 / k, b[2] + 60.0 / k, b[3] + 60.0 / k];
    junctions.retain(|j| j.p[0] >= jn_box[0] && j.p[0] <= jn_box[2] && j.p[1] >= jn_box[1] && j.p[1] <= jn_box[3]);
    let disc = |cx: f32, cy: f32, r: f32| -> Option<Path> { let mut pb = PathBuilder::new(); pb.push_circle(cx, cy, r); pb.finish() };
    for j in &junctions {
        if j.arms.iter().any(|a| a.side) {
            let (x, y) = to_px(j.p);
            if let Some(p) = disc(x, y, (j.rad + 2.4) * pxm) { pt.fill(&p, [176, 172, 164], C_PAVE, FillRule::Winding); }
        }
    }
    // Linien an Kreuzungen auslassen
    let cut_poly = |pts: &[[f64; 2]]| -> Vec<Vec<[f64; 2]>> {
        let bb = bbox_of(pts);
        let near: Vec<&Jn> = junctions.iter().filter(|j| j.p[0] >= bb[0] - 30.0 / k && j.p[0] <= bb[2] + 30.0 / k && j.p[1] >= bb[1] - 30.0 / k && j.p[1] <= bb[3] + 30.0 / k).collect();
        if near.is_empty() { return vec![pts.to_vec()]; }
        let mut out: Vec<Vec<[f64; 2]>> = vec![];
        let mut cur: Vec<[f64; 2]> = vec![];
        let blocked = |q: [f64; 2]| near.iter().any(|j| (q[0] - j.p[0]).hypot(q[1] - j.p[1]) * k < (j.rad + 0.3) as f64);
        for w in pts.windows(2) {
            let l = ((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) * k) as f32;
            let n = (l / 1.5).ceil().max(1.0) as usize;
            for i in 0..=n {
                let f = i as f64 / n as f64;
                let q = [w[0][0] + (w[1][0] - w[0][0]) * f, w[0][1] + (w[1][1] - w[0][1]) * f];
                if blocked(q) { if cur.len() >= 2 { out.push(std::mem::take(&mut cur)); } else { cur.clear(); } } else { cur.push(q); }
            }
        }
        if cur.len() >= 2 { out.push(cur); }
        out
    };
    for (r, s) in &roads {
        if let Some(p) = path_of(&[&r.pts], &to_px, false) {
            pt.stroke(&p, s.col, Some(s.class), &stroke(s.w * pxm, None));
            if s.rank >= 5 && s.w >= 6.0 && !r.kind.ends_with("_link") {
                for piece in cut_poly(&r.pts) { if let Some(pp) = path_of(&[&piece], &to_px, false) { pt.stroke(&pp, [232, 232, 224], None, &stroke(0.16 * pxm, Some(vec![2.5 * pxm, 6.0 * pxm]))); } }
            }
            if s.rank >= 7 && s.w >= 8.0 {
                for sgn in [-1.0f64, 1.0] {
                    let off = (s.w as f64 / 2.0 - 0.35) * sgn / k;
                    let pts: Vec<[f64; 2]> = r.pts.windows(2).flat_map(|w| {
                        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
                        let l = dx.hypot(dy).max(1e-6);
                        let (nx, ny) = (-dy / l * off, dx / l * off);
                        [[w[0][0] + nx, w[0][1] + ny], [w[1][0] + nx, w[1][1] + ny]]
                    }).collect();
                    for piece in cut_poly(&pts) { if let Some(pp) = path_of(&[&piece], &to_px, false) { pt.stroke(&pp, [226, 226, 218], None, &stroke(0.15 * pxm, None)); } }
                }
            }
        }
    }
    for j in &junctions {
        let top = j.arms.iter().max_by_key(|a| a.rank).unwrap();
        let (x, y) = to_px(j.p);
        if let Some(p) = disc(x, y, j.rad * pxm) { pt.fill(&p, top.col, top.class, FillRule::Winding); }
    }
    let sig_near = |p: [f64; 2]| data.furn.iter().any(|f| matches!(f.kind.as_str(), "traffic_signals" | "stop" | "give_way") && (f.p[0] - p[0]).hypot(f.p[1] - p[1]) * k < 35.0);
    let mut gen_zebras: Vec<([f64; 2], [f64; 2], f32)> = vec![];
    for j in &junctions {
        let sig = sig_near(j.p);
        let maxr = j.arms.iter().map(|a| a.rank).max().unwrap_or(0);
        for a in &j.arms {
            if a.w < 4.0 || !(sig || a.rank < maxr) { continue; }
            let nrm = [-a.d[1], a.d[0]];
            let along = |m: f32| [j.p[0] + a.d[0] * m as f64 / k, j.p[1] + a.d[1] * m as f64 / k];
            let sl = along(j.rad + if sig { 4.9 } else { 1.0 });
            let (p0, p1) = ([sl[0] + nrm[0] * 0.1 / k, sl[1] + nrm[1] * 0.1 / k], [sl[0] + nrm[0] * (a.w as f64 / 2.0 - 0.15) / k, sl[1] + nrm[1] * (a.w as f64 / 2.0 - 0.15) / k]);
            if let Some(pp) = path_of(&[&[p0, p1][..]], &to_px, false) { pt.stroke(&pp, [236, 236, 230], None, &stroke(0.5 * pxm, None)); }
            if sig && a.rank >= 4 { gen_zebras.push((along(j.rad + 2.9), a.d, a.w)); }
        }
    }
    // Zebrastreifen: aus footway=crossing-Wegen und highway=crossing-Knoten
    let mut zebras: Vec<([f64; 2], [f64; 2], f32)> = vec![]; // Mitte (Merc), Straßenrichtung, Breite m
    for r in data.roads.iter().filter(|r| r.foot.as_deref() == Some("crossing") && r.pts.len() >= 2) {
        let (a, bq) = (r.pts[0], r.pts[r.pts.len() - 1]);
        let (dx, dy) = (bq[0] - a[0], bq[1] - a[1]);
        let l = dx.hypot(dy).max(1e-6);
        zebras.push(([(a[0] + bq[0]) / 2.0, (a[1] + bq[1]) / 2.0], [-dy / l, dx / l], (l * k) as f32));
    }
    for f in data.furn.iter().filter(|f| f.kind == "crossing") {
        if zebras.iter().any(|z| (z.0[0] - f.p[0]).hypot(z.0[1] - f.p[1]) * k < 6.0) { continue; }
        let mut best = (8.0f64, [1.0, 0.0], 6.0f32);
        for (r, s) in roads.iter().filter(|(_, s)| s.rank >= 3) {
            for w in r.pts.windows(2) {
                let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
                let l2 = dx * dx + dy * dy;
                if l2 < 1e-9 { continue; }
                let t = (((f.p[0] - w[0][0]) * dx + (f.p[1] - w[0][1]) * dy) / l2).clamp(0.0, 1.0);
                let d = ((f.p[0] - w[0][0] - dx * t).hypot(f.p[1] - w[0][1] - dy * t)) * k;
                if d < best.0 { best = (d, [dx / l2.sqrt(), dy / l2.sqrt()], s.w); }
            }
        }
        if best.0 < 8.0 { zebras.push((f.p, best.1, best.2)); }
    }
    for g in gen_zebras {
        if zebras.iter().any(|z| (z.0[0] - g.0[0]).hypot(z.0[1] - g.0[1]) * k < 14.0) { continue; }
        zebras.push(g);
    }
    for (cen, dir, wr) in &zebras {
        let perp = [-dir[1], dir[0]];
        let nb = (wr / 0.9).round().max(3.0) as i32;
        for i in 0..nb {
            let off = ((i as f32 + 0.5) / nb as f32 - 0.5) * wr;
            let c2 = [cen[0] + perp[0] * off as f64 / k, cen[1] + perp[1] * off as f64 / k];
            let (hl, hw) = (1.8 / k, 0.22 / k);
            let pts: Vec<[f64; 2]> = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].iter().map(|(a, bb)| [c2[0] + dir[0] * hl * a + perp[0] * hw * bb, c2[1] + dir[1] * hl * a + perp[1] * hw * bb]).collect();
            if let Some(p) = path_of(&[&pts], &to_px, true) { pt.fill(&p, [236, 236, 228], C_ASPH, FillRule::Winding); }
        }
    }
    let mut rgba = pt.pm.data().to_vec();
    for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
        let nz = ((rnd(i as u64 ^ seed0) - 0.5) * 8.0) as i32;
        for c in 0..3 { px[c] = (px[c] as i32 + nz).clamp(0, 255) as u8; }
    }
    let (ground_rgba, _) = with_mips(&rgba, TEX as usize);
    let class_map: Vec<u8> = pt.cm.data().chunks_exact(4).map(|p| p[0]).collect();

    // ---- Kontext/Datenstrukturen für Details
    let mut walls = MeshBuf::default();
    let mut plain = MeshBuf::default();
    let mut paving = MeshBuf::default();
    let mut puddles = MeshBuf::default();
    let mut colliders = vec![];
    let mut labels = vec![];
    let mut lamps: Vec<[f32; 3]> = vec![];
    let inside_tile = |p: V2| p[0].abs() < half && p[1].abs() < half;

    // Gebäudezentren (für „städtisch?“-Heuristik)
    let mut bgrid: HashMap<(i32, i32), u32> = HashMap::new();
    for bl in data.buildings.iter().filter(|b| !b.part) {
        let l = loc(bl.poly.outer[0]);
        *bgrid.entry(((l[0] / 40.0).floor() as i32, (l[1] / 40.0).floor() as i32)).or_default() += 1;
    }
    let urban = |p: V2| -> bool {
        let (cx, cz) = ((p[0] / 40.0).floor() as i32, (p[1] / 40.0).floor() as i32);
        let mut s = 0;
        for dx in -1..=1 { for dz in -1..=1 { s += bgrid.get(&(cx + dx, cz + dz)).copied().unwrap_or(0); } }
        s >= 3
    };

    // ---- Gebäude
    let parts: Vec<([f64; 4], [f64; 2])> = data.buildings.iter().filter(|b| b.part).map(|b| { let bb = bbox_of(&b.poly.outer); (bb, [(bb[0] + bb[2]) / 2.0, (bb[1] + bb[3]) / 2.0]) }).collect();
    let wl_rings: Vec<Vec<V2>> = data.buildings.iter().filter(|b| !b.part && is_windowless(b)).map(|b| b.poly.outer.iter().map(|p| loc(*p)).collect()).collect();
    let part_wl = |bl: &Building| -> bool {
        if !bl.part || wl_rings.is_empty() || bl.poly.outer.is_empty() { return false; }
        let n = bl.poly.outer.len() as f32;
        let c = bl.poly.outer.iter().map(|p| loc(*p)).fold([0.0f32; 2], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n]);
        wl_rings.iter().any(|r| pip(c, r))
    };
    let shop_pts: Vec<V2> = data.pois.iter().filter(|p| !p.major).map(|p| loc(p.p)).collect();
    for bl in data.buildings.iter().filter(|b| b.own) {
        if !bl.part {
            let bb = bbox_of(&bl.poly.outer);
            if parts.iter().any(|(pb, pc)| pb[0] >= bb[0] && pb[2] <= bb[2] && pb[1] >= bb[1] && pb[3] <= bb[3] && point_in_ring(*pc, &bl.poly.outer)) { continue; }
        }
        add_building(bl, &loc, &h_loc, &mut walls, &mut plain, &mut colliders, &mut labels, &shop_pts, part_wl(bl));
    }

    // ---- Straßen lokal + Knoten-Grad (für Gehweg-Unterbrechungen an Kreuzungen)
    struct LRoad<'a> { r: &'a Road, s: RStyle, pts: Vec<V2> }
    let lroads: Vec<LRoad> = road_list.iter().filter(|r| !r.tunnel).filter(|r| r.foot.as_deref() != Some("crossing")).filter_map(|r| road_style(r).map(|s| LRoad { r, s, pts: dedupe_line(r.pts.iter().map(|p| loc(*p)).collect()) })).filter(|lr| lr.pts.len() >= 2).collect();
    let key_of = |p: V2| ((p[0] * 50.0).round() as i32, (p[1] * 50.0).round() as i32);
    let mut node_deg: HashMap<(i32, i32), (u32, f32)> = HashMap::new();
    for lr in lroads.iter().filter(|lr| lr.s.rank >= 3) {
        let n = lr.pts.len();
        for (i, p) in lr.pts.iter().enumerate() {
            let e = node_deg.entry(key_of(*p)).or_default();
            e.0 += if i == 0 || i == n - 1 { 1 } else { 2 };
            e.1 = e.1.max(lr.s.w / 2.0);
        }
    }
    // Vorhandene Bäume/Laternen/Gehwege (um Doppeltes zu vermeiden)
    let mapped_lamps = data.furn.iter().filter(|f| f.kind == "street_lamp").count();
    let mut tgrid: HashMap<(i32, i32), u32> = HashMap::new();
    for t in &data.trees { let l = loc(*t); *tgrid.entry(((l[0] / 10.0).floor() as i32, (l[1] / 10.0).floor() as i32)).or_default() += 1; }
    let tree_near = |p: V2| { let (cx, cz) = ((p[0] / 10.0).floor() as i32, (p[1] / 10.0).floor() as i32); (-1..=1).any(|dx| (-1..=1).any(|dz| tgrid.contains_key(&(cx + dx, cz + dz)))) };
    let mut sgrid: HashMap<(i32, i32), u32> = HashMap::new();
    let sidewalk_ways: Vec<&LRoad> = lroads.iter().filter(|lr| lr.r.foot.as_deref() == Some("sidewalk")).collect();
    for lr in &sidewalk_ways { for sm in resample(&lr.pts, 4.0) { *sgrid.entry(((sm.p[0] / 12.0).floor() as i32, (sm.p[1] / 12.0).floor() as i32)).or_default() += 1; } }
    let sw_near = |p: V2| { let (cx, cz) = ((p[0] / 12.0).floor() as i32, (p[1] / 12.0).floor() as i32); (-1..=1).any(|dx| (-1..=1).any(|dz| sgrid.contains_key(&(cx + dx, cz + dz)))) };

    let kerb_c = lin([172, 170, 164]);
    let pave_c = lin([168, 164, 156]);
    let mut n_trees = 0usize;
    let mut n_cars = 0usize;
    let mut n_pud = 0usize;
    let mut furn_t = 0usize;
    let mut tree_fn = |plain: &mut MeshBuf, p: V2, seed: u64, h: f32| {
        let y = h_loc(p[0], p[1]);
        let r = h * (0.2 + rnd(seed + 1) * 0.08);
        let g = [(58.0 + rnd(seed + 2) * 40.0) as u8, (100.0 + rnd(seed + 3) * 46.0) as u8, (44.0 + rnd(seed + 4) * 22.0) as u8];
        add_tree(plain, [p[0], y, p[1]], h, r, g, true, true);
    };

    for (ri, lr) in lroads.iter().enumerate() {
        let (r, s) = (lr.r, &lr.s);
        let rid = hash(seed0 ^ (ri as u64 + 1) * 7919);
        let pts = &lr.pts;
        let smp = resample(pts, 3.0);
        if smp.len() < 2 { continue; }
        let total = smp.last().unwrap().s;
        // Gehweg-Unterbrechungen an Kreuzungen
        let mut cuts: Vec<(f32, f32)> = vec![];
        {
            let mut st = 0.0;
            for (i, p) in pts.iter().enumerate() {
                if i > 0 { st += (p[0] - pts[i - 1][0]).hypot(p[1] - pts[i - 1][1]); }
                if let Some(&(deg, hw)) = node_deg.get(&key_of(*p)) { if deg >= 3 && s.rank >= 3 { let g = hw.max(s.w / 2.0) + 1.8; cuts.push((st - g, st + g)); } }
            }
        }
        let cut = |st: f32| cuts.iter().any(|c| st > c.0 && st < c.1);
        let wants_walk = matches!(r.kind.as_str(), "primary" | "secondary" | "tertiary" | "unclassified" | "residential" | "living_street");
        let urb = smp.iter().step_by(4).any(|sm| urban(sm.p));
        let mapped_sw = smp.iter().step_by(3).filter(|sm| sw_near(sm.p)).count() * 3 > smp.len();
        let tag = r.sidewalk.as_deref().unwrap_or("");
        let (mut left, mut right) = (false, false);
        if wants_walk && !mapped_sw {
            match tag {
                "both" | "yes" => { left = true; right = true; }
                "left" => left = true,
                "right" => right = true,
                "no" | "none" | "separate" => {}
                _ => { if urb { left = true; right = true; } }
            }
        }
        let hw = s.w / 2.0;
        for (side, on) in [(1.0f32, left), (-1.0f32, right)] {
            if !on { continue; }
            let (d0, d1) = (hw + 0.02, hw + 2.2);
            raised_strip(&mut paving, &smp, side * d0, side * d1, &cut, &h_loc, kerb_c, pave_c);
            let sdir = if side > 0.0 { 1u64 } else { 2 };
            // Parkende Autos (parallel zum Bordstein)
            let park = if side > 0.0 { r.park_l.as_deref() } else { r.park_r.as_deref() };
            let park_default = matches!(r.kind.as_str(), "residential" | "living_street" | "unclassified" | "tertiary") && urb && park.is_none();
            let park_on = match park { Some("no" | "no_parking" | "no_stopping" | "separate" | "none") => false, Some(_) => true, None => park_default };
            if park_on {
                let mut st = 5.0;
                while st < total - 5.0 && n_cars < 90 {
                    let q = at(&smp, st);
                    let sd = hash(rid ^ (st as u64) * 31 ^ sdir);
                    let off = (hw - 1.15).max(1.0) * side;
                    let cp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                    if !cut(st) && !cut(st - 2.5) && !cut(st + 2.5) && rnd(sd) < 0.42 && inside_tile(cp) {
                        add_car(&mut plain, cp, h_loc(cp[0], cp[1]), (-q.t[1]).atan2(q.t[0]) + 0.0, sd, &mut colliders);
                        n_cars += 1;
                    }
                    st += 6.2 + rnd(sd + 5) * 1.0;
                }
            }
            // Laternen (nur wenn OSM nichts kennt)
            if mapped_lamps < 4 && !r.lit_no {
                let mut st = 8.0 + rnd(rid + sdir) * 20.0;
                while st < total - 4.0 {
                    let q = at(&smp, st);
                    let off = (d0 + 0.45) * side;
                    let lp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                    if !cut(st) && inside_tile(lp) && (side > 0.0) == (sdir == 1 && rnd(rid) < 0.5 || sdir == 2 && rnd(rid) >= 0.5) {
                        add_lamp(&mut plain, [lp[0], h_loc(lp[0], lp[1]) + 0.12, lp[1]], (-q.t[1] * -side).atan2(q.t[0] * -side), &mut lamps, 0.0);
                    }
                    st += 30.0 + rnd(rid + st as u64) * 8.0;
                }
            }
            // Mülleimer
            let mut st = 20.0 + rnd(rid + 99 + sdir) * 60.0;
            while st < total - 6.0 {
                let q = at(&smp, st);
                let off = (d0 + 0.55) * side;
                let bp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                if !cut(st) && inside_tile(bp) { add_bin(&mut plain, [bp[0], h_loc(bp[0], bp[1]) + 0.12, bp[1]], hash(rid ^ st as u64)); }
                st += 75.0 + rnd(rid + st as u64) * 50.0;
            }
            // Straßenbäume
            let mut st = 6.0 + rnd(rid + 7 + sdir) * 8.0;
            while st < total - 4.0 && n_trees < 160 {
                let q = at(&smp, st);
                let off = (d0 + 1.3) * side;
                let tp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                let sd = hash(rid ^ (st as u64 + 1000) ^ sdir);
                if !cut(st) && !cut(st + 3.0) && !cut(st - 3.0) && inside_tile(tp) && !tree_near(tp) && rnd(sd) < 0.5 && matches!(r.kind.as_str(), "residential" | "tertiary" | "secondary" | "primary" | "unclassified") {
                    tree_fn(&mut plain, tp, sd, 8.0 + rnd(sd + 9) * 6.0);
                    n_trees += 1;
                }
                st += 13.0 + rnd(sd + 3) * 4.0;
            }
            // Pfützen in der Rinne
            let mut st = 4.0 + rnd(rid + 55 + sdir) * 10.0;
            while st < total - 4.0 && n_pud < 140 {
                let q = at(&smp, st);
                let sd = hash(rid ^ (st as u64 + 5000) ^ sdir);
                if rnd(sd) < 0.35 {
                    let off = (hw - 0.45) * side;
                    let pp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                    if inside_tile(pp) && !cut(st) { add_puddle(&mut puddles, pp, 1.0 + rnd(sd + 1) * 2.8, 0.35 + rnd(sd + 2) * 0.25, (-q.t[1]).atan2(q.t[0]), rnd(sd + 3) * 0.6, sd, &h_loc); n_pud += 1; }
                }
                st += 11.0 + rnd(sd + 4) * 9.0;
            }
        }
        // Pfützen auf der Fahrbahn
        if s.rank >= 3 && s.class != C_GRAVEL {
            let mut st = 6.0 + rnd(rid + 3) * 12.0;
            while st < total - 4.0 && n_pud < 140 {
                let q = at(&smp, st);
                let sd = hash(rid ^ (st as u64 + 9000));
                if rnd(sd) < 0.4 {
                    let off = (rnd(sd + 1) - 0.5) * (s.w - 1.6);
                    let pp = [q.p[0] - q.t[1] * off, q.p[1] + q.t[0] * off];
                    if inside_tile(pp) { add_puddle(&mut puddles, pp, 0.6 + rnd(sd + 2) * 1.6, 0.5 + rnd(sd + 3) * 0.5, rnd(sd + 4) * 3.14, 0.25 + rnd(sd + 5) * 0.65, sd, &h_loc); n_pud += 1; }
                }
                st += 15.0 + rnd(sd + 6) * 25.0;
            }
        }
        // Wege/Pfade: unbefestigt -> größere Pfützen
        if s.class == C_GRAVEL && s.rank <= 2 {
            let mut st = 8.0;
            while st < total - 4.0 && n_pud < 140 {
                let q = at(&smp, st);
                let sd = hash(rid ^ (st as u64 + 777));
                if rnd(sd) < 0.3 { let pp = q.p; if inside_tile(pp) { add_puddle(&mut puddles, pp, 0.7 + rnd(sd + 1) * 1.2, 0.4, (-q.t[1]).atan2(q.t[0]), rnd(sd + 2) * 0.5, sd, &h_loc); n_pud += 1; } }
                st += 25.0 + rnd(sd + 3) * 30.0;
            }
        }
    }
    // Gemappte Gehwege (footway=sidewalk) als erhöhte Streifen
    for lr in &sidewalk_ways {
        let smp = resample(&lr.pts, 3.0);
        if smp.len() < 2 { continue; }
        let wd = lr.r.width.unwrap_or(2.0).clamp(1.2, 4.0);
        raised_strip(&mut paving, &smp, -wd / 2.0, wd / 2.0, &|_| false, &h_loc, kerb_c, pave_c);
    }

    // ---- Punktobjekte aus OSM
    for f in &data.furn {
        let l = loc(f.p);
        if !inside_tile(l) { continue; }
        let y = h_loc(l[0], l[1]);
        let sd = hash(f.p[0].to_bits() ^ f.p[1].to_bits());
        let yaw = f.dir.map(|d| -d.to_radians()).unwrap_or(rnd(sd) * 6.28);
        furn_t += 1;
        match f.kind.as_str() {
            "waste_basket" | "waste_disposal" => add_bin(&mut plain, [l[0], y, l[1]], sd),
            "bench" => add_bench(&mut plain, [l[0], y, l[1]], yaw),
            "recycling" => {
                for (i, c) in [[52u8, 120, 70], [224, 224, 220], [60, 100, 170]].iter().enumerate() {
                    add_box(&mut plain, [l[0] + i as f32 * 1.3, y, l[1]], [1.1, 1.5, 1.1], yaw, tcol(*c, P_METAL, rnd(sd + i as u64)));
                }
            }
            "street_lamp" => add_lamp(&mut plain, [l[0], y, l[1]], yaw, &mut lamps, 0.0),
            "hydrant" => { add_cyl(&mut plain, [l[0], y, l[1]], 0.1, 0.7, 8, tcol([170, 40, 36], P_METAL, 0.3)); add_cyl(&mut plain, [l[0], y + 0.7, l[1]], 0.12, 0.08, 8, tcol([170, 40, 36], P_METAL, 0.3)); }
            "post_box" => add_box(&mut plain, [l[0], y, l[1]], [0.5, 1.05, 0.42], yaw, tcol([240, 200, 20], P_METAL, 0.2)),
            "telephone" => add_box(&mut plain, [l[0], y, l[1]], [0.8, 2.2, 0.8], yaw, tcol([200, 20, 120], P_METAL, 0.4)),
            "cabinet" => add_box(&mut plain, [l[0], y, l[1]], [0.7, 1.3, 0.35], yaw, tcol([150, 154, 150], P_METAL, 0.1)),
            "bollard" => add_cyl(&mut plain, [l[0], y, l[1]], 0.08, 0.95, 8, tcol([70, 72, 76], P_METAL, 0.5)),
            "flagpole" => add_cyl(&mut plain, [l[0], y, l[1]], 0.06, 9.0, 6, tcol([200, 200, 200], P_METAL, 0.5)),
            "bike_parking" => for i in 0..4 { add_box(&mut plain, [l[0] + (i as f32 - 1.5) * 0.7, y, l[1]], [0.04, 0.8, 0.5], yaw, tcol([170, 172, 176], P_METAL, 0.2)); },
            "water" | "fountain" => add_cyl(&mut plain, [l[0], y, l[1]], 0.18, 1.0, 8, tcol([110, 118, 120], P_METAL, 0.2)),
            "bus_stop" | "shelter" => {
                add_cyl(&mut plain, [l[0], y, l[1]], 0.04, 3.0, 6, tcol([220, 200, 30], P_METAL, 0.2));
                add_box(&mut plain, [l[0], y + 2.5, l[1]], [0.04, 0.5, 0.5], yaw + 1.57, tcol([240, 210, 40], P_METAL, 0.2));
                if f.kind == "shelter" || sd % 3 == 0 {
                    add_box(&mut plain, [l[0] + 1.6 * yaw.cos(), y + 2.35, l[1] - 1.6 * yaw.sin()], [3.0, 0.08, 1.5], yaw, tcol([70, 76, 82], P_METAL, 0.3));
                    add_box(&mut plain, [l[0] + 1.6 * yaw.cos() - 0.7 * yaw.sin(), y, l[1] - 1.6 * yaw.sin() - 0.7 * yaw.cos()], [3.0, 2.35, 0.04], yaw, tcol([150, 170, 178], P_GLASS, 0.3));
                }
            }
            "traffic_signals" => {
                add_cyl(&mut plain, [l[0], y, l[1]], 0.07, 3.6, 8, tcol([88, 92, 96], P_METAL, 0.3));
                add_box(&mut plain, [l[0], y + 2.4, l[1]], [0.3, 0.9, 0.3], yaw, tcol([38, 40, 44], P_METAL, 0.3));
                for (i, c) in [[210u8, 40, 30], [220, 170, 30], [40, 190, 80]].iter().enumerate() { add_box(&mut plain, [l[0], y + 3.0 - i as f32 * 0.27, l[1] + 0.16], [0.16, 0.16, 0.03], yaw, tcol(*c, P_LAMP, 0.9)); }
            }
            "stop" | "give_way" => {
                add_cyl(&mut plain, [l[0], y, l[1]], 0.04, 2.3, 6, tcol([150, 152, 156], P_METAL, 0.2));
                add_cyl(&mut plain, [l[0], y + 2.3, l[1]], 0.3, 0.03, 8, tcol(if f.kind == "stop" { [190, 30, 30] } else { [220, 220, 220] }, P_METAL, 0.8));
            }
            _ => furn_t -= 1,
        }
    }

    // ---- Parkplätze: Autos im Raster, Parkplatz-Pfützen
    for a in data.areas.iter().filter(|a| a.kind == "parking") {
        let ring: Vec<V2> = a.poly.outer.iter().map(|p| loc(*p)).collect();
        if ring.len() < 3 { continue; }
        let (mut ang, mut bl) = (0.0f32, 0.0f32);
        for i in 0..ring.len() { let (p, q) = (ring[i], ring[(i + 1) % ring.len()]); let l = (q[0] - p[0]).hypot(q[1] - p[1]); if l > bl { bl = l; ang = (q[1] - p[1]).atan2(q[0] - p[0]); } }
        let (ca, sa) = (ang.cos(), ang.sin());
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &ring { let u = [p[0] * ca + p[1] * sa, -p[0] * sa + p[1] * ca]; mn = [mn[0].min(u[0]), mn[1].min(u[1])]; mx = [mx[0].max(u[0]), mx[1].max(u[1])]; }
        let mut v = mn[1] + 2.0;
        let mut row = 0;
        while v < mx[1] - 2.0 && n_cars < 90 {
            let mut u = mn[0] + 1.5;
            while u < mx[0] - 1.5 {
                let p = [u * ca - v * sa, u * sa + v * ca];
                let sd = hash(seed0 ^ ((u * 10.0) as i64 as u64) ^ ((v * 10.0) as i64 as u64) << 20);
                if pip(p, &ring) && inside_tile(p) && rnd(sd) < 0.5 {
                    add_car(&mut plain, p, h_loc(p[0], p[1]), -ang - std::f32::consts::FRAC_PI_2 + if rnd(sd + 2) < 0.5 { 0.0 } else { 0.05 }, sd, &mut colliders);
                    n_cars += 1;
                }
                u += 2.6;
            }
            v += if row % 2 == 0 { 5.0 } else { 6.5 };
            row += 1;
        }
        let c = ring.iter().fold([0.0f32; 2], |s, p| [s[0] + p[0], s[1] + p[1]]);
        let c = [c[0] / ring.len() as f32, c[1] / ring.len() as f32];
        if pip(c, &ring) && inside_tile(c) && n_pud < 160 { add_puddle(&mut puddles, c, 2.0, 0.6, ang, 0.4, hash(seed0 ^ 4242), &h_loc); n_pud += 1; }
    }

    // ---- Bänke in Parks
    for a in data.areas.iter().filter(|a| a.kind == "park") {
        let ring: Vec<V2> = a.poly.outer.iter().map(|p| loc(*p)).collect();
        if ring.len() < 3 { continue; }
        let area = signed_area(&ring).abs();
        let cnt = ((area / 2500.0) as usize).min(5);
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &ring { mn = [mn[0].min(p[0]), mn[1].min(p[1])]; mx = [mx[0].max(p[0]), mx[1].max(p[1])]; }
        for i in 0..cnt * 4 {
            if i >= cnt * 4 { break; }
            let sd = hash(seed0 ^ (ring[0][0].to_bits() as u64) ^ i as u64 * 7);
            let p = [mn[0] + rnd(sd) * (mx[0] - mn[0]), mn[1] + rnd(sd + 1) * (mx[1] - mn[1])];
            if pip(p, &ring) && inside_tile(p) && furn_t < 400 { add_bench(&mut plain, [p[0], h_loc(p[0], p[1]), p[1]], rnd(sd + 2) * 6.28); furn_t += 1; if i / 4 >= cnt { break; } }
        }
    }

    // ---- Zäune, Mauern, Hecken
    for br in &data.barriers {
        let pts = dedupe_line(br.pts.iter().map(|p| loc(*p)).collect());
        let smp = resample(&pts, 2.5);
        for wv in smp.windows(2) {
            let (a, bq) = (wv[0].p, wv[1].p);
            if !inside_tile(a) && !inside_tile(bq) { continue; }
            let (ya, yb) = (h_loc(a[0], a[1]), h_loc(bq[0], bq[1]));
            match br.kind.as_str() {
                "hedge" => { let h = br.height.unwrap_or(1.5); add_beam(&mut plain, [a[0], ya, a[1]], [bq[0], yb, bq[1]], 0.8, h, tcol([60, 96, 50], P_FOLIAGE, rnd(hash(a[0].to_bits() as u64)))); }
                "wall" | "retaining_wall" | "city_wall" => {
                    let h = br.height.unwrap_or(if br.kind == "wall" { 1.8 } else { 2.5 });
                    add_beam(&mut plain, [a[0], ya - 0.2, a[1]], [bq[0], yb - 0.2, bq[1]], 0.3, h + 0.2, tcol(if br.kind == "wall" { [190, 176, 150] } else { [150, 146, 140] }, P_MASONRY, 0.5));
                    push_wall_collider(&mut colliders, a, bq, 0.3);
                }
                _ => {
                    let h = br.height.unwrap_or(1.2);
                    let col = tcol([62, 84, 70], P_METAL, 0.4);
                    add_beam(&mut plain, [a[0], ya, a[1]], [a[0], ya, a[1]], 0.06, h, col);
                    add_box(&mut plain, [a[0], ya, a[1]], [0.07, h, 0.07], 0.0, col);
                    add_beam(&mut plain, [a[0], ya + h * 0.85, a[1]], [bq[0], yb + h * 0.85, bq[1]], 0.03, 0.03, col);
                    add_beam(&mut plain, [a[0], ya + h * 0.3, a[1]], [bq[0], yb + h * 0.3, bq[1]], 0.03, 0.03, col);
                    add_beam(&mut plain, [a[0], ya + h * 0.35, a[1]], [bq[0], yb + h * 0.8, bq[1]], 0.01, 0.4 * h, tcol([90, 100, 96], P_METAL, 0.1));
                    push_wall_collider(&mut colliders, a, bq, 0.1);
                }
            }
        }
    }

    // ---- Bahnübergänge: Position, Straßenrichtung/-breite, Schienenrichtung
    struct Lc { p: V2, rw: f32, rt: V2, tt: V2, half: f32 }
    let mut lcs: Vec<Lc> = Vec::new();
    {
        let rail_lines: Vec<Vec<V2>> = data.lines.iter().filter(|l| matches!(l.kind.as_str(), "rail:rail" | "rail:light_rail" | "rail:narrow_gauge")).map(|l| dedupe_line(l.pts.iter().map(|p| loc(*p)).collect())).collect();
        for f in data.furn.iter().filter(|f| f.kind == "level_crossing") {
            let p = loc(f.p);
            if !inside_tile(p) { continue; }
            let mut best: Option<(f32, f32, V2)> = None;
            for lr in lroads.iter().filter(|lr| lr.s.w >= 3.0 && !lr.r.bridge && !matches!(lr.r.kind.as_str(), "footway" | "path" | "cycleway" | "steps" | "pedestrian")) {
                for sg in lr.pts.windows(2) {
                    let (a, b2) = (sg[0], sg[1]);
                    let (dx, dz) = (b2[0] - a[0], b2[1] - a[1]);
                    let l2 = (dx * dx + dz * dz).max(1e-6);
                    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dz) / l2).clamp(0.0, 1.0);
                    let d = (a[0] + t * dx - p[0]).hypot(a[1] + t * dz - p[1]);
                    if best.is_none_or(|bb| d < bb.0) { best = Some((d, lr.s.w, [dx / l2.sqrt(), dz / l2.sqrt()])); }
                }
            }
            let Some((d, rw, tt)) = best else { continue };
            if d > 8.0 { continue; }
            let mut rbest: Option<(f32, V2)> = None;
            for rl in &rail_lines {
                for sg in rl.windows(2) {
                    let (a, b2) = (sg[0], sg[1]);
                    let (dx, dz) = (b2[0] - a[0], b2[1] - a[1]);
                    let l2 = (dx * dx + dz * dz).max(1e-6);
                    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dz) / l2).clamp(0.0, 1.0);
                    let dd = (a[0] + t * dx - p[0]).hypot(a[1] + t * dz - p[1]);
                    if rbest.is_none_or(|bb| dd < bb.0) { rbest = Some((dd, [dx / l2.sqrt(), dz / l2.sqrt()])); }
                }
            }
            let Some((rd, rt)) = rbest else { continue };
            if rd > 6.0 { continue; }
            let sin = (tt[0] * rt[1] - tt[1] * rt[0]).abs().max(0.35);
            lcs.push(Lc { p, rw, rt, tt, half: (rw / sin / 2.0 + 0.6).min(14.0) });
        }
    }
    if std::env::var("D3D_DEBUG").is_ok() && !lcs.is_empty() { eprintln!("BAHNUEBERGANG {} (Tile {},{}) bei {:?}", lcs.len(), key.x, key.y, lcs[0].p); }
    let in_lc = |q: V2| lcs.iter().any(|lc| (q[0] - lc.p[0]).hypot(q[1] - lc.p[1]) < lc.half + 0.4);

    // ---- Schienen (3D) + Schwellen
    let mut rail_budget = 6000usize;
    for l in data.lines.iter().filter(|l| l.kind.starts_with("rail:") && l.kind != "rail:tram") {
        let pts = dedupe_line(l.pts.iter().map(|p| loc(*p)).collect());
        let smp = resample(&pts, 1.6);
        for wv in smp.windows(2) {
            let (a, bq) = (&wv[0], &wv[1]);
            if !inside_tile(a.p) || rail_budget == 0 { continue; }
            rail_budget -= 1;
            let ya = h_loc(a.p[0], a.p[1]);
            let yb = h_loc(bq.p[0], bq.p[1]);
            let nrm = [-a.t[1], a.t[0]];
            let flush = in_lc(a.p);
            for sgn in [-0.7175f32, 0.7175] {
                let pa = [a.p[0] + nrm[0] * sgn, a.p[1] + nrm[1] * sgn];
                let pb = [bq.p[0] + nrm[0] * sgn, bq.p[1] + nrm[1] * sgn];
                if flush { add_beam(&mut plain, [pa[0], ya + 0.05, pa[1]], [pb[0], yb + 0.05, pb[1]], 0.07, 0.04, tcol([120, 116, 110], P_METAL, 0.2)); }
                else { add_beam(&mut plain, [pa[0], ya + 0.17, pa[1]], [pb[0], yb + 0.17, pb[1]], 0.07, 0.15, tcol([120, 116, 110], P_METAL, 0.2)); }
            }
            if !flush {
                let yaw = (-a.t[1]).atan2(a.t[0]);
                add_box(&mut plain, [a.p[0], ya + 0.05, a.p[1]], [0.26, 0.13, 2.6], yaw + 0.0, tcol([110, 104, 98], P_MASONRY, rnd(a.s as u64)));
            }
        }
    }
    // Übergang: Betonplatten, Schranken, Andreaskreuze
    for lc in &lcs {
        let y = h_loc(lc.p[0], lc.p[1]);
        let slab = tcol([66, 66, 68], P_MASONRY, 0.5);
        let rn = [-lc.rt[1], lc.rt[0]];
        let c = |a: f32, bq: f32, dy: f32| [lc.p[0] + lc.rt[0] * a + rn[0] * bq, y + dy, lc.p[1] + lc.rt[1] * a + rn[1] * bq];
        plain.quad([c(-lc.half, -1.75, 0.045), c(lc.half, -1.75, 0.045), c(lc.half, 1.75, 0.045), c(-lc.half, 1.75, 0.045)], [0.0, 1.0, 0.0], slab);
        let tn = [-lc.tt[1], lc.tt[0]];
        let white = tcol([238, 238, 234], P_CARPAINT, 0.2);
        let red = tcol([188, 24, 28], P_CARPAINT, 0.2);
        let grey = tcol([70, 72, 76], P_METAL, 0.2);
        for e in [-1.0f32, 1.0] {
            let d = lc.half.max(3.2) + 2.2;
            let side = -e;
            let post = [lc.p[0] + lc.tt[0] * e * d + tn[0] * side * (lc.rw / 2.0 + 0.9), lc.p[1] + lc.tt[1] * e * d + tn[1] * side * (lc.rw / 2.0 + 0.9)];
            let py = h_loc(post[0], post[1]) + 0.1;
            add_box(&mut plain, [post[0], py, post[1]], [0.3, 1.2, 0.3], 0.0, white);
            for i in 0..7 { add_box(&mut plain, [post[0], py + 1.2 + i as f32 * 0.55, post[1]], [0.09, 0.55, 0.09], 0.0, if i % 2 == 0 { red } else { white }); }
            // Andreaskreuz
            let sp = [post[0] + tn[0] * side * 1.3, post[1] + tn[1] * side * 1.3];
            let sy = h_loc(sp[0], sp[1]) + 0.1;
            add_cyl(&mut plain, [sp[0], sy, sp[1]], 0.04, 2.6, 6, grey);
            let nrm_f = [lc.tt[0] * e, 0.0, lc.tt[1] * e];
            let cen = [sp[0] + lc.tt[0] * e * 0.06, sy + 2.35, sp[1] + lc.tt[1] * e * 0.06];
            for sgn in [-1.0f32, 1.0] {
                let ax = [(tn[0] * 0.7071), 0.7071 * sgn, tn[1] * 0.7071];
                let pr = [-tn[0] * 0.7071 * sgn, 0.7071, -tn[1] * 0.7071 * sgn];
                for (w, len, col, off) in [(0.2f32, 1.5f32, red, 0.0f32), (0.12, 1.4, white, 0.012)] {
                    let o = [nrm_f[0] * off, 0.0, nrm_f[2] * off];
                    let q = |a: f32, bq: f32| [cen[0] + ax[0] * a + pr[0] * bq + o[0], cen[1] + ax[1] * a + pr[1] * bq, cen[2] + ax[2] * a + pr[2] * bq + o[2]];
                    plain.quad([q(-len / 2.0, -w / 2.0), q(len / 2.0, -w / 2.0), q(len / 2.0, w / 2.0), q(-len / 2.0, w / 2.0)], nrm_f, col);
                }
            }
        }
    }

    // ---- Bäume (OSM) + Wald-/Parkstreuung
    for (i, t) in data.trees.iter().enumerate() {
        let l = loc(*t);
        if inside_tile(l) { let sd = hash(i as u64 + seed0); tree_fn(&mut plain, l, sd, 6.0 + rnd(sd) * 9.0); }
    }
    let mut count = 0usize;
    'outer: for a in data.areas.iter().filter(|a| a.kind == "forest" || a.kind == "park") {
        let sp = if a.kind == "forest" { 9.0 } else { 18.0 } / k;
        let bb = bbox_of(&a.poly.outer);
        let (x0, x1, y0, y1) = (bb[0].max(b[0]), bb[2].min(b[2]), bb[1].max(b[1]), bb[3].min(b[3]));
        let mut gy = (y0 / sp).floor() * sp;
        while gy < y1 {
            let mut gx = (x0 / sp).floor() * sp;
            while gx < x1 {
                let sd = hash((gx / sp) as i64 as u64 * 73856093 ^ (gy / sp) as i64 as u64 * 19349663);
                let p = [gx + rnd(sd) as f64 * sp, gy + rnd(sd + 1) as f64 * sp];
                if p[0] > b[0] && p[0] < b[2] && p[1] > b[1] && p[1] < b[3] && point_in_ring(p, &a.poly.outer) && !a.poly.holes.iter().any(|h| point_in_ring(p, h)) {
                    let l = loc(p);
                    let y = h_loc(l[0], l[1]);
                    let h = 6.0 + rnd(sd) * 9.0;
                    let r = h * (0.22 + rnd(sd + 1) * 0.1);
                    let g = [(52.0 + rnd(sd + 2) * 40.0) as u8, (96.0 + rnd(sd + 3) * 50.0) as u8, (44.0 + rnd(sd + 4) * 24.0) as u8];
                    add_tree(&mut plain, [l[0], y, l[1]], h, r, g, false, rnd(sd + 5) < 0.55);
                    count += 1;
                    if count > 1800 { break 'outer; }
                }
                gx += sp;
            }
            gy += sp;
        }
    }



    // ---- Tunnelportale: Rampenwände + Portalwand mit dunkler Öffnung
    {
        let conc = tcol([156, 154, 148], P_MASONRY, 0.3);
        let dark = tcol([6, 6, 8], P_RUBBER, 0.2);
        for rp in &ramps {
            let smp = resample(&rp.pts, 2.0);
            if smp.len() < 2 { continue; }
            let off = rp.w / 2.0 + 1.6;
            let dep = |s: f32| rp.d * (s / rp.ls).clamp(0.0, 1.0);
            for side in [-1.0f32, 1.0] {
                for pr in smp.windows(2) {
                    let (a, b2) = (&pr[0], &pr[1]);
                    let pa = [a.p[0] - a.t[1] * off * side, a.p[1] + a.t[0] * off * side];
                    let pb = [b2.p[0] - b2.t[1] * off * side, b2.p[1] + b2.t[0] * off * side];
                    let (ya, yb) = (h_loc(pa[0], pa[1]), h_loc(pb[0], pb[1]));
                    let (ta, tb) = (ya + dep(a.s) + 0.25, yb + dep(b2.s) + 0.25);
                    let inward = [a.t[1] * side, 0.0, -a.t[0] * side];
                    plain.quad([[pa[0], ya, pa[1]], [pb[0], yb, pb[1]], [pb[0], tb, pb[1]], [pa[0], ta, pa[1]]], inward, conc);
                    let cap = 0.35 * side;
                    let (qa, qb) = ([pa[0] - a.t[1] * cap, pa[1] + a.t[0] * cap], [pb[0] - b2.t[1] * cap, pb[1] + b2.t[0] * cap]);
                    plain.quad([[pa[0], ta, pa[1]], [pb[0], tb, pb[1]], [qb[0], tb, qb[1]], [qa[0], ta, qa[1]]], [0.0, 1.0, 0.0], conc);
                }
            }
            let e = smp.last().unwrap();
            let yb = h_loc(e.p[0], e.p[1]);
            let (nx, nz) = (-e.t[1], e.t[0]);
            let hw = off + 0.35;
            let top = yb + rp.d + 1.4;
            let q = |lat: f32, y: f32, fwd: f32| [e.p[0] + nx * lat + e.t[0] * fwd, y, e.p[1] + nz * lat + e.t[1] * fwd];
            let face = [-e.t[0], 0.0, -e.t[1]];
            plain.quad([q(-hw, yb, 0.0), q(hw, yb, 0.0), q(hw, top, 0.0), q(-hw, top, 0.0)], face, conc);
            let ow = rp.w / 2.0 + 0.2;
            plain.quad([q(-ow, yb, -0.05), q(ow, yb, -0.05), q(ow, yb + 4.6, -0.05), q(-ow, yb + 4.6, -0.05)], face, dark);
            // Portalrahmen
            for sgn in [-1.0f32, 1.0] {
                plain.quad([q(sgn * ow, yb, -0.08), q(sgn * (ow + 0.5), yb, -0.08), q(sgn * (ow + 0.5), yb + 4.9, -0.08), q(sgn * ow, yb + 4.9, -0.08)], face, conc);
            }
            plain.quad([q(-ow - 0.5, yb + 4.6, -0.08), q(ow + 0.5, yb + 4.6, -0.08), q(ow + 0.5, yb + 4.95, -0.08), q(-ow - 0.5, yb + 4.95, -0.08)], face, conc);
        }
    }

    // ---- Terrassen / Außengastronomie
    {
        let wood = tcol([112, 84, 58], P_WOOD, 0.3);
        let metal = tcol([48, 50, 54], P_METAL, 0.3);
        let cloth_pal: [[u8; 3]; 5] = [[176, 40, 36], [226, 220, 200], [52, 96, 64], [38, 68, 120], [214, 168, 52]];
        let mut tables: Vec<(V2, u64, bool)> = vec![];
        let b_rings: Vec<Vec<V2>> = data.buildings.iter().filter(|b| !b.part).map(|b| b.poly.outer.iter().map(|p| loc(*p)).collect()).collect();
        for p in &data.pois {
            if !matches!(p.kind.as_str(), "restaurant" | "cafe" | "pub" | "bar" | "fast_food" | "ice_cream" | "biergarten") { continue; }
            let l = loc(p.p);
            let sd = hash((l[0].to_bits() as u64) << 32 | l[1].to_bits() as u64);
            let chance = match p.kind.as_str() { "cafe" | "restaurant" | "ice_cream" | "biergarten" => 0.55, "bar" | "pub" => 0.4, _ => 0.15 };
            let wanted = p.seating.unwrap_or(rnd(sd) < chance);
            if !wanted { continue; }
            // nächste Straße/Fußgängerzone
            let mut best: Option<(f32, V2, f32, V2)> = None;
            for lr in lroads.iter().filter(|lr| lr.s.rank >= 2 && !lr.r.bridge && !lr.r.tunnel) {
                for sgm in lr.pts.windows(2) {
                    let (a, b2) = (sgm[0], sgm[1]);
                    let (dx, dz) = (b2[0] - a[0], b2[1] - a[1]);
                    let l2 = (dx * dx + dz * dz).max(1e-6);
                    let t = (((l[0] - a[0]) * dx + (l[1] - a[1]) * dz) / l2).clamp(0.0, 1.0);
                    let q = [a[0] + t * dx, a[1] + t * dz];
                    let d = (q[0] - l[0]).hypot(q[1] - l[1]);
                    if best.is_none_or(|bb| d < bb.0) { best = Some((d, q, lr.s.w, [dx / l2.sqrt(), dz / l2.sqrt()])); }
                }
            }
            let Some((d, q, w, tan)) = best else { continue };
            if d > 30.0 || d < 1.0 { continue; }
            let u = [(q[0] - l[0]) / d, (q[1] - l[1]) / d];
            let off = (w / 2.0 + 2.3).min(d);
            let c = [q[0] - u[0] * off, q[1] - u[1] * off];
            let n = 2 + (hash(sd + 3) % 3) as usize;
            for i in 0..n {
                let k = i as f32 - (n as f32 - 1.0) / 2.0;
                let tp = [c[0] + tan[0] * k * 2.0, c[1] + tan[1] * k * 2.0];
                if b_rings.iter().any(|r| pip(tp, r)) { continue; }
                tables.push((tp, sd.wrapping_add(i as u64 * 31), rnd(sd + 9 + i as u64) < 0.5));
            }
        }
        for a in data.areas.iter().filter(|a| a.kind == "terrace") {
            let ring: Vec<V2> = a.poly.outer.iter().map(|p| loc(*p)).collect();
            let bb = ring.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |m, p| [m[0].min(p[0]), m[1].min(p[1]), m[2].max(p[0]), m[3].max(p[1])]);
            let mut x = bb[0] + 1.2;
            let mut cnt = 0;
            while x < bb[2] && cnt < 90 {
                let mut z = bb[1] + 1.2;
                while z < bb[3] && cnt < 90 {
                    if pip([x, z], &ring) { tables.push(([x, z], hash((x.to_bits() as u64) << 32 | z.to_bits() as u64), (cnt % 3) == 0)); cnt += 1; }
                    z += 3.2;
                }
                x += 3.2;
            }
        }
        if std::env::var("D3D_DEBUG").is_ok() { if let Some(t) = tables.first() { eprintln!("TERRASSE {} Tische, z.B. bei {:?} (Tile {},{})", tables.len(), t.0, key.x, key.y); } }
        for (tp, sd, umbrella) in tables {
            let y = h_loc(tp[0], tp[1]) + 0.12;
            let base = [tp[0], y, tp[1]];
            add_cyl(&mut plain, base, 0.035, 0.72, 5, metal);
            add_cyl(&mut plain, [base[0], y + 0.72, base[2]], 0.38, 0.035, 10, wood);
            add_cyl(&mut plain, base, 0.2, 0.02, 8, metal);
            let k = 2 + (hash(sd + 5) % 3) as usize;
            for i in 0..k {
                let a = rnd(sd + 40 + i as u64) * 0.5 + i as f32 / k as f32 * std::f32::consts::TAU;
                let cp = [tp[0] + a.cos() * 0.68, tp[1] + a.sin() * 0.68];
                add_box(&mut plain, [cp[0], y, cp[1]], [0.04, 0.44, 0.04], 0.0, metal);
                add_box(&mut plain, [cp[0], y + 0.44, cp[1]], [0.42, 0.04, 0.42], -a, wood);
                let bp = [tp[0] + a.cos() * 0.86, tp[1] + a.sin() * 0.86];
                add_box(&mut plain, [bp[0], y + 0.48, bp[1]], [0.04, 0.4, 0.42], -a, wood);
            }
            if umbrella {
                add_cyl(&mut plain, [base[0], y, base[2]], 0.025, 2.4, 5, metal);
                let cc = cloth_pal[(hash(sd + 7) % 5) as usize];
                let cloth = tcol(cc, P_CARPAINT, 0.4);
                let apex = [base[0], y + 2.75, base[2]];
                for i in 0..8 {
                    let (a0, a1) = (i as f32 / 8.0 * std::f32::consts::TAU, (i + 1) as f32 / 8.0 * std::f32::consts::TAU);
                    let (p0, p1) = ([base[0] + a0.cos() * 1.35, y + 2.3, base[2] + a0.sin() * 1.35], [base[0] + a1.cos() * 1.35, y + 2.3, base[2] + a1.sin() * 1.35]);
                    let am = (a0 + a1) / 2.0;
                    plain.tri([p0, p1, apex], [[0.0; 2]; 3], [am.cos() * 0.5, 1.0, am.sin() * 0.5], cloth);
                }
            }
        }
    }

    // ---- Straßen/Gewässer lokal (Minimap, Straßennamen), POI-Labels
    let road_local = lroads.iter().map(|lr| RoadLocal { pts: lr.pts.clone(), rank: lr.s.rank, name: lr.r.name.clone().or(lr.r.refn.clone()) }).collect();
    let water = data.areas.iter().filter(|a| a.kind == "water").map(|a| a.poly.outer.iter().map(|p| loc(*p)).collect()).collect();
    for p in &data.pois {
        let l = loc(p.p);
        labels.push(LabelB { pos: [l[0], h_loc(l[0], l[1]) + if p.major { 8.0 } else { 3.0 }, l[1]], text: p.name.clone(), major: p.major });
    }
    BuiltTile { ground, ground_rgba, class_map, walls, plain, paving, puddles, lamps, colliders, roads: road_local, water, labels }
}

fn dedupe_line(r: Vec<V2>) -> Vec<V2> {
    let mut o: Vec<V2> = Vec::with_capacity(r.len());
    for p in r { if o.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) > 0.05) { o.push(p); } }
    o
}
fn at(smp: &[Sample], s: f32) -> &Sample {
    let i = smp.partition_point(|x| x.s < s).min(smp.len() - 1);
    &smp[i]
}
fn push_wall_collider(cols: &mut Vec<Collider>, a: V2, b: V2, w: f32) {
    let (dx, dz) = (b[0] - a[0], b[1] - a[1]);
    let l = dx.hypot(dz).max(1e-3);
    let (nx, nz) = (-dz / l * w / 2.0, dx / l * w / 2.0);
    let ring = vec![[a[0] + nx, a[1] + nz], [b[0] + nx, b[1] + nz], [b[0] - nx, b[1] - nz], [a[0] - nx, a[1] - nz]];
    let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in &ring { mn = [mn[0].min(p[0]), mn[1].min(p[1])]; mx = [mx[0].max(p[0]), mx[1].max(p[1])]; }
    cols.push(Collider { min: mn, max: mx, ring });
}

/// Erhöhter Gehweg: Bordsteinkante (senkrecht), Randstein-Streifen und Plattenfläche.
fn raised_strip(m: &mut MeshBuf, smp: &[Sample], a: f32, bq: f32, cut: &impl Fn(f32) -> bool, h_loc: &impl Fn(f32, f32) -> f32, kerb: [f32; 4], top: [f32; 4]) {
    let hgt = 0.13;
    let off = |s: &Sample, d: f32| -> V2 { [s.p[0] - s.t[1] * d, s.p[1] + s.t[0] * d] };
    let kw = 0.16 * (bq - a).signum();
    for w in smp.windows(2) {
        let (s0, s1) = (&w[0], &w[1]);
        if cut((s0.s + s1.s) / 2.0) { continue; }
        let pt = |s: &Sample, d: f32, up: f32| { let p = off(s, d); [p[0], h_loc(p[0], p[1]) + up, p[1]] };
        let road_n = {
            let mid = [(s0.t[0] + s1.t[0]) / 2.0, (s0.t[1] + s1.t[1]) / 2.0];
            let l = mid[0].hypot(mid[1]).max(1e-3);
            [(mid[1] / l) * (if a > 0.0 { 1.0 } else { -1.0 }), 0.0, (-mid[0] / l) * (if a > 0.0 { 1.0 } else { -1.0 })]
        };
        // Kerb-Fläche (zur Straße gerichtet)
        m.quad([pt(s0, a, -0.06), pt(s1, a, -0.06), pt(s1, a, hgt), pt(s0, a, hgt)], road_n, kerb);
        // Randsteinoberkante + Plattenfläche
        m.quad([pt(s0, a, hgt), pt(s1, a, hgt), pt(s1, a + kw, hgt), pt(s0, a + kw, hgt)], [0.0, 1.0, 0.0], kerb);
        m.quad([pt(s0, a + kw, hgt), pt(s1, a + kw, hgt), pt(s1, bq, hgt), pt(s0, bq, hgt)], [0.0, 1.0, 0.0], top);
        // Außenkante nach unten
        m.quad([pt(s0, bq, hgt), pt(s1, bq, hgt), pt(s1, bq, -0.06), pt(s0, bq, -0.06)], [-road_n[0], 0.0, -road_n[2]], top);
    }
}
fn add_lamp(m: &mut MeshBuf, base: [f32; 3], yaw: f32, lamps: &mut Vec<[f32; 3]>, _t: f32) {
    let col = tcol([84, 88, 92], P_METAL, 0.3);
    add_cyl(m, base, 0.07, 5.6, 8, col);
    add_cyl(m, [base[0], base[1] + 0.0, base[2]], 0.12, 0.5, 8, col);
    let (dx, dz) = (yaw.cos(), -yaw.sin());
    let tip = [base[0] + dx * 1.3, base[1] + 5.8, base[2] + dz * 1.3];
    add_beam(m, [base[0], base[1] + 5.6, base[2]], tip, 0.08, 0.08, col);
    add_box(m, [tip[0], tip[1] - 0.14, tip[2]], [0.7, 0.14, 0.28], yaw, tcol([240, 232, 210], P_LAMP, 0.9));
    lamps.push([tip[0], tip[1] - 0.2, tip[2]]);
}
fn add_bin(m: &mut MeshBuf, base: [f32; 3], seed: u64) {
    let cols = [[48u8, 76, 60], [60, 62, 66], [226, 100, 20], [40, 70, 120]];
    let c = cols[(seed % 4) as usize];
    add_cyl(m, base, 0.22, 0.85, 10, tcol(c, P_METAL, 0.3));
    add_cyl(m, [base[0], base[1] + 0.85, base[2]], 0.24, 0.1, 10, tcol([c[0] / 2, c[1] / 2, c[2] / 2], P_RUBBER, 0.3));
    add_cyl(m, [base[0], base[1], base[2]], 0.03, 1.1, 6, tcol([100, 100, 104], P_METAL, 0.3));
}
fn add_bench(m: &mut MeshBuf, base: [f32; 3], yaw: f32) {
    let wood = tcol([112, 78, 48], P_WOOD, 0.4);
    let metal = tcol([50, 54, 58], P_METAL, 0.4);
    let (s, c) = yaw.sin_cos();
    let r = |x: f32, z: f32, y: f32| [base[0] + x * c + z * s, base[1] + y, base[2] - x * s + z * c];
    add_box(m, r(0.0, 0.0, 0.43), [1.7, 0.06, 0.45], yaw, wood);
    add_box(m, r(0.0, -0.22, 0.65), [1.7, 0.4, 0.05], yaw, wood);
    for sx in [-0.75f32, 0.75] { add_box(m, r(sx, 0.0, 0.0), [0.06, 0.43, 0.5], yaw, metal); }
}
fn at_car_palette(seed: u64) -> [u8; 3] {
    [[236, 236, 232], [200, 202, 206], [28, 30, 34], [90, 94, 100], [40, 62, 110], [150, 30, 32], [120, 124, 130], [210, 206, 190], [30, 70, 60]][(hash(seed) % 9) as usize]
}
fn add_puddle(m: &mut MeshBuf, c: V2, rx: f32, rz: f32, yaw: f32, thr: f32, seed: u64, h_loc: &impl Fn(f32, f32) -> f32) {
    let n = 12;
    let (s, co) = yaw.sin_cos();
    let col = [0.0, 0.0, 0.0, thr.clamp(0.02, 0.97)];
    let y0 = h_loc(c[0], c[1]) + 0.025;
    let ctr = m.vert([c[0], y0, c[1]], [0.0, 1.0, 0.0], [0.0, 0.0], col);
    let mut first = 0;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let wob = 0.8 + 0.4 * rnd(seed.wrapping_add((i % n) as u64 * 13));
        let (lx, lz) = (a.cos() * rx * wob, a.sin() * rz * wob);
        let (px, pz) = (c[0] + lx * co + lz * s, c[1] - lx * s + lz * co);
        let v = m.vert([px, h_loc(px, pz) + 0.025, pz], [0.0, 1.0, 0.0], [a.cos() * wob, a.sin() * wob], col);
        if i == 0 { first = v; }
        if i > 0 { m.idx.extend_from_slice(&[ctr, v - 1, v]); }
    }
    let _ = first;
}

// ---------------------------------------------------------------- organische Modelle
fn nrm3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
    [v[0] / l, v[1] / l, v[2] / l]
}
fn shade(c: [f32; 4], f: f32) -> [f32; 4] { [c[0] * f, c[1] * f, c[2] * f, c[3]] }
/// Glatt schattierter, verrauschter Ellipsoid (Baumkrone, Busch).
fn add_blob(m: &mut MeshBuf, c: [f32; 3], r: [f32; 3], col: [f32; 4], seed: u64, lat: usize, lon: usize) {
    let base = m.pos.len() as u32;
    let amp = 0.2;
    for i in 0..=lat {
        let th = i as f32 / lat as f32 * std::f32::consts::PI;
        let (sy, cy) = th.sin_cos();
        for j in 0..lon {
            let ph = j as f32 / lon as f32 * std::f32::consts::TAU;
            let d = [sy * ph.cos(), cy, sy * ph.sin()];
            let jit = if i == 0 || i == lat { 0.0 } else { rnd(seed.wrapping_add((i * 31 + j) as u64)) - 0.5 };
            let k = 1.0 + amp * 2.0 * jit;
            let p = [c[0] + d[0] * r[0] * k, c[1] + d[1] * r[1] * k, c[2] + d[2] * r[2] * k];
            let n = nrm3([d[0] / r[0], d[1] / r[1], d[2] / r[2]]);
            let f = 0.62 + 0.42 * (d[1] * 0.5 + 0.5) + 0.12 * jit;
            m.vert(p, n, [0.0; 2], shade(col, f));
        }
    }
    for i in 0..lat {
        for j in 0..lon {
            let (a, b) = (base + (i * lon + j) as u32, base + (i * lon + (j + 1) % lon) as u32);
            let (cc, d) = (a + lon as u32, b + lon as u32);
            m.idx.extend_from_slice(&[a, cc, b, b, cc, d]);
        }
    }
    // Windung zur Außennormalen korrigieren
    let n = m.idx.len();
    let start = n - lat * lon * 6;
    for t in (start..n).step_by(3) {
        let (i0, i1, i2) = (m.idx[t] as usize, m.idx[t + 1] as usize, m.idx[t + 2] as usize);
        let nn = cross(sub(m.pos[i1], m.pos[i0]), sub(m.pos[i2], m.pos[i0]));
        if dot(nn, m.nor[i0]) < 0.0 { m.idx.swap(t + 1, t + 2); }
    }
}
/// Glatter Kegelstumpf (Stamm, Äste).
fn add_frustum(m: &mut MeshBuf, base: [f32; 3], r0: f32, r1: f32, h: f32, sides: usize, col: [f32; 4]) {
    let b = m.pos.len() as u32;
    let slope = (r0 - r1) / h.max(0.01);
    for k in 0..2 {
        let (rad, y) = if k == 0 { (r0, 0.0) } else { (r1, h) };
        for i in 0..sides {
            let a = i as f32 / sides as f32 * std::f32::consts::TAU;
            let n = nrm3([a.cos(), slope, a.sin()]);
            m.vert([base[0] + a.cos() * rad, base[1] + y, base[2] + a.sin() * rad], n, [0.0; 2], shade(col, if k == 0 { 0.8 } else { 1.0 }));
        }
    }
    for i in 0..sides {
        let (a, bb) = (b + i as u32, b + ((i + 1) % sides) as u32);
        m.idx.extend_from_slice(&[a, bb, a + sides as u32, bb, bb + sides as u32, a + sides as u32]);
    }
    let n = m.idx.len();
    for t in ((n - sides * 6)..n).step_by(3) {
        let (i0, i1, i2) = (m.idx[t] as usize, m.idx[t + 1] as usize, m.idx[t + 2] as usize);
        let nn = cross(sub(m.pos[i1], m.pos[i0]), sub(m.pos[i2], m.pos[i0]));
        if dot(nn, m.nor[i0]) < 0.0 { m.idx.swap(t + 1, t + 2); }
    }
}
/// Nadelbaum: gestufte, zackige Etagen mit glatter Schattierung.
fn add_conifer(m: &mut MeshBuf, base: [f32; 3], h: f32, r: f32, col: [f32; 4], seed: u64, tiers: usize) {
    add_frustum(m, base, 0.2, 0.07, h * 0.3, 6, tcol([70, 54, 42], P_WOOD, 0.4));
    let sides = 10;
    for t in 0..tiers {
        let f = t as f32 / tiers as f32;
        let y0 = base[1] + h * (0.12 + 0.62 * f);
        let y1 = y0 + h * (0.34 - 0.12 * f);
        let rad = r * (1.0 - 0.8 * f);
        let b = m.pos.len() as u32;
        let slope = rad / (y1 - y0);
        for i in 0..sides {
            let a = i as f32 / sides as f32 * std::f32::consts::TAU + t as f32 * 0.5;
            let spike = if i % 2 == 0 { 1.0 } else { 0.78 } * (0.9 + 0.2 * rnd(seed + (t * 17 + i) as u64));
            m.vert([base[0] + a.cos() * rad * spike, y0 - 0.12 * h * (1.0 - spike) , base[2] + a.sin() * rad * spike], nrm3([a.cos(), slope * 0.9, a.sin()]), [0.0; 2], shade(col, 0.7 + 0.35 * (1.0 - f)));
        }
        let top = m.vert([base[0], y1, base[2]], [0.0, 1.0, 0.0], [0.0; 2], shade(col, 1.05));
        for i in 0..sides {
            m.idx.extend_from_slice(&[b + i as u32, b + ((i + 1) % sides) as u32, top]);
        }
        let n = m.idx.len();
        for tt in ((n - sides * 3)..n).step_by(3) {
            let (i0, i1, i2) = (m.idx[tt] as usize, m.idx[tt + 1] as usize, m.idx[tt + 2] as usize);
            let nn = cross(sub(m.pos[i1], m.pos[i0]), sub(m.pos[i2], m.pos[i0]));
            if dot(nn, m.nor[i0]) < 0.0 { m.idx.swap(tt + 1, tt + 2); }
        }
    }
}

fn add_tree(m: &mut MeshBuf, base: [f32; 3], h: f32, r: f32, g: [u8; 3], rich: bool, broad: bool) {
    let seed = ((base[0] * 13.0 + base[2] * 7.0).abs() * 100.0) as u64 + 1;
    let col = tcol(g, P_FOLIAGE, (seed % 1000) as f32 / 1000.0);
    if !broad {
        add_conifer(m, base, h, r * 0.95, col, seed, if rich { 5 } else { 3 });
        return;
    }
    let wood = tcol([84, 66, 52], P_WOOD, 0.5);
    let th = h * 0.5;
    add_frustum(m, base, 0.26 + r * 0.03, 0.11, th, if rich { 8 } else { 5 }, wood);
    let n = if rich { 7 } else { 3 };
    let (lat, lon) = if rich { (5, 9) } else { (3, 6) };
    let cy = base[1] + h * 0.66;
    for i in 0..n {
        let a = rnd(seed + i as u64 * 5) * std::f32::consts::TAU;
        let d = if i == 0 { 0.0 } else { r * (0.45 + 0.5 * rnd(seed + 40 + i as u64)) };
        let dy = if i == 0 { h * 0.14 } else { (rnd(seed + 80 + i as u64) - 0.35) * h * 0.26 };
        let sz = if i == 0 { 1.15 } else { 0.7 + 0.35 * rnd(seed + 120 + i as u64) };
        let c = [base[0] + a.cos() * d, cy + dy, base[2] + a.sin() * d];
        let tint = 0.88 + 0.24 * rnd(seed + 160 + i as u64);
        add_blob(m, c, [r * sz * 0.95, h * 0.27 * sz, r * sz * 0.95], shade(col, tint), seed + i as u64 * 977, lat, lon);
    }
}

fn add_car(m: &mut MeshBuf, p: V2, y: f32, yaw: f32, seed: u64, cols: &mut Vec<Collider>) {
    let (s, c) = yaw.sin_cos();
    let col = at_car_palette(seed);
    let paint = tcol(col, P_CARPAINT, rnd(seed));
    let glass = tcol([18, 24, 32], P_GLASS, 0.2);
    let dark = tcol([20, 20, 22], P_RUBBER, 0.2);
    let l = 0.95 + rnd(seed + 7) * 0.2;
    let r = |x: f32, z: f32, h: f32| [p[0] + x * l * c + z * s, y + h, p[1] - x * l * s + z * c];
    // Querschnitte: x, y_unten, y_gürtel, y_dach, halbe Breite unten/Gürtel/Dach
    let sec: [[f32; 7]; 9] = [
        [2.12, 0.30, 0.56, 0.56, 0.72, 0.70, 0.60],
        [1.86, 0.24, 0.70, 0.70, 0.86, 0.85, 0.78],
        [1.2, 0.24, 0.82, 0.82, 0.90, 0.88, 0.80],
        [0.6, 0.24, 0.88, 1.15, 0.90, 0.88, 0.76],
        [0.1, 0.24, 0.92, 1.44, 0.90, 0.88, 0.70],
        [-0.9, 0.24, 0.94, 1.45, 0.90, 0.88, 0.70],
        [-1.35, 0.24, 0.94, 1.32, 0.90, 0.88, 0.72],
        [-1.78, 0.24, 0.90, 0.94, 0.90, 0.86, 0.78],
        [-2.12, 0.30, 0.86, 0.86, 0.82, 0.80, 0.70],
    ];
    let ring = |k: usize| -> [[f32; 3]; 6] {
        let q = sec[k];
        [r(q[0], -q[4], q[1]), r(q[0], -q[5], q[2]), r(q[0], -q[6], q[3]), r(q[0], q[6], q[3]), r(q[0], q[5], q[2]), r(q[0], q[4], q[1])]
    };
    let out = [s * 0.0 + c * 0.0, 1.0, 0.0];
    let _ = out;
    for k in 0..sec.len() - 1 {
        let (a, b) = (ring(k), ring(k + 1));
        let cabin = sec[k][3] > sec[k][2] + 0.15 && sec[k + 1][3] > sec[k + 1][2] + 0.1;
        for i in 0..5 {
            let colr = if (i == 1 || i == 3) && cabin { glass } else if i == 2 && cabin { paint } else { paint };
            let side = match i { 0 => [-s, 0.0, -c], 1 => [-s, 0.5, -c], 2 => [0.0, 1.0, 0.0], 3 => [s, 0.5, c], _ => [s, 0.0, c] };
            let side = [side[0], side[1], side[2]];
            let want = if i < 2 { [-s, 0.3, -c] } else if i == 2 { [0.0, 1.0, 0.0] } else { [s, 0.3, c] };
            let _ = side;
            m.tri([a[i], b[i], b[i + 1]], [[0.0; 2]; 3], want, colr);
            m.tri([a[i], b[i + 1], a[i + 1]], [[0.0; 2]; 3], want, colr);
        }
    }
    // Front/Heck, Unterboden
    for (k, sgn) in [(0usize, 1.0f32), (sec.len() - 1, -1.0)] {
        let q = ring(k);
        let want = [c * sgn, 0.0, -s * sgn];
        let want = [want[0], 0.0, want[2]];
        for i in 1..5 { m.tri([q[0], q[i], q[i + 1]], [[0.0; 2]; 3], want, if k == 0 { paint } else { paint }); }
    }
    let (f, b) = (ring(0), ring(sec.len() - 1));
    m.quad([f[0], f[5], b[5], b[0]], [0.0, -1.0, 0.0], dark);
    // Scheinwerfer / Rückleuchten
    let lamp = tcol([235, 235, 220], P_GLASS, 0.9);
    let tail = tcol([150, 14, 14], P_CARPAINT, 0.9);
    for z in [-0.62f32, 0.62] {
        let a = r(2.1, z, 0.58);
        add_box(m, a, [0.16, 0.12, 0.3], yaw, lamp);
        let b = r(-2.1, z, 0.66);
        add_box(m, b, [0.14, 0.12, 0.34], yaw, tail);
    }
    // Räder mit Felgen
    let tyre = tcol([22, 22, 24], P_RUBBER, 0.2);
    let rim = tcol([170, 172, 176], P_CARPAINT, 0.1);
    for (x, z) in [(-1.3, -0.88), (-1.3, 0.88), (1.35, -0.88), (1.35, 0.88)] {
        let w = r(x, z, 0.0);
        add_box(m, [w[0], y + 0.0, w[2]], [0.68, 0.68, 0.24], yaw, tyre);
        let wo = r(x, z * 1.05, 0.0);
        add_box(m, [wo[0], y + 0.12, wo[2]], [0.4, 0.44, 0.12], yaw, rim);
    }
    let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
    let ringc: Vec<V2> = [(-2.1, -0.9), (2.1, -0.9), (2.1, 0.9), (-2.1, 0.9)].iter().map(|(x, z)| { let q = r(*x, *z, 0.0); [q[0], q[2]] }).collect();
    for q in &ringc { mn = [mn[0].min(q[0]), mn[1].min(q[1])]; mx = [mx[0].max(q[0]), mx[1].max(q[1])]; }
    cols.push(Collider { min: mn, max: mx, ring: ringc });
}

#[allow(clippy::too_many_arguments)]
fn is_windowless(b: &Building) -> bool {
    let kind = b.kind.as_str();
    let nm = b.name.as_deref().unwrap_or("");
    matches!(b.hist.as_str(), "monument" | "memorial" | "city_gate" | "archaeological_site" | "ruins" | "wayside_shrine" | "tower" | "chimney" | "water_tower" | "obelisk" | "gate" | "arch" | "castle_wall")
        || matches!(kind, "cathedral" | "basilica" | "monument" | "bunker" | "silo" | "tank" | "chimney" | "tower" | "gate" | "triumphal_arch" | "obelisk" | "ruins" | "memorial")
        || ["Brandenburger Tor", "Triumphbogen", "Siegessäule", "Dom ", "Dom,", "Kölner Dom", "Torbogen", "Stadttor"].iter().any(|k| nm.contains(k))
        || nm == "Dom"
}
fn houselike_small(kind: &str, lv: f32) -> bool { matches!(kind, "house" | "detached" | "semidetached_house" | "bungalow" | "villa" | "cabin" | "hut" | "garage" | "garages" | "shed" | "carport") || lv < 1.5 }
#[allow(clippy::too_many_arguments)]
fn add_building(
    b: &Building,
    loc: &impl Fn([f64; 2]) -> V2,
    h_loc: &impl Fn(f32, f32) -> f32,
    walls: &mut MeshBuf,
    plain: &mut MeshBuf,
    colliders: &mut Vec<Collider>,
    labels: &mut Vec<LabelB>,
    shops: &[V2],
    inherit_wl: bool,
) {
    let mut ring = dedupe(b.poly.outer.iter().map(|p| loc(*p)).collect());
    if ring.len() < 3 { return; }
    let a = signed_area(&ring);
    if a.abs() < 4.0 { return; }
    if a < 0.0 { ring.reverse(); }
    let area = a.abs();
    let holes: Vec<Vec<V2>> = b.poly.holes.iter().map(|h| dedupe(h.iter().map(|p| loc(*p)).collect())).filter(|h| h.len() >= 3 && signed_area(h).abs() > 2.0).map(|mut h| { if signed_area(&h) > 0.0 { h.reverse(); } h }).collect();
    let seed = hash((ring[0][0].to_bits() as u64) << 32 | ring[0][1].to_bits() as u64);
    let seed01 = (seed % 1000) as f32 / 1000.0;

    let ymin = ring.iter().chain(holes.iter().flatten()).map(|p| h_loc(p[0], p[1])).fold(f32::MAX, f32::min);
    let kind = b.kind.as_str();
    let shape = b.roof_shape.as_str();
    let houselike = matches!(kind, "house" | "residential" | "detached" | "semidetached_house" | "terrace" | "yes" | "farm" | "bungalow" | "cabin" | "villa" | "hut" | "farm_auxiliary" | "barn");
    let explicit_flat = matches!(shape, "flat" | "skillion" | "no");
    let pitched = !explicit_flat
        && (matches!(shape, "gabled" | "hipped" | "pyramidal" | "half-hipped" | "gambrel" | "mansard" | "saltbox" | "cone" | "dome" | "onion" | "round" | "side_hipped")
            || (shape.is_empty() && houselike && area < 260.0 && b.h.is_none_or(|h| h <= 13.0) && b.levels.is_none_or(|l| l <= 4.0) && !b.part));
    let mut rh = b.roof_h.unwrap_or_else(|| if matches!(shape, "dome" | "onion" | "cone") { area.sqrt() * 0.5 } else { (area.sqrt() * 0.2).clamp(1.8, 5.0) });
    let tall = match kind {
        "house" | "detached" | "semidetached_house" | "terrace" | "bungalow" | "villa" => 7.5,
        "apartments" | "residential" | "dormitory" => 14.0,
        "cathedral" | "church" | "basilica" => 22.0,
        "garage" | "garages" | "carport" | "shed" | "hut" | "roof" | "kiosk" | "greenhouse" | "service" => 3.0,
        "industrial" | "warehouse" | "factory" | "manufacture" => 9.0,
        "commercial" | "retail" | "supermarket" | "office" | "hotel" | "public" | "civic" | "hospital" | "school" | "university" => 12.0,
        _ => 6.5 + rnd(seed) * 5.0,
    };
    let total = b.h.or(b.levels.map(|l| l * 3.2 + b.roof_levels.unwrap_or(0.0) * 2.5 + if pitched { rh } else { 0.0 })).unwrap_or(tall);
    rh = rh.min(total * 0.6);
    let mut wall_h = if pitched { total - rh } else { total };
    let mut pitched = pitched;
    if wall_h < 2.4 { wall_h = total; pitched = false; }
    let y0 = if b.min_h > 0.0 { ymin + b.min_h } else { ymin - 1.5 };
    let y1 = ymin + wall_h;
    if y1 <= y0 + 0.3 { return; }

    let given = b.colour.as_deref().and_then(parse_colour);
    let brick_like = given.is_some_and(|c| c[0] as i32 > c[1] as i32 + 22 && c[0] as i32 > c[2] as i32 + 30);
    let windowless = inherit_wl || is_windowless(b);
    let churchlike = matches!(kind, "church" | "chapel" | "mosque" | "synagogue" | "temple" | "cathedral" | "basilica");
    let lv = (wall_h / 3.2).max(1.0);
    let mat_l = b.material.to_lowercase();
    let glass_mat = matches!(mat_l.as_str(), "glass" | "metal" | "steel" | "aluminium");
    let office = matches!(kind, "commercial" | "retail" | "supermarket" | "office" | "hotel" | "public" | "civic" | "hospital" | "university" | "school" | "government");
    let dwelling = matches!(kind, "apartments" | "residential" | "yes" | "dormitory" | "terrace");
    let garage = matches!(kind, "garage" | "garages" | "shed" | "hut" | "cabin" | "service" | "kiosk");
    let carport = matches!(kind, "carport");
    let style: u8 = if windowless || garage { 4 }
        else if churchlike { 5 }
        else if glass_mat || (office && b.start.is_some_and(|y| y >= 1990.0)) || (office && b.start.is_none() && lv >= 4.0 && seed % 100 < 55) { 3 }
        else if matches!(kind, "industrial" | "warehouse" | "factory" | "manufacture") || b.start.is_some_and(|y| (1946.0..1993.0).contains(&y) && lv >= 3.0) || (b.start.is_none() && dwelling && lv >= 6.0 && seed % 100 < 50) { 2 }
        else if b.start.is_some_and(|y| y < 1946.0) && lv >= 2.0 || (b.start.is_none() && dwelling && lv >= 3.0 && seed % 100 < 62) { 1 }
        else { 0 };
    let shop_row = style != 4 && style != 5 && !houselike_small(kind, lv) && lv >= 2.0 && (b.shop || shops.iter().any(|p| pip(*p, &ring)));
    let fclass_mat_override = match mat_l.as_str() {
        "brick" => Some(F_BRICK), "concrete" | "reinforced_concrete" => Some(F_CONCRETE),
        "stone" | "sandstone" | "granite" | "limestone" | "marble" => Some(F_STONE),
        "plaster" | "render" | "stucco" | "yes" | "wood" | "timber_framing" => Some(F_PLASTER),
        _ => None,
    };
    let fclass = if let Some(c) = fclass_mat_override { c }
        else if windowless && !matches!(kind, "bunker" | "silo" | "tank" | "chimney") { F_STONE }
        else if brick_like || (given.is_none() && houselike && seed % 100 < 24) { F_BRICK }
        else if matches!(kind, "industrial" | "warehouse" | "factory" | "manufacture" | "garage" | "garages" | "hangar") || (given.is_none() && total > 28.0) { F_CONCRETE }
        else if matches!(kind, "church" | "cathedral" | "basilica" | "chapel" | "castle" | "palace") || b.major && given.is_none() { F_STONE }
        else { F_PLASTER };
    let wall_col = given.unwrap_or_else(|| {
        if fclass == F_BRICK { return [[168, 92, 72], [150, 80, 64], [182, 108, 84], [140, 78, 62]][(seed % 4) as usize]; }
        let pal: &[[u8; 3]] = match fclass {
            F_CONCRETE => &[[176, 176, 172], [160, 164, 168], [190, 188, 180]],
            F_STONE => &[[206, 192, 164], [190, 176, 150], [196, 190, 176]],
            _ => &[[238, 230, 212], [226, 208, 176], [208, 188, 156], [196, 130, 108], [222, 222, 214], [200, 198, 190], [232, 214, 186], [212, 200, 180], [240, 238, 230]],
        };
        pal[(seed % pal.len() as u64) as usize]
    });
    let roof_col = b.roof_colour.as_deref().and_then(parse_colour).unwrap_or_else(|| {
        if pitched { [[158, 78, 58], [132, 62, 50], [84, 88, 96], [110, 70, 58], [170, 96, 70], [64, 66, 72]][(seed >> 8) as usize % 6] } else { [[112, 112, 108], [132, 130, 124], [96, 98, 100]][(seed >> 8) as usize % 3] }
    });
    let wc = tcol(wall_col, fclass + 4 * style + if shop_row { 32 } else { 0 }, seed01);
    let rc = tcol(roof_col, if pitched { P_TILE } else { P_FLAT }, seed01);

    let emit_walls = |walls: &mut MeshBuf, r: &[V2]| {
        let mut u = 0.0f32;
        for i in 0..r.len() {
            let (p, q) = (r[i], r[(i + 1) % r.len()]);
            let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
            let len = dx.hypot(dz);
            if len < 0.05 { continue; }
            let nrm = [dz / len, 0.0, -dx / len];
            let (u0, u1) = (u / 3.6, (u + len) / 3.6);
            let (v0, v1) = (0.0, (y1 - y0) / 3.2);
            let (a0, a1, b0, b1) = ([p[0], y0, p[1]], [p[0], y1, p[1]], [q[0], y0, q[1]], [q[0], y1, q[1]]);
            walls.tri([a0, b0, b1], [[u0, v0], [u1, v0], [u1, v1]], nrm, wc);
            walls.tri([a0, b1, a1], [[u0, v0], [u1, v1], [u0, v1]], nrm, wc);
            u += len;
        }
    };
    if !carport {
        emit_walls(walls, &ring);
        for h in &holes { emit_walls(walls, h); }
    }

    // Sockel und Traufgesims als echte Geometrie (Reliefwirkung der Fassade)
    if !b.part && area > 30.0 {
        let trim_col = tcol([wall_col[0].saturating_sub(18), wall_col[1].saturating_sub(18), wall_col[2].saturating_sub(18)], P_MASONRY, seed01);
        let cornice_col = tcol([(wall_col[0] as u16 + 14).min(255) as u8, (wall_col[1] as u16 + 14).min(255) as u8, (wall_col[2] as u16 + 14).min(255) as u8], P_MASONRY, seed01);
        let industrial = matches!(kind, "industrial" | "warehouse" | "factory" | "manufacture" | "garage" | "garages" | "hangar" | "shed" | "roof" | "carport");
        let n0 = ring.len();
        for i in 0..n0 {
            let (p, q) = (ring[i], ring[(i + 1) % n0]);
            let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
            let len = dx.hypot(dz);
            if len < 1.2 { continue; }
            let nrm = [dz / len, 0.0, -dx / len];
            let up = [0.0, 1.0, 0.0];
            let mut band = |walls: &mut MeshBuf, ya: f32, yb: f32, out: f32, col: [f32; 4]| {
                let o = [nrm[0] * out, nrm[2] * out];
                let (a, bq) = ([p[0] + o[0], p[1] + o[1]], [q[0] + o[0], q[1] + o[1]]);
                walls.quad([[a[0], ya, a[1]], [bq[0], ya, bq[1]], [bq[0], yb, bq[1]], [a[0], yb, a[1]]], nrm, col);
                walls.quad([[a[0], yb, a[1]], [bq[0], yb, bq[1]], [q[0], yb, q[1]], [p[0], yb, p[1]]], up, col);
                walls.quad([[p[0], ya, p[1]], [q[0], ya, q[1]], [bq[0], ya, bq[1]], [a[0], ya, a[1]]], [0.0, -1.0, 0.0], col);
            };
            if b.min_h < 0.5 && wall_h > 3.0 { band(plain, ymin - 0.1, ymin + 0.65, 0.07, trim_col); }
            if !industrial && wall_h > 4.8 && len > 2.0 { band(plain, y1 - 0.38, y1, 0.2, cornice_col); }
        }
    }

    let up = [0.0, 1.0, 0.0];
    let z0 = [0.0f32; 2];
    let n = ring.len();
    let centroid = { let s = ring.iter().fold([0.0f32; 2], |a, p| [a[0] + p[0], a[1] + p[1]]); [s[0] / n as f32, s[1] / n as f32] };
    let gable = pitched && n == 4 && holes.is_empty() && !matches!(shape, "pyramidal" | "cone" | "dome" | "onion" | "round" | "hipped");
    let hip = pitched && holes.is_empty() && is_convex(&ring) && n <= 10 && !gable;
    let mut ridge: Option<[f32; 3]> = None;
    if gable {
        let l = |i: usize| ((ring[(i + 1) % 4][0] - ring[i][0]).hypot(ring[(i + 1) % 4][1] - ring[i][1]));
        let s = if l(0) >= l(1) { 1 } else { 0 };
        let m = |i: usize| { let (p, q) = (ring[i % 4], ring[(i + 1) % 4]); [(p[0] + q[0]) / 2.0, y1 + rh, (p[1] + q[1]) / 2.0] };
        let (r1, r2) = (m(s), m(s + 2));
        let v = |i: usize| [ring[i % 4][0], y1, ring[i % 4][1]];
        let (pa, pb, pc, pd) = (v(s + 1), v(s + 2), v(s + 3), v(s));
        for quad in [[pd, pa, r1, r2], [pb, pc, r2, r1]] {
            let mid = [(quad[0][0] + quad[1][0]) / 2.0 - centroid[0], 0.0, (quad[0][2] + quad[1][2]) / 2.0 - centroid[1]];
            let want = [mid[0] * 0.5, 1.0, mid[2] * 0.5];
            plain.tri([quad[0], quad[1], quad[2]], [z0; 3], want, rc);
            plain.tri([quad[0], quad[2], quad[3]], [z0; 3], want, rc);
        }
        for (g0, g1, rr) in [(pa, pb, r1), (pc, pd, r2)] {
            let want = [(g0[0] + g1[0]) / 2.0 - centroid[0], 0.0, (g0[2] + g1[2]) / 2.0 - centroid[1]];
            let len = (g1[0] - g0[0]).hypot(g1[2] - g0[2]);
            walls.tri([g0, g1, rr], [[0.0, (y1 - y0) / 3.2], [len / 3.6, (y1 - y0) / 3.2], [len / 7.2, (y1 + rh - y0) / 3.2]], want, wc);
        }
        // Dachgauben
        if !b.part && area > 70.0 && rh > 2.2 && rnd(seed + 601) < 0.5 && (dwelling || office) {
            let (rd, rl) = ([r2[0] - r1[0], r2[2] - r1[2]], (r2[0] - r1[0]).hypot(r2[2] - r1[2]));
            if rl > 5.0 {
                let dir = [rd[0] / rl, rd[1] / rl];
                let hwid = l(0).min(l(1)) / 2.0;
                let yaw = (-dir[1]).atan2(dir[0]);
                let tile = tcol([90, 94, 100], P_TILE, 0.3);
                let wallc = tcol([230, 228, 220], F_PLASTER, 0.2);
                let glassc = tcol([20, 26, 34], P_GLASS, 0.3);
                let nd = (rl / 5.0).floor().clamp(1.0, 3.0) as usize;
                for side in [-1.0f32, 1.0] {
                    for i in 0..nd {
                        let f = (i as f32 + 0.5) / nd as f32;
                        let d = hwid * 0.5;
                        let nx = [-dir[1], dir[0]];
                        let c = [r1[0] + rd[0] * f + nx[0] * d * side, r1[2] + rd[1] * f + nx[1] * d * side];
                        if !pip(c, &ring) { continue; }
                        let yb = y1 + rh * (1.0 - 0.5) - 0.15;
                        add_box(plain, [c[0], yb, c[1]], [1.5, 1.25, 1.3], yaw, wallc);
                        add_box(plain, [c[0] + nx[0] * 0.63 * side, yb + 0.15, c[1] + nx[1] * 0.63 * side], [1.0, 0.85, 0.06], yaw, glassc);
                        add_box(plain, [c[0], yb + 1.25, c[1]], [1.75, 0.16, 1.6], yaw, tile);
                    }
                }
            }
        }
        ridge = Some([(r1[0] * 0.65 + r2[0] * 0.35), y1 + rh, (r1[2] * 0.65 + r2[2] * 0.35)]);
    } else if hip {
        let apex = [centroid[0], y1 + rh, centroid[1]];
        for i in 0..n {
            let (p, q) = (ring[i], ring[(i + 1) % n]);
            let want = [(p[0] + q[0]) / 2.0 - centroid[0], 0.8, (p[1] + q[1]) / 2.0 - centroid[1]];
            plain.tri([[p[0], y1, p[1]], [q[0], y1, q[1]], apex], [z0; 3], want, rc);
        }
        ridge = Some([centroid[0], y1 + rh * 0.55, centroid[1]]);
    } else {
        let mut flat: Vec<f64> = ring.iter().flat_map(|p| [p[0] as f64, p[1] as f64]).collect();
        let mut hi = vec![];
        for h in &holes { hi.push(flat.len() / 2); flat.extend(h.iter().flat_map(|p| [p[0] as f64, p[1] as f64])); }
        if let Ok(tris) = earcutr::earcut(&flat, &hi, 2) {
            for t in tris.chunks_exact(3) {
                let v = |i: usize| [flat[i * 2] as f32, y1, flat[i * 2 + 1] as f32];
                plain.tri([v(t[0]), v(t[1]), v(t[2])], [z0; 3], up, rc);
            }
        }
        // Attika/Brüstung am Flachdach größerer Gebäude
        if area > 80.0 && holes.is_empty() && !b.part {
            for i in 0..n {
                let (p, q) = (ring[i], ring[(i + 1) % n]);
                let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
                let len = dx.hypot(dz);
                if len < 0.2 { continue; }
                let nrm = [dz / len, 0.0, -dx / len];
                let off = [-nrm[0] * 0.22, -nrm[2] * 0.22];
                let top = tcol([wall_col[0].saturating_sub(10), wall_col[1].saturating_sub(10), wall_col[2].saturating_sub(10)], P_MASONRY, seed01);
                plain.quad([[p[0], y1, p[1]], [q[0], y1, q[1]], [q[0], y1 + 0.45, q[1]], [p[0], y1 + 0.45, p[1]]], nrm, top);
                plain.quad([[p[0] + off[0], y1 + 0.45, p[1] + off[1]], [q[0] + off[0], y1 + 0.45, q[1] + off[1]], [q[0], y1 + 0.45, q[1]], [p[0], y1 + 0.45, p[1]]], up, top);
            }
        }
    }
    // Schornstein
    if let Some(r) = ridge {
        if !b.part && rnd(seed + 11) < 0.6 && area > 30.0 {
            add_box(plain, [r[0], y1 + rh * 0.45, r[2]], [0.55, rh * 0.55 + 1.1, 0.55], 0.0, tcol([150, 84, 68], P_MASONRY, 0.5));
            add_box(plain, [r[0], y1 + rh + 1.05, r[2]], [0.7, 0.1, 0.7], 0.0, tcol([120, 120, 120], P_MASONRY, 0.5));
        }
    }


    // ---- Balkone
    if !b.part && !garage && !carport && b.min_h < 0.5 && lv >= 3.0 && (style == 1 || style == 2 || (style == 0 && dwelling)) && rnd(seed + 501) < 0.42 {
        let slabc = tcol([186, 182, 174], P_MASONRY, seed01);
        let railc = tcol([36, 40, 44], P_METAL, 0.3);
        let panelc = tcol([wall_col[0].saturating_sub(14), wall_col[1].saturating_sub(14), wall_col[2].saturating_sub(14)], P_MASONRY, seed01);
        let mut u0 = 0.0f32;
        let mut made = 0;
        for i in 0..n {
            let (p, q) = (ring[i], ring[(i + 1) % n]);
            let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
            let len = dx.hypot(dz);
            let start = u0;
            u0 += len;
            if len < 7.2 || rnd(seed + 510 + i as u64) < 0.45 { continue; }
            let (tx, tz) = (dx / len, dz / len);
            let nrm = [tz, -tx];
            let yaw = (-dz).atan2(dx);
            let wd = if style == 2 { 2.6 } else { 2.0 };
            let mut kcell = (start / 3.6).ceil() as i32;
            loop {
                let s = (kcell as f32 + 0.5) * 3.6 - start;
                kcell += 2;
                if s > len - 1.6 { break; }
                if s < 1.6 { continue; }
                let mut r = 2;
                while y0 + 3.2 * (r as f32 + 1.0) <= y1 - 0.4 && made < 36 {
                    let ys = y0 + 3.2 * r as f32 + 0.12;
                    let c = [p[0] + tx * s + nrm[0] * 0.7, p[1] + tz * s + nrm[1] * 0.7];
                    add_box(plain, [c[0], ys, c[1]], [wd, 0.14, 1.4], yaw, slabc);
                    let fr = [c[0] + nrm[0] * 0.64, c[1] + nrm[1] * 0.64];
                    if style == 2 {
                        add_box(plain, [fr[0], ys + 0.14, fr[1]], [wd, 1.0, 0.08], yaw, panelc);
                        for sg in [-1.0f32, 1.0] { add_box(plain, [c[0] + tx * wd / 2.0 * sg, ys + 0.14, c[1] + tz * wd / 2.0 * sg], [0.08, 1.0, 1.4], yaw, panelc); }
                    } else {
                        add_box(plain, [fr[0], ys + 1.06, fr[1]], [wd, 0.05, 0.05], yaw, railc);
                        for sg in [-1.0f32, 1.0] { add_box(plain, [c[0] + tx * wd / 2.0 * sg, ys + 1.06, c[1]  + tz * wd / 2.0 * sg], [0.05, 0.05, 1.4], yaw, railc); }
                        for pp in [-1.0f32, -0.33, 0.33, 1.0] { add_box(plain, [fr[0] + tx * wd / 2.0 * pp, ys + 0.14, fr[1] + tz * wd / 2.0 * pp], [0.04, 0.95, 0.04], yaw, railc); }
                        for sg in [-1.0f32, 1.0] { add_box(plain, [c[0] + tx * wd / 2.0 * sg, ys + 0.14, c[1] + tz * wd / 2.0 * sg], [0.04, 0.95, 0.04], yaw, railc); }
                    }
                    made += 1;
                    r += 1;
                }
            }
        }
        if made > 0 && std::env::var("D3D_DEBUG").is_ok() { { let ll = unmerc(b.poly.outer[0]); eprintln!("BALKON {} bei {:.5},{:.5}", made, ll.0, ll.1); } }
    }

    // ---- Garagen: Tore; Carports: Stützen + Dach
    if garage && n >= 3 && !b.part {
        let mut edges: Vec<(f32, usize)> = (0..n).map(|i| ((ring[(i + 1) % n][0] - ring[i][0]).hypot(ring[(i + 1) % n][1] - ring[i][1]), i)).collect();
        edges.sort_by(|a, c| a.0.partial_cmp(&c.0).unwrap_or(std::cmp::Ordering::Equal));
        let (short, long) = (edges[0], edges[edges.len() - 1]);
        let pick = if short.0 >= 2.4 && short.0 <= 5.5 && long.0 > short.0 * 1.3 && kind == "garage" { short } else { long };
        let (p, q) = (ring[pick.1], ring[(pick.1 + 1) % n]);
        let (dx, dz) = (q[0] - p[0], q[1] - p[1]);
        let len = pick.0;
        if len >= 2.4 {
            let (tx, tz) = (dx / len, dz / len);
            let nrm = [tz, 0.0, -tx];
            let nd = ((len / 3.0).floor() as usize).clamp(1, 8);
            let pal: [[u8; 3]; 5] = [[236, 236, 230], [170, 176, 180], [118, 64, 50], [66, 104, 70], [196, 156, 96]];
            let col = tcol(pal[(hash(seed + 31) % 5) as usize], P_METAL, 0.3);
            let frame = tcol([wall_col[0].saturating_sub(40), wall_col[1].saturating_sub(40), wall_col[2].saturating_sub(40)], P_MASONRY, 0.4);
            let ground = ymin + 0.02;
            for k in 0..nd {
                let cs = (k as f32 + 0.5) * len / nd as f32;
                let dw = (len / nd as f32 - 0.5).clamp(1.6, 2.6);
                let c = [p[0] + tx * cs + nrm[0] * 0.03, p[1] + tz * cs + nrm[2] * 0.03];
                let (a, bq) = ([c[0] - tx * dw / 2.0, c[1] - tz * dw / 2.0], [c[0] + tx * dw / 2.0, c[1] + tz * dw / 2.0]);
                let hgt = (wall_h - 0.5).min(2.1);
                let f2 = 0.12;
                plain.quad([[a[0] - tx * f2, ground, a[1] - tz * f2], [bq[0] + tx * f2, ground, bq[1] + tz * f2], [bq[0] + tx * f2, ground + hgt + f2, bq[1] + tz * f2], [a[0] - tx * f2, ground + hgt + f2, a[1] - tz * f2]], nrm, frame);
                let o = [nrm[0] * 0.015, nrm[2] * 0.015];
                plain.quad([[a[0] + o[0], ground, a[1] + o[1]], [bq[0] + o[0], ground, bq[1] + o[1]], [bq[0] + o[0], ground + hgt, bq[1] + o[1]], [a[0] + o[0], ground + hgt, a[1] + o[1]]], nrm, col);
                for rib in 1..4 {
                    let yy = ground + hgt * rib as f32 / 4.0;
                    let o2 = [nrm[0] * 0.025, nrm[2] * 0.025];
                    plain.quad([[a[0] + o2[0], yy, a[1] + o2[1]], [bq[0] + o2[0], yy, bq[1] + o2[1]], [bq[0] + o2[0], yy + 0.03, bq[1] + o2[1]], [a[0] + o2[0], yy + 0.03, a[1] + o2[1]]], nrm, frame);
                }
            }
        }
    }
    if carport && n >= 3 {
        let post = tcol([70, 72, 76], P_METAL, 0.3);
        let roof = tcol([96, 98, 102], P_FLAT, 0.4);
        let mut flat: Vec<f64> = ring.iter().flat_map(|p| [p[0] as f64, p[1] as f64]).collect();
        if let Ok(tris) = earcutr::earcut(&flat, &[], 2) {
            for t in tris.chunks_exact(3) {
                let v = |i: usize| [flat[i * 2] as f32, ymin + 2.5, flat[i * 2 + 1] as f32];
                plain.tri([v(t[0]), v(t[1]), v(t[2])], [[0.0; 2]; 3], [0.0, 1.0, 0.0], roof);
                plain.tri([v(t[0]), v(t[1]), v(t[2])], [[0.0; 2]; 3], [0.0, -1.0, 0.0], roof);
            }
        }
        flat.clear();
        for p in &ring { add_box(plain, [p[0], ymin, p[1]], [0.14, 2.5, 0.14], 0.0, post); }
    }

    // ---- Flachdach: Aufbauten, Dachterrasse, Solar
    if !pitched && !gable && !hip && holes.is_empty() && !b.part && !garage && !carport && area > 60.0 && wall_h > 5.0 {
        let edge_d = |pt: V2| -> f32 {
            let mut m = f32::MAX;
            for i in 0..n {
                let (a, bq) = (ring[i], ring[(i + 1) % n]);
                let (dx, dz) = (bq[0] - a[0], bq[1] - a[1]);
                let l2 = (dx * dx + dz * dz).max(1e-6);
                let t = (((pt[0] - a[0]) * dx + (pt[1] - a[1]) * dz) / l2).clamp(0.0, 1.0);
                m = m.min((a[0] + t * dx - pt[0]).hypot(a[1] + t * dz - pt[1]));
            }
            m
        };
        let bbx = ring.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |m, p| [m[0].min(p[0]), m[1].min(p[1]), m[2].max(p[0]), m[3].max(p[1])]);
        let mut cands: Vec<V2> = vec![];
        let mut gx = bbx[0] + 1.5;
        while gx < bbx[2] {
            let mut gz = bbx[1] + 1.5;
            while gz < bbx[3] {
                let pnt = [gx, gz];
                if pip(pnt, &ring) && edge_d(pnt) > 1.6 && cands.len() < 400 { cands.push(pnt); }
                gz += 2.0;
            }
            gx += 2.0;
        }
        if !cands.is_empty() {
            cands.sort_by(|a, c| ((a[0] - centroid[0]).hypot(a[1] - centroid[1])).partial_cmp(&(c[0] - centroid[0]).hypot(c[1] - centroid[1])).unwrap_or(std::cmp::Ordering::Equal));
            let rt = y1 + 0.02;
            let grey = tcol([150, 150, 148], P_METAL, 0.3);
            let dark = tcol([70, 72, 76], P_METAL, 0.3);
            if lv >= 4.0 && rnd(seed + 701) < 0.7 {
                let c = cands[0];
                add_box(plain, [c[0], rt, c[1]], [3.0, 2.5, 2.6], 0.0, tcol(wall_col, P_MASONRY, seed01));
                add_box(plain, [c[0], rt + 2.5, c[1]], [3.3, 0.14, 2.9], 0.0, tcol([110, 110, 108], P_FLAT, 0.2));
            }
            for i in 0..(1 + (hash(seed + 703) % 3) as usize) {
                let c = cands[(rnd(seed + 710 + i as u64) * cands.len() as f32) as usize % cands.len()];
                add_box(plain, [c[0], rt, c[1]], [0.9 + 0.4 * rnd(seed + 720 + i as u64), 0.7, 0.9], rnd(seed + 730 + i as u64), grey);
                add_cyl(plain, [c[0] + 1.0, rt, c[1] + 0.3], 0.16, 0.9, 6, dark);
            }
            if (dwelling || office) && lv >= 3.0 && area > 90.0 && rnd(seed + 777) < 0.3 {
                // Dachterrasse: Holzdeck, Liegen, Schirm, Pflanzkübel
                let c = cands[(cands.len() / 3).min(cands.len() - 1)];
                let (hx, hz) = (2.8f32, 2.2f32);
                let ok = [(-hx, -hz), (hx, -hz), (hx, hz), (-hx, hz)].iter().all(|(ox, oz)| { let q = [c[0] + ox, c[1] + oz]; pip(q, &ring) && edge_d(q) > 0.8 });
                if ok {
                    add_box(plain, [c[0], rt, c[1]], [hx * 2.0, 0.1, hz * 2.0], 0.0, tcol([138, 104, 70], P_WOOD, 0.5));
                    let cloth = tcol([226, 220, 200], P_CARPAINT, 0.3);
                    for sx in [-1.0f32, 1.0] { add_box(plain, [c[0] + sx * 1.6, rt + 0.1, c[1] - 0.6], [0.7, 0.28, 1.8], 0.0, cloth); }
                    add_cyl(plain, [c[0] + 0.3, rt + 0.1, c[1] + 1.3], 0.03, 2.3, 5, dark);
                    for i in 0..8 {
                        let (a0, a1) = (i as f32 / 8.0 * std::f32::consts::TAU, (i + 1) as f32 / 8.0 * std::f32::consts::TAU);
                        let (p0, p1) = ([c[0] + 0.3 + a0.cos() * 1.5, rt + 2.1, c[1] + 1.3 + a0.sin() * 1.5], [c[0] + 0.3 + a1.cos() * 1.5, rt + 2.1, c[1] + 1.3 + a1.sin() * 1.5]);
                        plain.tri([p0, p1, [c[0] + 0.3, rt + 2.55, c[1] + 1.3]], [[0.0; 2]; 3], [0.0, 1.0, 0.0], cloth);
                    }
                    for (px, pz) in [(-2.6f32, 1.9f32), (2.6, 1.9), (0.0, -2.0)] {
                        add_box(plain, [c[0] + px, rt + 0.1, c[1] + pz], [0.5, 0.45, 0.5], 0.0, tcol([120, 96, 80], P_MASONRY, 0.5));
                        add_blob(plain, [c[0] + px, rt + 0.85, c[1] + pz], [0.45, 0.4, 0.45], tcol([58, 108, 52], P_FOLIAGE, 0.5), seed + (px * 10.0) as u64, 3, 6);
                    }
                }
            }
            if rnd(seed + 888) < 0.2 && area > 120.0 && cands.len() > 20 {
                let c = cands[cands.len() / 2];
                let pc = tcol([22, 34, 66], P_GLASS, 0.4);
                for rr in 0..2 {
                    for cc in 0..3 {
                        let (x0, z0) = (c[0] + cc as f32 * 1.8, c[1] + rr as f32 * 2.4);
                        if !pip([x0 + 1.7, z0 + 1.5], &ring) || edge_d([x0, z0]) < 1.0 { continue; }
                        plain.quad([[x0, rt + 0.15, z0 + 1.5], [x0 + 1.7, rt + 0.15, z0 + 1.5], [x0 + 1.7, rt + 0.65, z0], [x0, rt + 0.65, z0]], [0.0, 0.9, -0.4], pc);
                    }
                }
            }
            if dwelling && rnd(seed + 910) < 0.35 {
                let c = cands[cands.len() - 1];
                add_cyl(plain, [c[0], rt, c[1]], 0.03, 3.0, 5, dark);
                add_cyl(plain, [c[0], rt + 2.6, c[1]], 0.42, 0.04, 8, tcol([205, 205, 200], P_METAL, 0.3));
            }
        }
    }

    if b.min_h < 2.5 && !carport {
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &ring { mn = [mn[0].min(p[0]), mn[1].min(p[1])]; mx = [mx[0].max(p[0]), mx[1].max(p[1])]; }
        colliders.push(Collider { min: mn, max: mx, ring: ring.clone() });
    }
    if b.major {
        if let Some(name) = &b.name { labels.push(LabelB { pos: [centroid[0], y1 + rh + 6.0, centroid[1]], text: name.clone(), major: true }); }
    }
}
