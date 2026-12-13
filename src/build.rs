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
const GRID: usize = 48;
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
    let s = 64usize;
    let mut d = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let (mut c, win) = ([245u8, 244, 240], x >= 16 && x < 48 && y >= 12 && y < 46);
            if win {
                c = [52, 66, 84];
                if y < 16 || y > 42 || x < 20 || x > 44 || (x >= 31 && x <= 33) { c = [232, 232, 228]; }
                if y >= 20 && y < 30 && x >= 22 && x < 42 && !(31..=33).contains(&x) { c = [92, 118, 146]; }
            } else if y >= 46 && y < 50 && x >= 12 && x < 52 { c = [214, 212, 206]; }
            let i = (y * s + x) * 4;
            d[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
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
    let h_loc = |x: f32, z: f32| dem::height(c[0] + x as f64 / k, c[1] - z as f64 / k);
    let half = (TS * k / 2.0) as f32;
    let seed0 = (key.x as u64) * 73856093 ^ (key.y as u64) * 19349663;

    // ---- Gelände
    let n = GRID;
    let w = n + 3;
    let step = 2.0 * half / n as f32;
    let mut hg = vec![0f32; w * w];
    for j in 0..w {
        for i in 0..w {
            hg[j * w + i] = h_loc(-half + (i as f32 - 1.0) * step, -half + (j as f32 - 1.0) * step);
        }
    }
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
    for l in &data.lines {
        let (col, wm, cl) = if let Some(w) = l.kind.strip_prefix("water:") {
            ([76u8, 118, 150], l.width.unwrap_or(match w { "river" => 22.0, "canal" => 12.0, "stream" => 3.0, _ => 2.0 }), C_WATER)
        } else if l.kind == "rail:tram" { ([120, 116, 110], 2.6, C_PAVE) } else { ([112, 106, 100], 3.4, C_BALLAST) };
        if let Some(p) = path_of(&[&l.pts], &to_px, false) { pt.stroke(&p, col, Some(cl), &stroke(wm * pxm, None)); }
    }
    // Straßen: Gehweg-Rand, Fahrbahn, wichtige oben; Brücken zuletzt
    let mut roads: Vec<(&Road, RStyle)> = data.roads.iter().filter(|r| r.foot.as_deref() != Some("crossing")).filter_map(|r| road_style(r).map(|s| (r, s))).collect();
    roads.sort_by_key(|(r, s)| (r.bridge, s.rank));
    for (r, s) in &roads {
        if let Some(p) = path_of(&[&r.pts], &to_px, false) {
            if s.side || r.bridge { pt.stroke(&p, if r.bridge { [90, 90, 92] } else { [176, 172, 164] }, Some(C_PAVE), &stroke((s.w + if r.bridge { 1.2 } else { 4.0 }) * pxm, None)); }
        }
    }
    for (r, s) in &roads {
        if let Some(p) = path_of(&[&r.pts], &to_px, false) {
            pt.stroke(&p, s.col, Some(s.class), &stroke(s.w * pxm, None));
            if s.rank >= 5 && s.w >= 6.0 && !r.kind.ends_with("_link") {
                pt.stroke(&p, [232, 232, 224], None, &stroke(0.16 * pxm, Some(vec![2.5 * pxm, 6.0 * pxm])));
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
                    if let Some(p) = path_of(&[&pts], &to_px, false) { pt.stroke(&p, [226, 226, 218], None, &stroke(0.15 * pxm, None)); }
                }
            }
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
    for bl in data.buildings.iter().filter(|b| b.own) {
        if !bl.part {
            let bb = bbox_of(&bl.poly.outer);
            if parts.iter().any(|(pb, pc)| pb[0] >= bb[0] && pb[2] <= bb[2] && pb[1] >= bb[1] && pb[3] <= bb[3] && point_in_ring(*pc, &bl.poly.outer)) { continue; }
        }
        add_building(bl, &loc, &h_loc, &mut walls, &mut plain, &mut colliders, &mut labels);
    }

    // ---- Straßen lokal + Knoten-Grad (für Gehweg-Unterbrechungen an Kreuzungen)
    struct LRoad<'a> { r: &'a Road, s: RStyle, pts: Vec<V2> }
    let lroads: Vec<LRoad> = data.roads.iter().filter(|r| r.foot.as_deref() != Some("crossing")).filter_map(|r| road_style(r).map(|s| LRoad { r, s, pts: dedupe_line(r.pts.iter().map(|p| loc(*p)).collect()) })).filter(|lr| lr.pts.len() >= 2).collect();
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
            for sgn in [-0.7175f32, 0.7175] {
                let pa = [a.p[0] + nrm[0] * sgn, a.p[1] + nrm[1] * sgn];
                let pb = [bq.p[0] + nrm[0] * sgn, bq.p[1] + nrm[1] * sgn];
                add_beam(&mut plain, [pa[0], ya + 0.17, pa[1]], [pb[0], yb + 0.17, pb[1]], 0.07, 0.15, tcol([120, 116, 110], P_METAL, 0.2));
            }
            if (a.s / 0.65).fract() < 1.6 / 0.65 - 1.0 || true {
                let yaw = (-a.t[1]).atan2(a.t[0]);
                add_box(&mut plain, [a.p[0], ya + 0.05, a.p[1]], [0.26, 0.13, 2.6], yaw + 0.0, tcol([110, 104, 98], P_MASONRY, rnd(a.s as u64)));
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
fn add_car(m: &mut MeshBuf, p: V2, y: f32, yaw: f32, seed: u64, cols: &mut Vec<Collider>) {
    let (s, c) = yaw.sin_cos();
    let col = at_car_palette(seed);
    let paint = tcol(col, P_CARPAINT, rnd(seed));
    let glass = tcol([24, 30, 38], P_GLASS, 0.2);
    let tyre = tcol([22, 22, 24], P_RUBBER, 0.2);
    let r = |x: f32, z: f32| [p[0] + x * c + z * s, p[1] - x * s + z * c];
    let l = 0.95 + rnd(seed + 7) * 0.2;
    let c0 = r(0.0, 0.0);
    add_box(m, [c0[0], y + 0.28, c0[1]], [4.25 * l, 0.62, 1.8], yaw, paint);
    let c1 = r(-0.25 * l, 0.0);
    add_box(m, [c1[0], y + 0.9, c1[1]], [2.1 * l, 0.5, 1.62], yaw, glass);
    let c2 = r(-0.2 * l, 0.0);
    add_box(m, [c2[0], y + 1.4, c2[1]], [1.9 * l, 0.05, 1.5], yaw, paint);
    for (x, z) in [(-1.3, -0.82), (-1.3, 0.82), (1.3, -0.82), (1.3, 0.82)] {
        let w = r(x * l, z);
        add_box(m, [w[0], y, w[1]], [0.66, 0.66, 0.22], yaw, tyre);
    }
    let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
    let ring: Vec<V2> = [(-2.1, -0.9), (2.1, -0.9), (2.1, 0.9), (-2.1, 0.9)].iter().map(|(x, z)| r(*x * l, *z)).collect();
    for q in &ring { mn = [mn[0].min(q[0]), mn[1].min(q[1])]; mx = [mx[0].max(q[0]), mx[1].max(q[1])]; }
    cols.push(Collider { min: mn, max: mx, ring });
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

fn add_tree(m: &mut MeshBuf, base: [f32; 3], h: f32, r: f32, g: [u8; 3], trunk: bool, broad: bool) {
    let col = tcol(g, P_FOLIAGE, (base[0] * 13.0 + base[2] * 7.0).abs());
    let up = |y: f32| [base[0], base[1] + y, base[2]];
    if trunk || broad {
        let t = tcol([86, 66, 48], P_WOOD, 0.5);
        add_cyl(m, base, 0.16, h * 0.42, 6, t);
    }
    if broad {
        let (r1, r2) = (r * 1.5, r * 1.9);
        let ring = |y: f32, rad: f32, i: usize| { let a = i as f32 / 7.0 * std::f32::consts::TAU; [base[0] + a.cos() * rad, base[1] + y, base[2] + a.sin() * rad] };
        for i in 0..7 {
            let am = (i as f32 + 0.5) / 7.0 * std::f32::consts::TAU;
            let out = [am.cos(), 0.2, am.sin()];
            let mid = [am.cos(), 0.6, am.sin()];
            for (a, b, cc, dd, want) in [
                (ring(h * 0.38, r1, i), ring(h * 0.38, r1, i + 1), ring(h * 0.62, r2, i + 1), ring(h * 0.62, r2, i), out),
                (ring(h * 0.62, r2, i), ring(h * 0.62, r2, i + 1), ring(h * 0.88, r1 * 0.8, i + 1), ring(h * 0.88, r1 * 0.8, i), mid),
            ] {
                m.tri([a, b, cc], [[0.0; 2]; 3], want, col);
                m.tri([a, cc, dd], [[0.0; 2]; 3], want, col);
            }
            m.tri([ring(h * 0.88, r1 * 0.8, i), ring(h * 0.88, r1 * 0.8, i + 1), up(h)], [[0.0; 2]; 3], [0.0, 1.0, 0.0], col);
            m.tri([ring(h * 0.38, r1, i), ring(h * 0.38, r1, i + 1), up(h * 0.34)], [[0.0; 2]; 3], [0.0, -1.0, 0.0], col);
        }
        return;
    }
    for (ring_y, rad, apex_y, shade) in [(h * 0.22, r, h * 0.66, 0.85f32), (h * 0.5, r * 0.72, h, 1.0)] {
        let c = [col[0] * shade, col[1] * shade, col[2] * shade, col[3]];
        for s in 0..6 {
            let (a0, a1) = (s as f32 / 6.0 * std::f32::consts::TAU, (s + 1) as f32 / 6.0 * std::f32::consts::TAU);
            let p0 = [base[0] + a0.cos() * rad, base[1] + ring_y, base[2] + a0.sin() * rad];
            let p1 = [base[0] + a1.cos() * rad, base[1] + ring_y, base[2] + a1.sin() * rad];
            let am = (a0 + a1) / 2.0;
            m.tri([p0, p1, up(apex_y)], [[0.0; 2]; 3], [am.cos(), 0.6, am.sin()], c);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn add_building(
    b: &Building,
    loc: &impl Fn([f64; 2]) -> V2,
    h_loc: &impl Fn(f32, f32) -> f32,
    walls: &mut MeshBuf,
    plain: &mut MeshBuf,
    colliders: &mut Vec<Collider>,
    labels: &mut Vec<LabelB>,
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
    let fclass = if brick_like || (given.is_none() && houselike && seed % 100 < 24) { F_BRICK }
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
    let wc = tcol(wall_col, fclass, seed01);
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
    emit_walls(walls, &ring);
    for h in &holes { emit_walls(walls, h); }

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

    if b.min_h < 2.5 {
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &ring { mn = [mn[0].min(p[0]), mn[1].min(p[1])]; mx = [mx[0].max(p[0]), mx[1].max(p[1])]; }
        colliders.push(Collider { min: mn, max: mx, ring: ring.clone() });
    }
    if b.major {
        if let Some(name) = &b.name { labels.push(LabelB { pos: [centroid[0], y1 + rh + 6.0, centroid[1]], text: name.clone(), major: true }); }
    }
}
