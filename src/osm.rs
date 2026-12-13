//! OpenStreetMap-Daten: Overpass-Abruf (z15-Elternkachel -> vier z16-Spielkacheln), Slimming, Disk-Cache.
use crate::dem::http;
use crate::geo::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

type P = [f64; 2];

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Poly {
    pub outer: Vec<P>,
    pub holes: Vec<Vec<P>>,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Building {
    pub poly: Poly,
    pub h: Option<f32>,
    pub min_h: f32,
    pub levels: Option<f32>,
    pub roof_levels: Option<f32>,
    pub roof_h: Option<f32>,
    pub roof_shape: String,
    pub colour: Option<String>,
    pub roof_colour: Option<String>,
    pub kind: String,
    pub name: Option<String>,
    pub part: bool,
    pub own: bool,
    pub major: bool,
    #[serde(default)] pub start: Option<f32>,
    #[serde(default)] pub material: String,
    #[serde(default)] pub hist: String,
    #[serde(default)] pub shop: bool,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Road {
    pub pts: Vec<P>,
    pub kind: String,
    pub name: Option<String>,
    pub refn: Option<String>,
    pub lanes: Option<f32>,
    pub width: Option<f32>,
    pub bridge: bool,
    #[serde(default)] pub sidewalk: Option<String>,
    #[serde(default)] pub surface: Option<String>,
    #[serde(default)] pub foot: Option<String>,
    #[serde(default)] pub park_l: Option<String>,
    #[serde(default)] pub park_r: Option<String>,
    #[serde(default)] pub lit_no: bool,
    #[serde(default)] pub tunnel: bool,
}
/// Straßenmöbel & Kleinteile (Punktobjekte)
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Furn {
    pub p: P,
    pub kind: String,
    pub dir: Option<f32>,
}
/// Zäune, Mauern, Hecken
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Barrier {
    pub pts: Vec<P>,
    pub kind: String,
    pub height: Option<f32>,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Area {
    pub poly: Poly,
    pub kind: String,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Line {
    pub pts: Vec<P>,
    pub kind: String,
    pub width: Option<f32>,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Poi {
    pub p: P,
    pub name: String,
    pub kind: String,
    pub major: bool,
    #[serde(default)] pub seating: Option<bool>,
}
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct TileData {
    pub buildings: Vec<Building>,
    pub roads: Vec<Road>,
    pub areas: Vec<Area>,
    pub lines: Vec<Line>,
    pub trees: Vec<P>,
    pub pois: Vec<Poi>,
    #[serde(default)] pub furn: Vec<Furn>,
    #[serde(default)] pub barriers: Vec<Barrier>,
}

// ---------------------------------------------------------------- Netzwerk
const MIRRORS: &[&str] = &[
    "https://overpass-api.de/api/interpreter",
    "https://overpass.private.coffee/api/interpreter",
    "https://maps.mail.ru/osm/tools/overpass/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
];
static PREFERRED: AtomicUsize = AtomicUsize::new(0);
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());
pub fn last_error() -> String { LAST_ERROR.lock().unwrap().clone() }

struct Slots(Mutex<usize>, Condvar);
fn slots() -> &'static Slots {
    static S: OnceLock<Slots> = OnceLock::new();
    S.get_or_init(|| Slots(Mutex::new(2), Condvar::new()))
}
fn mirrors() -> Vec<String> {
    match std::env::var("DEUTSCHLAND3D_OVERPASS") {
        Ok(v) if !v.trim().is_empty() => v.split(',').map(|s| s.trim().to_string()).collect(),
        _ => MIRRORS.iter().map(|s| s.to_string()).collect(),
    }
}

fn overpass(query: &str) -> Result<Value, String> {
    {
        let mut g = slots().0.lock().unwrap();
        while *g == 0 { g = slots().1.wait(g).unwrap(); }
        *g -= 1;
    }
    let res = (|| {
        let ms = mirrors();
        let mut err = String::from("kein Spiegel erreichbar");
        for round in 0..3 {
            for i in 0..ms.len() {
                let idx = (PREFERRED.load(Ordering::Relaxed) + i) % ms.len();
                match http().post(&ms[idx]).form(&[("data", query)]).send() {
                    Ok(r) if r.status().is_success() => match r.json::<Value>() {
                        Ok(v) => {
                            PREFERRED.store(idx, Ordering::Relaxed);
                            LAST_ERROR.lock().unwrap().clear();
                            return Ok(v);
                        }
                        Err(e) => err = format!("{}: ungültige Antwort ({e})", ms[idx]),
                    },
                    Ok(r) => err = format!("{}: HTTP {}", ms[idx], r.status()),
                    Err(e) => err = format!("{}: {e}", ms[idx]),
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2 + round * 3));
        }
        *LAST_ERROR.lock().unwrap() = err.clone();
        Err(err)
    })();
    *slots().0.lock().unwrap() += 1;
    slots().1.notify_one();
    res
}

fn query_for(s: f64, w: f64, n: f64, e: f64) -> String {
    format!(
        r#"[out:json][timeout:80][maxsize:268435456][bbox:{s:.6},{w:.6},{n:.6},{e:.6}];
(
way["building"];way["building:part"];relation["building"]["type"="multipolygon"];
way["highway"]["highway"!~"^(proposed|construction|razed|abandoned|platform|bus_stop|elevator|corridor|via_ferrata|raceway)$"];
way["railway"~"^(rail|light_rail|tram|subway|narrow_gauge|funicular|miniature)$"];
way["waterway"~"^(river|stream|canal|drain|ditch)$"];
way["natural"~"^(water|wood|scrub|heath|grassland|wetland|sand|beach|bare_rock|scree)$"];
relation["natural"="water"];
way["landuse"];
way["leisure"~"^(park|garden|pitch|playground|golf_course|stadium|common|dog_park|sports_centre|nature_reserve)$"];
way["amenity"="parking"];
way["barrier"~"^(fence|wall|retaining_wall|hedge|city_wall|guard_rail|handrail)$"];
node["natural"="tree"];
node["amenity"~"^(waste_basket|bench|recycling|waste_disposal|bicycle_parking|drinking_water|vending_machine|post_box|telephone|shelter|charging_station|fountain)$"];
node["highway"~"^(bus_stop|street_lamp|traffic_signals|stop|give_way|crossing)$"];
node["emergency"="fire_hydrant"];node["barrier"~"^(bollard|lift_gate)$"];
node["man_made"~"^(street_cabinet|flagpole|water_tap)$"];
node["railway"~"^(level_crossing|crossing)$"];
way["amenity"="biergarten"];way["leisure"="outdoor_seating"];
node["name"]["tourism"];node["name"]["historic"];
node["name"]["amenity"~"^(place_of_worship|townhall|theatre|museum|university|hospital|cinema|library|restaurant|cafe|pub|bar|fast_food|bank|pharmacy|police|fire_station|school|marketplace)$"];
node["name"]["shop"];node["name"]["railway"~"^(station|halt|tram_stop)$"];
);
out geom qt;"#
    )
}

// ---------------------------------------------------------------- Slimming
fn tag<'a>(el: &'a Value, k: &str) -> Option<&'a str> { el.get("tags")?.get(k)?.as_str() }
fn num(s: Option<&str>) -> Option<f32> {
    let s = s?.trim();
    let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',' || c == '-')).unwrap_or(s.len());
    s[..end].replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite())
}
fn geom(v: &Value) -> Vec<P> {
    v.as_array().map(|a| a.iter().filter_map(|g| Some(merc(g.get("lat")?.as_f64()?, g.get("lon")?.as_f64()?))).collect()).unwrap_or_default()
}
fn close_ring(mut r: Vec<P>) -> Option<Vec<P>> {
    if r.len() >= 2 && r[0] == r[r.len() - 1] { r.pop(); }
    (r.len() >= 3).then_some(r)
}
fn assemble(members: &[&Value]) -> Vec<Vec<P>> {
    let mut segs: Vec<Vec<P>> = members.iter().map(|m| geom(&m["geometry"])).filter(|g| g.len() > 1).collect();
    let mut rings = vec![];
    while let Some(mut cur) = segs.pop() {
        loop {
            if cur.len() > 3 && cur[0] == cur[cur.len() - 1] { break; }
            let last = cur[cur.len() - 1];
            let mut found = None;
            for (i, s) in segs.iter().enumerate() {
                if s[0] == last { found = Some((i, false)); break; }
                if s[s.len() - 1] == last { found = Some((i, true)); break; }
            }
            match found {
                Some((i, rev)) => {
                    let mut s = segs.swap_remove(i);
                    if rev { s.reverse(); }
                    cur.extend_from_slice(&s[1..]);
                }
                None => break,
            }
        }
        if cur.len() > 3 && cur[0] == cur[cur.len() - 1] { if let Some(r) = close_ring(cur) { rings.push(r); } }
    }
    rings
}
fn multipolygon(el: &Value) -> Vec<Poly> {
    let mem = el.get("members").and_then(|m| m.as_array()).cloned().unwrap_or_default();
    let outer: Vec<&Value> = mem.iter().filter(|m| m["type"] == "way" && m["role"] != "inner").collect();
    let inner: Vec<&Value> = mem.iter().filter(|m| m["type"] == "way" && m["role"] == "inner").collect();
    let mut polys: Vec<Poly> = assemble(&outer).into_iter().map(|o| Poly { outer: o, holes: vec![] }).collect();
    for h in assemble(&inner) {
        if let Some(p) = polys.iter_mut().find(|p| point_in_ring(h[0], &p.outer)) { p.holes.push(h); }
    }
    polys
}
fn area_kind(el: &Value) -> Option<&'static str> {
    let t = |k| tag(el, k).unwrap_or("");
    let (nat, lu, le) = (t("natural"), t("landuse"), t("leisure"));
    Some(match (nat, lu, le) {
        ("water", _, _) | (_, "reservoir", _) => "water",
        ("wood", _, _) | (_, "forest", _) => "forest",
        ("scrub", _, _) | ("heath", _, _) => "scrub",
        ("wetland", _, _) => "wetland",
        ("sand", _, _) | ("beach", _, _) => "sand",
        ("bare_rock", _, _) | ("scree", _, _) => "rock",
        ("grassland", _, _) | (_, "grass", _) | (_, "meadow", _) | (_, "village_green", _) | (_, "recreation_ground", _) => "grass",
        (_, "farmland", _) | (_, "orchard", _) | (_, "vineyard", _) | (_, "plant_nursery", _) | (_, "farmyard", _) => "farm",
        (_, "residential", _) => "resid",
        (_, "industrial", _) | (_, "military", _) | (_, "quarry", _) => "indus",
        (_, "commercial", _) | (_, "retail", _) => "commercial",
        (_, "cemetery", _) => "cemetery",
        (_, "allotments", _) => "allot",
        (_, "railway", _) => "railland",
        (_, "construction", _) | (_, "brownfield", _) | (_, "greenfield", _) => "bare",
        (_, _, "park") | (_, _, "garden") | (_, _, "common") | (_, _, "dog_park") | (_, _, "nature_reserve") => "park",
        (_, _, "golf_course") => "grass",
        (_, _, "pitch") | (_, _, "stadium") | (_, _, "sports_centre") => "pitch",
        (_, _, "playground") => "play",
        (_, _, "outdoor_seating") => "terrace",
        _ if t("amenity") == "biergarten" => "terrace",
        _ if t("amenity") == "parking" => "parking",
        _ => return None,
    })
}

fn furn_of(el: &Value) -> Option<Furn> {
    let t = |k| tag(el, k).unwrap_or("");
    let kind = match (t("amenity"), t("highway"), t("emergency"), t("barrier"), t("man_made"), t("railway")) {
        ("waste_basket", ..) => "waste_basket",
        ("bench", ..) => "bench",
        ("recycling", ..) | ("waste_disposal", ..) => "recycling",
        ("bicycle_parking", ..) => "bike_parking",
        ("drinking_water", ..) => "water",
        ("post_box", ..) => "post_box",
        ("telephone", ..) => "telephone",
        ("shelter", ..) => "shelter",
        ("fountain", ..) => "fountain",
        (_, "bus_stop", ..) => "bus_stop",
        (_, "street_lamp", ..) => "street_lamp",
        (_, "traffic_signals", ..) => "traffic_signals",
        (_, "stop", ..) => "stop",
        (_, "give_way", ..) => "give_way",
        (_, "crossing", ..) => "crossing",
        (_, _, "fire_hydrant", ..) => "hydrant",
        (_, _, _, "bollard", ..) | (_, _, _, "lift_gate", ..) => "bollard",
        (_, _, _, _, "street_cabinet", _) => "cabinet",
        (_, _, _, _, "flagpole", _) => "flagpole",
        (_, _, _, _, _, "level_crossing") | (_, _, _, _, _, "crossing") => "level_crossing",
        _ => return None,
    };
    Some(Furn { p: merc(el.get("lat")?.as_f64()?, el.get("lon")?.as_f64()?), kind: kind.into(), dir: num(tag(el, "direction")) })
}
fn poi_of(el: &Value) -> Option<Poi> {
    let name = tag(el, "name")?.to_string();
    let p = merc(el.get("lat")?.as_f64()?, el.get("lon")?.as_f64()?);
    let t = |k| tag(el, k).unwrap_or("");
    let am = t("amenity");
    let major = !t("tourism").is_empty() && t("tourism") != "hotel" && t("tourism") != "apartment" && t("tourism") != "guest_house"
        || !t("historic").is_empty()
        || matches!(am, "place_of_worship" | "townhall" | "theatre" | "museum" | "university" | "hospital")
        || matches!(t("railway"), "station");
    let kind = [t("tourism"), t("historic"), am, t("shop"), t("railway")].into_iter().find(|s| !s.is_empty()).unwrap_or("poi").to_string();
    let seating = match t("outdoor_seating") { "yes" => Some(true), "no" => Some(false), _ => None };
    Some(Poi { p, name, kind, major, seating })
}

fn building_of(el: &Value, poly: Poly, part: bool) -> Building {
    let t = |k| tag(el, k);
    let kind = t("building").unwrap_or("yes").to_string();
    let major = t("historic").is_some() || t("tourism").is_some()
        || matches!(t("amenity"), Some("place_of_worship" | "townhall" | "theatre" | "museum" | "university" | "hospital"))
        || matches!(kind.as_str(), "cathedral" | "church" | "castle" | "chapel" | "mosque" | "synagogue" | "temple" | "palace");
    Building {
        poly,
        h: num(t("height")),
        min_h: num(t("min_height")).unwrap_or(0.0),
        levels: num(t("building:levels")),
        roof_levels: num(t("roof:levels")),
        roof_h: num(t("roof:height")),
        roof_shape: t("roof:shape").unwrap_or("").to_string(),
        colour: t("building:colour").or(t("colour")).map(String::from),
        roof_colour: t("roof:colour").map(String::from),
        kind,
        name: t("name").map(String::from),
        part,
        own: false,
        major,
        start: t("start_date").or(t("construction_date")).and_then(|d| num(Some(d.trim_start_matches(['~', 'C', 'c', ' '])))).filter(|y| *y > 800.0 && *y < 2100.0),
        material: t("building:material").or(t("building:facade:material")).unwrap_or("").to_string(),
        hist: [t("historic"), t("man_made"), t("tourism")].into_iter().flatten().find(|s| !s.is_empty()).unwrap_or("").to_string(),
        shop: t("shop").is_some() || matches!(t("amenity").unwrap_or(""), "restaurant" | "cafe" | "bar" | "pub" | "fast_food" | "bank" | "pharmacy" | "ice_cream"),
    }
}

pub fn slim(v: &Value) -> TileData {
    let mut out = TileData::default();
    let els = v.get("elements").and_then(|e| e.as_array()).cloned().unwrap_or_default();
    for el in &els {
        let ty = el["type"].as_str().unwrap_or("");
        if ty == "node" {
            if tag(el, "natural") == Some("tree") {
                if let (Some(la), Some(lo)) = (el["lat"].as_f64(), el["lon"].as_f64()) { out.trees.push(merc(la, lo)); }
            } else {
                if let Some(f) = furn_of(el) { out.furn.push(f); }
                if let Some(p) = poi_of(el) { out.pois.push(p); }
            }
            continue;
        }
        let is_b = tag(el, "building").is_some_and(|b| b != "no");
        let is_part = tag(el, "building:part").is_some_and(|b| b != "no");
        if ty == "relation" {
            for poly in multipolygon(el) {
                if is_b { out.buildings.push(building_of(el, poly, false)); }
                else if let Some(k) = area_kind(el) { out.areas.push(Area { poly, kind: k.into() }); }
            }
            continue;
        }
        let g = geom(&el["geometry"]);
        if g.len() < 2 { continue; }
        if is_b || is_part {
            if let Some(r) = close_ring(g) { out.buildings.push(building_of(el, Poly { outer: r, holes: vec![] }, !is_b)); }
            continue;
        }
        if let Some(bk) = tag(el, "barrier") {
            if matches!(bk, "fence" | "wall" | "retaining_wall" | "hedge" | "city_wall" | "guard_rail" | "handrail") {
                out.barriers.push(Barrier { pts: g, kind: bk.into(), height: num(tag(el, "height")) });
            }
            continue;
        }
        if let Some(hw) = tag(el, "highway") {
            let closed = g.len() > 3 && g[0] == g[g.len() - 1];
            if tag(el, "area") == Some("yes") && closed {
                if let Some(r) = close_ring(g) { out.areas.push(Area { poly: Poly { outer: r, holes: vec![] }, kind: "plaza".into() }); }
                continue;
            }
            if matches!(tag(el, "tunnel"), Some("culvert")) { continue; }
            out.roads.push(Road {
                pts: g,
                kind: hw.to_string(),
                name: tag(el, "name").map(String::from),
                refn: tag(el, "ref").map(String::from),
                lanes: num(tag(el, "lanes")),
                width: num(tag(el, "width")),
                bridge: matches!(tag(el, "bridge"), Some(b) if b != "no"),
                sidewalk: tag(el, "sidewalk").map(String::from),
                surface: tag(el, "surface").map(String::from),
                foot: tag(el, "footway").map(String::from),
                park_l: tag(el, "parking:lane:left").or(tag(el, "parking:lane:both")).or(tag(el, "parking:left")).map(String::from),
                park_r: tag(el, "parking:lane:right").or(tag(el, "parking:lane:both")).or(tag(el, "parking:right")).map(String::from),
                lit_no: tag(el, "lit") == Some("no"),
                tunnel: matches!(tag(el, "tunnel"), Some("yes")),
            });
            continue;
        }
        if let Some(rw) = tag(el, "railway") {
            if !matches!(tag(el, "tunnel"), Some("yes")) { out.lines.push(Line { pts: g, kind: format!("rail:{rw}"), width: None }); }
            continue;
        }
        if let Some(ww) = tag(el, "waterway") {
            if !matches!(tag(el, "tunnel"), Some("yes" | "culvert")) { out.lines.push(Line { pts: g, kind: format!("water:{ww}"), width: num(tag(el, "width")) }); }
            continue;
        }
        if let Some(k) = area_kind(el) {
            if let Some(r) = close_ring(g) { out.areas.push(Area { poly: Poly { outer: r, holes: vec![] }, kind: k.into() }); }
        }
    }
    out
}

fn inside(b: [f64; 4], bb: [f64; 4]) -> bool { b[0] <= bb[2] && b[2] >= bb[0] && b[1] <= bb[3] && b[3] >= bb[1] }

/// Schneidet die Spielkachel `key` aus dem Eltern-Datensatz.
fn slice(raw: &TileData, key: TileKey) -> TileData {
    let tb = key.bounds();
    let margin = 40.0;
    let wide = [tb[0] - margin, tb[1] - margin, tb[2] + margin, tb[3] + margin];
    let mut t = TileData::default();
    for b in &raw.buildings {
        let bb = bbox_of(&b.poly.outer);
        if !inside(bb, tb) { continue; }
        let c = [(bb[0] + bb[2]) / 2.0, (bb[1] + bb[3]) / 2.0];
        let own = c[0] >= tb[0] && c[0] < tb[2] && c[1] > tb[1] && c[1] <= tb[3];
        if own || b.part {
            let mut b = b.clone();
            b.own = own;
            t.buildings.push(b);
        }
    }
    t.roads = raw.roads.iter().filter(|r| inside(bbox_of(&r.pts), wide)).cloned().collect();
    t.areas = raw.areas.iter().filter(|a| inside(bbox_of(&a.poly.outer), wide)).cloned().collect();
    let pin = |p: &P| p[0] >= tb[0] && p[0] < tb[2] && p[1] > tb[1] && p[1] <= tb[3];
    t.barriers = raw.barriers.iter().filter(|l| inside(bbox_of(&l.pts), wide)).cloned().collect();
    t.furn = raw.furn.iter().filter(|f| pin(&f.p)).cloned().collect();
    t.lines = raw.lines.iter().filter(|l| inside(bbox_of(&l.pts), wide)).cloned().collect();
    t.trees = raw.trees.iter().filter(|p| pin(p)).cloned().collect();
    t.pois = raw.pois.iter().filter(|p| pin(&p.p)).cloned().collect();
    t
}

// ---------------------------------------------------------------- Cache + Laden
fn tile_file(cache: &Path, k: TileKey) -> PathBuf { cache.join("osm-v3").join(format!("16_{}_{}.json", k.x, k.y)) }
fn parent_locks() -> &'static Mutex<HashMap<(i32, i32), Arc<Mutex<()>>>> {
    static L: OnceLock<Mutex<HashMap<(i32, i32), Arc<Mutex<()>>>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(HashMap::new()))
}
fn read_cached(cache: &Path, k: TileKey) -> Option<TileData> {
    serde_json::from_slice(&std::fs::read(tile_file(cache, k)).ok()?).ok()
}

pub fn load_tile(cache: &Path, key: TileKey) -> Result<TileData, String> {
    if let Some(t) = read_cached(cache, key) { return Ok(t); }
    let parent = (key.x >> 1, key.y >> 1);
    let lock = parent_locks().lock().unwrap().entry(parent).or_default().clone();
    let _g = lock.lock().unwrap();
    if let Some(t) = read_cached(cache, key) { return Ok(t); }
    let pk = [(parent.0 * 2, parent.1 * 2), (parent.0 * 2 + 1, parent.1 * 2), (parent.0 * 2, parent.1 * 2 + 1), (parent.0 * 2 + 1, parent.1 * 2 + 1)];
    let (s, w, _, _) = TileKey { x: pk[2].0, y: pk[2].1 }.latlon_bbox();
    let (_, _, n, e) = TileKey { x: pk[1].0, y: pk[1].1 }.latlon_bbox();
    let raw = slim(&overpass(&query_for(s, w, n, e))?);
    for (x, y) in pk {
        let k = TileKey { x, y };
        let f = tile_file(cache, k);
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let tmp = f.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&slice(&raw, k)).unwrap_or_default()).is_ok() { let _ = std::fs::rename(&tmp, &f); }
    }
    read_cached(cache, key).ok_or_else(|| "Cache-Schreibfehler".to_string())
}

// ---------------------------------------------------------------- Ortssuche (Nominatim)
pub fn search(q: &str) -> Result<(f64, f64, String), String> {
    let r = http()
        .get("https://nominatim.openstreetmap.org/search")
        .query(&[("q", q), ("format", "json"), ("limit", "1"), ("countrycodes", "de")])
        .send()
        .map_err(|e| e.to_string())?;
    let v: Value = r.json().map_err(|e| e.to_string())?;
    let f = v.get(0).ok_or("Nichts gefunden")?;
    let lat = f["lat"].as_str().and_then(|s| s.parse().ok()).ok_or("Antwort ungültig")?;
    let lon = f["lon"].as_str().and_then(|s| s.parse().ok()).ok_or("Antwort ungültig")?;
    Ok((lat, lon, f["display_name"].as_str().unwrap_or(q).to_string()))
}
