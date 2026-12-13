//! Geodäsie: WGS84 -> Web-Mercator -> lokales metrisches Spielkoordinatensystem (1 Einheit = 1 m).
use bevy::prelude::Resource;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const R: f64 = 6_378_137.0;
pub const MERC: f64 = 2.0 * PI * R;
pub const ZOOM: u32 = 16;
/// Kantenlänge einer Kachel in Mercator-Metern (wahre Länge = TS * cos(lat)).
pub const TS: f64 = MERC / 65536.0;

pub fn merc(lat: f64, lon: f64) -> [f64; 2] {
    [R * lon.to_radians(), R * (PI / 4.0 + lat.to_radians() / 2.0).tan().ln()]
}
pub fn unmerc(p: [f64; 2]) -> (f64, f64) {
    let lon = (p[0] / R).to_degrees();
    let lat = (2.0 * (p[1] / R).exp().atan() - PI / 2.0).to_degrees();
    (lat, lon)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, PartialOrd, Ord)]
pub struct TileKey {
    pub x: i32,
    pub y: i32,
}
impl TileKey {
    pub fn from_merc(m: [f64; 2]) -> Self {
        TileKey { x: ((m[0] + MERC / 2.0) / TS).floor() as i32, y: ((MERC / 2.0 - m[1]) / TS).floor() as i32 }
    }
    pub fn min_x(&self) -> f64 { self.x as f64 * TS - MERC / 2.0 }
    pub fn max_y(&self) -> f64 { MERC / 2.0 - self.y as f64 * TS }
    pub fn center(&self) -> [f64; 2] { [self.min_x() + TS / 2.0, self.max_y() - TS / 2.0] }
    /// (min_x, min_y, max_x, max_y) in Mercator
    pub fn bounds(&self) -> [f64; 4] { [self.min_x(), self.max_y() - TS, self.min_x() + TS, self.max_y()] }
    pub fn latlon_bbox(&self) -> (f64, f64, f64, f64) {
        let b = self.bounds();
        let (s, w) = unmerc([b[0], b[1]]);
        let (n, e) = unmerc([b[2], b[3]]);
        (s, w, n, e)
    }
}

/// Ursprung des lokalen Spielkoordinatensystems. `k` = cos(Breite): wahre Meter pro Mercator-Meter.
#[derive(Resource, Clone, Copy, Debug)]
pub struct Origin {
    pub ox: f64,
    pub oy: f64,
    pub k: f64,
}
impl Origin {
    pub fn from_latlon(lat: f64, lon: f64) -> Self {
        let m = merc(lat, lon);
        Origin { ox: m[0], oy: m[1], k: lat.to_radians().cos() }
    }
    /// Mercator -> (x, z) in Spielmetern. Norden = -z.
    pub fn to_world(&self, m: [f64; 2]) -> (f32, f32) {
        (((m[0] - self.ox) * self.k) as f32, (-(m[1] - self.oy) * self.k) as f32)
    }
    pub fn to_merc(&self, x: f32, z: f32) -> [f64; 2] {
        [self.ox + x as f64 / self.k, self.oy - z as f64 / self.k]
    }
    pub fn tile_translation(&self, key: TileKey) -> (f32, f32) { self.to_world(key.center()) }
    /// Aktuelle Breite/Länge einer Weltposition.
    pub fn latlon(&self, x: f32, z: f32) -> (f64, f64) { unmerc(self.to_merc(x, z)) }
    /// Ursprung verschieben (Gleitkomma-Genauigkeit), k bleibt.
    pub fn shift(&mut self, x: f32, z: f32) {
        let m = self.to_merc(x, z);
        self.ox = m[0];
        self.oy = m[1];
    }
}

pub fn bbox_of(pts: &[[f64; 2]]) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for p in pts {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    b
}
pub fn point_in_ring(p: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut j = ring.len().wrapping_sub(1);
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}
