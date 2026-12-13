//! Höhenmodell: Terrarium-Kacheln (Zoom 14, ~6 m Auflösung), global geteilt zwischen Threads.
use crate::geo::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

const DZ: i32 = 14;
type Grid = Arc<Vec<f32>>;
static STORE: OnceLock<RwLock<HashMap<(i32, i32), Option<Grid>>>> = OnceLock::new();
fn store() -> &'static RwLock<HashMap<(i32, i32), Option<Grid>>> { STORE.get_or_init(|| RwLock::new(HashMap::new())) }

pub fn http() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent("Deutschland3D/0.1 (Open-Source-Spiel; OSM-Daten)")
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .expect("http client")
    })
}

fn decode(bytes: &[u8]) -> Option<Vec<f32>> {
    let dec = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0u8; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).ok()?;
    let ch = match info.color_type { png::ColorType::Rgb => 3, png::ColorType::Rgba => 4, _ => return None };
    if info.width != 256 || info.height != 256 { return None; }
    let mut out = Vec::with_capacity(256 * 256);
    for i in 0..256 * 256 {
        let (r, g, b) = (buf[i * ch] as f32, buf[i * ch + 1] as f32, buf[i * ch + 2] as f32);
        out.push(r * 256.0 + g + b / 256.0 - 32768.0);
    }
    Some(out)
}

fn load_one(cache: &Path, x: i32, y: i32) -> Option<Grid> {
    let max = 1 << DZ;
    if x < 0 || y < 0 || x >= max || y >= max { return None; }
    let file: PathBuf = cache.join("dem").join(format!("{DZ}_{x}_{y}.png"));
    let bytes = if let Ok(b) = std::fs::read(&file) {
        b
    } else {
        let url = format!("https://s3.amazonaws.com/elevation-tiles-prod/terrarium/{DZ}/{x}/{y}.png");
        let mut got = None;
        for _ in 0..3 {
            if let Ok(resp) = http().get(&url).send() {
                if resp.status().is_success() {
                    if let Ok(b) = resp.bytes() { got = Some(b.to_vec()); break; }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let b = got?;
        let _ = std::fs::create_dir_all(file.parent().unwrap());
        let _ = std::fs::write(&file, &b);
        b
    };
    decode(&bytes).map(Arc::new)
}

/// Lädt die 3x3 DEM-Kacheln rund um die Spielkachel (blockierend). Idempotent.
pub fn ensure(cache: &Path, key: TileKey) {
    let (px, py) = (key.x >> 2, key.y >> 2);
    for dy in -1..=1 {
        for dx in -1..=1 {
            let k = (px + dx, py + dy);
            if store().read().unwrap().contains_key(&k) { continue; }
            let g = load_one(cache, k.0, k.1);
            store().write().unwrap().insert(k, g);
        }
    }
}

fn px(s: &HashMap<(i32, i32), Option<Grid>>, ix: i64, iy: i64) -> f32 {
    let (tx, ty) = ((ix >> 8) as i32, (iy >> 8) as i32);
    match s.get(&(tx, ty)) {
        Some(Some(g)) => g[((iy & 255) * 256 + (ix & 255)) as usize],
        _ => f32::NAN,
    }
}

/// Höhe über NN in Metern an einem Mercator-Punkt (bilinear).
pub fn height(mx: f64, my: f64) -> f32 {
    let n = (1u64 << DZ) as f64 * 256.0;
    let u = (mx + MERC / 2.0) / MERC * n - 0.5;
    let v = (MERC / 2.0 - my) / MERC * n - 0.5;
    let (iu, iv) = (u.floor(), v.floor());
    let (fu, fv) = ((u - iu) as f32, (v - iv) as f32);
    let (fu, fv) = (fu * fu * (3.0 - 2.0 * fu), fv * fv * (3.0 - 2.0 * fv));
    let s = store().read().unwrap();
    let (a, b, c, d) = (px(&s, iu as i64, iv as i64), px(&s, iu as i64 + 1, iv as i64), px(&s, iu as i64, iv as i64 + 1), px(&s, iu as i64 + 1, iv as i64 + 1));
    let fallback = [a, b, c, d].iter().copied().find(|v| !v.is_nan()).unwrap_or(0.0);
    let f = |v: f32| if v.is_nan() { fallback } else { v };
    let (a, b, c, d) = (f(a), f(b), f(c), f(d));
    (a * (1.0 - fu) + b * fu) * (1.0 - fv) + (c * (1.0 - fu) + d * fu) * fv
}
