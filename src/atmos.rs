//! Atmosphäre, Sonnenstand, Wetter (live per Open-Meteo oder manuell), Wolken, Regen/Schnee, Pfützen,
//! sowie das erweiterte PBR-Material mit prozeduralen Oberflächen (Asphalt, Pflaster, Putz, Ziegel ...).
use crate::PlayerCam;
use bevy::asset::embedded_asset;
use bevy::core_pipeline::bloom::Bloom;
use bevy::core_pipeline::fxaa::Fxaa;
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::pbr::{Atmosphere, AtmosphereSettings, DistanceFog, ExtendedMaterial, FogFalloff, MaterialExtension, NotShadowCaster, ScreenSpaceAmbientOcclusion};
use bevy::prelude::*;
use bevy::render::camera::Exposure;
use bevy::render::mesh::{Indices, PrimitiveTopology};
use bevy::render::primitives::Aabb;
use bevy::render::render_resource::{AsBindGroup, ShaderRef, ShaderType};
use bevy::render::view::NoFrustumCulling;
use std::sync::{Arc, Mutex};

pub type WMat = ExtendedMaterial<StandardMaterial, WeatherExt>;

#[derive(Asset, AsBindGroup, Reflect, Debug, Clone)]
pub struct WeatherExt {
    /// x = Schnee, y = Nässe, z = Nacht, w = Art (0 Boden, 1 Fassade, 2 Props/Dach, 3 Gehweg)
    #[uniform(100)]
    pub v: Vec4,
    #[uniform(100)]
    pub t: Vec4,
    #[texture(101)]
    #[sampler(102)]
    pub class_map: Option<Handle<Image>>,
}
impl MaterialExtension for WeatherExt {
    fn fragment_shader() -> ShaderRef { "embedded://deutschland3d/shaders/weather.wgsl".into() }
    fn deferred_fragment_shader() -> ShaderRef { "embedded://deutschland3d/shaders/weather.wgsl".into() }
}

#[derive(Clone, Copy, ShaderType, Debug)]
pub struct CloudParams {
    pub a: Vec4,
    pub b: Vec4,
    pub light: Vec4,
}
#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct CloudMaterial {
    #[uniform(0)]
    pub p: CloudParams,
}
impl Material for CloudMaterial {
    fn fragment_shader() -> ShaderRef { "embedded://deutschland3d/shaders/clouds.wgsl".into() }
    fn alpha_mode(&self) -> AlphaMode { AlphaMode::Blend }
}
#[derive(Clone, Copy, ShaderType, Debug)]
pub struct PuddleParams {
    pub a: Vec4,
    pub horizon: Vec4,
    pub zenith: Vec4,
}
#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct PuddleMaterial {
    #[uniform(0)]
    pub p: PuddleParams,
}
impl Material for PuddleMaterial {
    fn fragment_shader() -> ShaderRef { "embedded://deutschland3d/shaders/puddles.wgsl".into() }
    fn alpha_mode(&self) -> AlphaMode { AlphaMode::Blend }
}

// ------------------------------------------------------------------ Wetter
#[derive(Clone, Copy, Default, Debug)]
pub struct Target {
    pub cloud: f32,
    pub rain: f32,
    pub snow: f32,
    pub fog: f32,
    pub wind: Vec2, // m/s, Richtung in die der Wind weht (x=Ost, y=Süd)
    pub thunder: f32,
    pub temp: f32,
    pub snow_cover: f32,
}
const PRESETS: &[(&str, Target)] = &[
    ("Klar", Target { cloud: 0.05, rain: 0.0, snow: 0.0, fog: 0.0, wind: Vec2::new(1.5, 0.5), thunder: 0.0, temp: 18.0, snow_cover: 0.0 }),
    ("Heiter", Target { cloud: 0.4, rain: 0.0, snow: 0.0, fog: 0.0, wind: Vec2::new(3.0, 1.0), thunder: 0.0, temp: 16.0, snow_cover: 0.0 }),
    ("Bewölkt", Target { cloud: 0.88, rain: 0.0, snow: 0.0, fog: 0.15, wind: Vec2::new(4.0, 1.0), thunder: 0.0, temp: 12.0, snow_cover: 0.0 }),
    ("Regen", Target { cloud: 1.0, rain: 0.7, snow: 0.0, fog: 0.35, wind: Vec2::new(5.0, 2.0), thunder: 0.0, temp: 9.0, snow_cover: 0.0 }),
    ("Gewitter", Target { cloud: 1.0, rain: 1.0, snow: 0.0, fog: 0.45, wind: Vec2::new(9.0, 3.0), thunder: 1.0, temp: 14.0, snow_cover: 0.0 }),
    ("Schnee", Target { cloud: 0.95, rain: 0.0, snow: 0.8, fog: 0.35, wind: Vec2::new(2.0, 0.5), thunder: 0.0, temp: -2.0, snow_cover: 0.9 }),
    ("Nebel", Target { cloud: 0.85, rain: 0.0, snow: 0.0, fog: 1.0, wind: Vec2::new(0.5, 0.0), thunder: 0.0, temp: 4.0, snow_cover: 0.0 }),
];

#[derive(Resource)]
pub struct Weather {
    /// 0 = Live, 1.. = Preset
    pub mode: usize,
    pub live: Target,
    pub cur: Target,
    pub wet: f32,
    pub label: String,
    pub flash: f32,
    next_flash: f32,
    slot: Arc<Mutex<Option<(Target, String)>>>,
    last_fetch: f64,
    last_loc: (f64, f64),
    snap: bool,
}
impl Weather {
    pub fn new() -> Self {
        let mode = std::env::var("D3D_WEATHER").ok().and_then(|n| PRESETS.iter().position(|p| p.0.eq_ignore_ascii_case(&n)).map(|i| i + 1)).unwrap_or(0);
        Weather { mode, live: PRESETS[1].1, cur: PRESETS[1].1, wet: 0.0, label: "Live-Wetter wird geladen …".into(), flash: 0.0, next_flash: 5.0, slot: Arc::new(Mutex::new(None)), last_fetch: -1e9, last_loc: (0.0, 0.0), snap: true }
    }
    pub fn name(&self) -> String { if self.mode == 0 { format!("Live: {}", self.label) } else { PRESETS[self.mode - 1].0.to_string() } }
}

#[derive(Resource)]
pub struct Clock {
    pub offset_hours: f32,
    pub fixed_hour: Option<f32>,
}
impl Clock {
    pub fn new() -> Self {
        Clock { offset_hours: 0.0, fixed_hour: std::env::var("D3D_HOUR").ok().and_then(|s| s.parse().ok()) }
    }
}

fn wmo(code: i64, cloud: f32, temp: f32) -> Target {
    let (mut rain, mut snow, mut fog, mut thunder) = (0.0, 0.0, 0.0, 0.0);
    match code {
        45 | 48 => fog = 0.9,
        51 => rain = 0.15, 53 => rain = 0.25, 55 => rain = 0.4,
        56 | 57 => rain = 0.3,
        61 => rain = 0.35, 63 => rain = 0.65, 65 => rain = 1.0,
        66 | 67 => rain = 0.6,
        71 => snow = 0.3, 73 => snow = 0.6, 75 => snow = 1.0, 77 => snow = 0.4,
        80 => rain = 0.4, 81 => rain = 0.7, 82 => rain = 1.0,
        85 => snow = 0.5, 86 => snow = 1.0,
        95 => { rain = 0.8; thunder = 1.0 }
        96 | 99 => { rain = 1.0; thunder = 1.0 }
        _ => {}
    }
    let c = if rain + snow > 0.0 { cloud.max(0.85) } else if fog > 0.0 { cloud.max(0.8) } else { cloud };
    Target { cloud: c, rain, snow, fog, wind: Vec2::ZERO, thunder, temp, snow_cover: 0.0 }
}

fn fetch_weather(lat: f64, lon: f64, slot: Arc<Mutex<Option<(Target, String)>>>) {
    std::thread::spawn(move || {
        let url = format!("https://api.open-meteo.com/v1/forecast?latitude={lat:.3}&longitude={lon:.3}&current=temperature_2m,weather_code,cloud_cover,wind_speed_10m,wind_direction_10m,snow_depth&wind_speed_unit=ms&timezone=auto");
        let r = (|| -> Result<(Target, String), String> {
            let v: serde_json::Value = crate::dem::http().get(&url).send().map_err(|e| e.to_string())?.json().map_err(|e| e.to_string())?;
            let c = v.get("current").ok_or("keine Daten")?;
            let code = c["weather_code"].as_i64().unwrap_or(0);
            let temp = c["temperature_2m"].as_f64().unwrap_or(10.0) as f32;
            let cloud = c["cloud_cover"].as_f64().unwrap_or(30.0) as f32 / 100.0;
            let mut t = wmo(code, cloud, temp);
            let (ws, wd) = (c["wind_speed_10m"].as_f64().unwrap_or(2.0) as f32, (c["wind_direction_10m"].as_f64().unwrap_or(270.0) as f32).to_radians());
            t.wind = Vec2::new(-wd.sin(), wd.cos()) * ws * -1.0; // Wind weht aus Richtung wd
            t.wind = Vec2::new(-wd.sin() * ws, wd.cos() * ws) * -1.0;
            t.snow_cover = (c["snow_depth"].as_f64().unwrap_or(0.0) as f32 / 0.04).clamp(0.0, 1.0);
            let name = match code { 0 => "klar", 1 | 2 => "heiter", 3 => "bedeckt", 45 | 48 => "Nebel", 51..=57 => "Nieselregen", 61..=67 | 80..=82 => "Regen", 71..=77 | 85 | 86 => "Schnee", 95..=99 => "Gewitter", _ => "wechselhaft" };
            Ok((t, format!("{name}, {temp:.0} °C, Wind {:.0} km/h", ws * 3.6)))
        })();
        match r {
            Ok(x) => *slot.lock().unwrap() = Some(x),
            Err(e) => *slot.lock().unwrap() = Some((PRESETS[1].1, format!("Wetterdienst nicht erreichbar ({e})"))),
        }
    });
}

// ------------------------------------------------------------------ Sonnenstand
pub fn sun_position(lat: f64, lon: f64, unix: f64) -> (f32, f32) {
    let jd = unix / 86400.0 + 2440587.5;
    let n = jd - 2451545.0;
    let l = (280.460 + 0.9856474 * n).rem_euclid(360.0).to_radians();
    let g = (357.528 + 0.9856003 * n).rem_euclid(360.0).to_radians();
    let lam = l + (1.915f64.to_radians()) * g.sin() + (0.020f64.to_radians()) * (2.0 * g).sin();
    let eps = (23.439 - 0.0000004 * n).to_radians();
    let ra = (eps.cos() * lam.sin()).atan2(lam.cos());
    let dec = (eps.sin() * lam.sin()).asin();
    let gmst = (280.46061837 + 360.98564736629 * n).rem_euclid(360.0).to_radians();
    let h = gmst + lon.to_radians() - ra;
    let phi = lat.to_radians();
    let el = (phi.sin() * dec.sin() + phi.cos() * dec.cos() * h.cos()).asin();
    let az = h.sin().atan2(h.cos() * phi.sin() - dec.tan() * phi.cos()) + std::f64::consts::PI;
    (el.to_degrees() as f32, az.to_degrees() as f32)
}
fn smooth(a: f32, b: f32, x: f32) -> f32 { let t = ((x - a) / (b - a)).clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }
fn lerp3(a: Vec3, b: Vec3, t: f32) -> Vec3 { a + (b - a) * t }

// ------------------------------------------------------------------ Komponenten
#[derive(Component)] pub struct CloudPlane;
#[derive(Component)]
struct FarGround;
#[derive(Component)] pub struct PrecipMesh(bool);
#[derive(Component)] pub struct StreetLight(pub usize);
#[derive(Resource)] pub struct CloudMat(pub Handle<CloudMaterial>);
#[derive(Resource)] pub struct PuddleMat(pub Handle<PuddleMaterial>);
#[derive(Resource, Default)] pub struct SkyState { pub horizon: Vec3, pub zenith: Vec3, pub night: f32, pub day: f32, pub elev: f32, pub sun_dir: Vec3, pub overcast: f32 }
#[derive(Resource, Default)] pub struct NearLamps(pub Vec<Vec3>);

pub struct AtmosPlugin;
impl Plugin for AtmosPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "shaders/weather.wgsl");
        embedded_asset!(app, "shaders/clouds.wgsl");
        embedded_asset!(app, "shaders/puddles.wgsl");
        app.add_plugins((MaterialPlugin::<WMat>::default(), MaterialPlugin::<CloudMaterial>::default(), MaterialPlugin::<PuddleMaterial>::default()))
            .insert_resource(Weather::new())
            .insert_resource(Clock::new())
            .insert_resource(SkyState::default())
            .insert_resource(NearLamps::default())
            .add_systems(Startup, setup_atmos)
            .add_systems(Update, (weather_input, weather_fetch, weather_step, sky_update, apply_materials, follow_camera, precip_update, lamp_lights).chain());
    }
}

pub fn camera_bundle(far: f32) -> impl Bundle {
    (
        Camera3d::default(),
        Camera { hdr: true, ..default() },
        Projection::Perspective(PerspectiveProjection { fov: 70f32.to_radians(), near: 0.12, far: 60000.0, ..default() }),
        Transform::from_xyz(0.0, 50.0, 0.0),
        Atmosphere::EARTH,
        AtmosphereSettings { aerial_view_lut_max_distance: 4.0e4, ..default() },
        Exposure { ev100: 13.4 },
        Tonemapping::AcesFitted,
        Bloom::NATURAL,
        Msaa::Off,
        Fxaa::default(),
        ScreenSpaceAmbientOcclusion::default(),
        DistanceFog { color: Color::srgb(0.7, 0.8, 0.9), falloff: FogFalloff::Linear { start: far * 0.5, end: far }, directional_light_color: Color::NONE, directional_light_exponent: 8.0 },
        PlayerCam,
    )
}

fn setup_atmos(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>, mut clouds: ResMut<Assets<CloudMaterial>>, mut puddles: ResMut<Assets<PuddleMaterial>>, mut mats: ResMut<Assets<StandardMaterial>>) {
    let ch = clouds.add(CloudMaterial { p: CloudParams { a: Vec4::new(0.3, 0.0, 0.0, 0.0), b: Vec4::ZERO, light: Vec4::new(0.9, 0.9, 0.9, 1.0) } });
    commands.insert_resource(CloudMat(ch.clone()));
    let plane = meshes.add(Mesh::from(Plane3d::default().mesh().size(90000.0, 90000.0)));
    for flip in [false, true] {
        commands.spawn((Mesh3d(plane.clone()), MeshMaterial3d(ch.clone()), Transform::from_xyz(0.0, 1900.0, 0.0).with_rotation(if flip { Quat::from_rotation_x(std::f32::consts::PI) } else { Quat::IDENTITY }), NotShadowCaster, NoFrustumCulling, CloudPlane));
    }
    // Ferner Boden: verhindert das dunkle "Meer" unterhalb des Horizonts hinter den geladenen Kacheln
    let far_m = mats.add(StandardMaterial { unlit: true, base_color: Color::srgb(0.42, 0.47, 0.38), cull_mode: None, ..default() });
    let ring = meshes.add(Mesh::from(Annulus::new(1.0, 200.0)));
    commands.spawn((Mesh3d(ring), MeshMaterial3d(far_m), Transform::from_xyz(0.0, -50.0, 0.0).with_rotation(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)), NotShadowCaster, NoFrustumCulling, FarGround));
    commands.insert_resource(PuddleMat(puddles.add(PuddleMaterial { p: PuddleParams { a: Vec4::ZERO, horizon: Vec4::ONE, zenith: Vec4::ONE } })));
    // Niederschlags-Meshes (werden jedes Frame neu gefüllt)
    for rain in [true, false] {
        let mesh = meshes.add(Mesh::new(PrimitiveTopology::TriangleList, bevy::asset::RenderAssetUsages::default())
            .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; 3])
            .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; 3])
            .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0f32; 4]; 3])
            .with_inserted_indices(Indices::U32(vec![0, 1, 2])));
        let m = mats.add(StandardMaterial { unlit: true, alpha_mode: AlphaMode::Blend, base_color: Color::WHITE, cull_mode: None, ..default() });
        commands.spawn((Mesh3d(mesh), MeshMaterial3d(m), Transform::default(), NoFrustumCulling, NotShadowCaster, PrecipMesh(rain), Aabb::from_min_max(Vec3::splat(-1.0e5), Vec3::splat(1.0e5))));
    }
    // Straßenlaternen-Licht (Pool)
    for i in 0..8 {
        commands.spawn((PointLight { intensity: 0.0, range: 28.0, color: Color::srgb(1.0, 0.82, 0.55), shadows_enabled: false, radius: 0.1, ..default() }, Transform::default(), StreetLight(i)));
    }
}

fn weather_input(keys: Res<ButtonInput<KeyCode>>, mut w: ResMut<Weather>, mut clock: ResMut<Clock>) {
    if keys.just_pressed(KeyCode::KeyV) { w.mode = (w.mode + 1) % (PRESETS.len() + 1); w.snap = false; }
    let shift = keys.pressed(KeyCode::ShiftLeft);
    if keys.just_pressed(KeyCode::KeyT) { clock.offset_hours += if shift { -2.0 } else { 2.0 }; if let Some(h) = clock.fixed_hour.as_mut() { *h = (*h + if shift { -2.0 } else { 2.0 }).rem_euclid(24.0); } }
    if keys.just_pressed(KeyCode::KeyY) { clock.offset_hours = 0.0; clock.fixed_hour = None; }
}

fn weather_fetch(time: Res<Time>, mut w: ResMut<Weather>, origin: Res<crate::geo::Origin>, player: Res<crate::Player>) {
    let now = time.elapsed_secs_f64();
    let (lat, lon) = origin.latlon(player.pos.x, player.pos.z);
    let moved = (lat - w.last_loc.0).abs() > 0.3 || (lon - w.last_loc.1).abs() > 0.4;
    if !player.frozen && (now - w.last_fetch > 600.0 || moved) && std::env::var("D3D_WEATHER").is_err() {
        w.last_fetch = now;
        w.last_loc = (lat, lon);
        fetch_weather(lat, lon, w.slot.clone());
    }
    let got = w.slot.lock().unwrap().take();
    if let Some((t, label)) = got { w.live = t; w.label = label; if w.mode == 0 { w.snap = true; } }
}

fn weather_step(time: Res<Time>, mut w: ResMut<Weather>) {
    let dt = time.delta_secs();
    let target = if w.mode == 0 { w.live } else { PRESETS[w.mode - 1].1 };
    let k = if w.snap { w.snap = false; 1.0 } else { (dt * 0.25).min(1.0) };
    let c = w.cur;
    w.cur = Target {
        cloud: c.cloud + (target.cloud - c.cloud) * k,
        rain: c.rain + (target.rain - c.rain) * k,
        snow: c.snow + (target.snow - c.snow) * k,
        fog: c.fog + (target.fog - c.fog) * k,
        wind: c.wind + (target.wind - c.wind) * k,
        thunder: c.thunder + (target.thunder - c.thunder) * k,
        temp: c.temp + (target.temp - c.temp) * k,
        snow_cover: c.snow_cover + (target.snow_cover.max(if target.snow > 0.0 { 0.6 } else { 0.0 }) - c.snow_cover) * (k * 0.3).min(1.0),
    };
    // Nässe: steigt bei Regen, trocknet langsam
    let wt = if w.cur.rain > 0.02 { 0.35 + 0.65 * w.cur.rain } else if w.cur.snow > 0.02 { 0.25 } else { 0.0 };
    let wet = w.wet;
    w.wet = if wt > wet { wet + (wt - wet) * (dt * 0.15).min(1.0) } else { (wet - dt / 600.0).max(wt) };
    // Blitze
    if w.cur.thunder > 0.3 {
        w.next_flash -= dt;
        if w.next_flash <= 0.0 { w.flash = 1.0; w.next_flash = 4.0 + (time.elapsed_secs() * 7.31).sin().abs() * 14.0; }
    }
    w.flash = (w.flash - dt * 3.5).max(0.0);
}

fn sky_update(
    clock: Res<Clock>,
    weather: Res<Weather>,
    origin: Res<crate::geo::Origin>,
    player: Res<crate::Player>,
    tiles: Res<crate::Tiles>,
    mut sky: ResMut<SkyState>,
    mut sun: Query<(&mut DirectionalLight, &mut Transform), With<crate::Sun>>,
    mut amb: ResMut<AmbientLight>,
    mut cam: Query<(&mut Exposure, &mut DistanceFog), With<PlayerCam>>,
    mut clouds: ResMut<Assets<CloudMaterial>>,
    cm: Res<CloudMat>,
    time: Res<Time>,
    mut puddles: ResMut<Assets<PuddleMaterial>>,
    pm: Res<PuddleMat>,
) {
    let (lat, lon) = origin.latlon(player.pos.x, player.pos.z);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let unix = match clock.fixed_hour {
        Some(h) => { let day0 = (now / 86400.0).floor() * 86400.0; day0 + ((h as f64) - lon / 15.0) * 3600.0 }
        None => now + clock.offset_hours as f64 * 3600.0,
    };
    let (el, az) = sun_position(lat, lon, unix);
    let (e, a) = (el.to_radians(), az.to_radians());
    let dir = Vec3::new(a.sin() * e.cos(), e.sin(), -a.cos() * e.cos());
    let w = &weather.cur;
    let cloud = w.cloud;
    let day = smooth(-7.0, 6.0, el);
    let sunlit = smooth(-1.5, 14.0, el);
    let overcast = (cloud * (0.55 + 0.45 * cloud)).clamp(0.0, 1.0);
    let flash = weather.flash;
    sky.day = day;
    sky.night = 1.0 - smooth(-9.0, 3.0, el);
    sky.elev = el;
    sky.sun_dir = dir;
    sky.overcast = overcast;
    // Himmel-/Nebelfarben (anzeige-referenziert)
    let warm = (1.0 - smooth(2.0, 22.0, el)) * day;
    let clear_h = lerp3(Vec3::new(0.62, 0.76, 0.93), Vec3::new(1.0, 0.58, 0.34), warm * 0.75);
    let clear_z = lerp3(Vec3::new(0.16, 0.34, 0.72), Vec3::new(0.28, 0.3, 0.52), warm * 0.6);
    let grey = Vec3::splat(0.62) * (0.35 + 0.65 * day);
    let night_h = Vec3::new(0.015, 0.02, 0.04);
    let horizon = lerp3(night_h, lerp3(clear_h * (0.5 + 0.5 * day), grey, overcast), day) + Vec3::splat(flash * 0.4);
    let zenith = lerp3(night_h * 0.5, lerp3(clear_z, grey * 0.9, overcast), day) + Vec3::splat(flash * 0.4);
    sky.horizon = horizon;
    sky.zenith = zenith;

    if let Ok((mut l, mut t)) = sun.single_mut() {
        let lux = 120000.0 * sunlit.powf(0.8) * (1.0 - 0.93 * overcast);
        l.illuminance = lux.max(0.0);
        l.shadows_enabled = overcast < 0.9 && el > 0.5;
        let c = lerp3(Vec3::new(1.0, 0.96, 0.9), Vec3::new(1.0, 0.55, 0.28), warm);
        l.color = Color::srgb(c.x, c.y, c.z);
        *t = Transform::from_translation(dir * 100.0).looking_at(Vec3::ZERO, Vec3::Y);
    }
    let amb_day = 16000.0 * (0.55 + 0.45 * overcast);
    amb.brightness = (30.0 + amb_day * day.powf(1.3)).max(30.0) + flash * 60000.0;
    amb.color = Color::srgb(0.75 + 0.1 * (1.0 - day), 0.82, 1.0);
    if let Ok((mut ex, mut fog)) = cam.single_mut() {
        let ev_day = 13.4 - 1.3 * overcast - 0.6 * w.rain;
        let target = 9.6 + (ev_day - 9.6) * smooth(-8.0, 8.0, el);
        ex.ev100 += (target - ex.ev100) * (time.delta_secs() * 1.5).min(1.0);
        let far = crate::tile_far(tiles.radius);
        let precip = w.rain.max(w.snow);
        let vis = 9000.0 * (1.0 - 0.9 * precip.powf(0.7)) * (1.0 - 0.96 * w.fog.powf(1.2));
        let end = far.min(vis.max(70.0));
        fog.falloff = FogFalloff::Linear { start: end * (0.22 - 0.12 * w.fog), end };
        let fc = horizon * if w.fog > 0.2 { 0.95 } else { 1.0 };
        fog.color = Color::srgb(fc.x, fc.y, fc.z);
    }
    if let Some(m) = clouds.get_mut(&cm.0) {
        let storm = (w.thunder * 0.8 + w.rain * 0.4).min(1.0);
        let lc = lerp3(Vec3::new(0.95, 0.96, 1.0), Vec3::new(1.0, 0.62, 0.4), warm * 0.85) * (0.04 + 0.96 * day) * (1.0 - 0.35 * storm);
        let wind = w.wind;
        m.p.a = Vec4::new((cloud * 1.0).clamp(0.0, 1.0), storm, time.elapsed_secs() * 1.0, flash);
        m.p.b = Vec4::new(wind.x * 3.0 + 4.0, wind.y * 3.0 + 1.5, 0.0, 0.0);
        m.p.light = Vec4::new(lc.x, lc.y, lc.z, 1.0);
    }
    if let Some(m) = puddles.get_mut(&pm.0) {
        m.p.a = Vec4::new(weather.wet, time.elapsed_secs(), w.rain, 0.0);
        m.p.horizon = Vec4::new(horizon.x, horizon.y, horizon.z, 1.0);
        m.p.zenith = Vec4::new(zenith.x, zenith.y, zenith.z, 1.0);
    }
}

fn apply_materials(weather: Res<Weather>, sky: Res<SkyState>, mut mats: ResMut<Assets<WMat>>, mut last: Local<Vec3>) {
    let cur = Vec3::new(weather.cur.snow_cover, weather.wet, sky.night);
    if (cur - *last).abs().max_element() < 0.004 { return; }
    *last = cur;
    for (_, m) in mats.iter_mut() {
        m.extension.v.x = cur.x;
        m.extension.v.y = cur.y;
        m.extension.v.z = cur.z;
        m.extension.t.x = 0.0;
    }
}

fn follow_camera(cam: Query<&Transform, With<PlayerCam>>, mut clouds: Query<&mut Transform, (With<CloudPlane>, Without<PlayerCam>)>, mut far: Query<&mut Transform, (With<FarGround>, Without<PlayerCam>, Without<CloudPlane>)>, tiles: Res<crate::Tiles>, origin: Res<crate::geo::Origin>) {
    let Ok(c) = cam.single() else { return };
    for mut t in &mut far { let m = origin.to_merc(c.translation.x, c.translation.z); let gy = crate::dem::height(m[0], m[1]) - 30.0; t.translation = Vec3::new(c.translation.x, gy.min(c.translation.y - 3.0), c.translation.z); let r = crate::tile_far(tiles.radius) * 0.9; t.scale = Vec3::new(r, r, 1.0); }
    for mut t in &mut clouds { t.translation.x = c.translation.x; t.translation.z = c.translation.z; }
}

fn precip_update(
    time: Res<Time>,
    weather: Res<Weather>,
    sky: Res<SkyState>,
    cam: Query<&Transform, With<PlayerCam>>,
    q: Query<(&Mesh3d, &PrecipMesh)>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    let Ok(ct) = cam.single() else { return };
    let w = &weather.cur;
    let (cp, right, up) = (ct.translation, ct.right().as_vec3(), ct.up().as_vec3());
    let t = time.elapsed_secs();
    let light = 0.25 + 0.75 * sky.day;
    for (mh, pm) in &q {
        let (inten, max_n) = if pm.0 { (w.rain, 5000usize) } else { (w.snow, 4000usize) };
        let n = (inten.min(1.0) * max_n as f32) as usize;
        let mut pos: Vec<[f32; 3]> = Vec::with_capacity(n * 4);
        let mut col: Vec<[f32; 4]> = Vec::with_capacity(n * 4);
        let mut idx: Vec<u32> = Vec::with_capacity(n * 6);
        let size = Vec3::new(44.0, 26.0, 44.0);
        let vel = if pm.0 { Vec3::new(w.wind.x * 0.5, -9.5, w.wind.y * 0.5) } else { Vec3::new(w.wind.x * 0.6, -1.4, w.wind.y * 0.6) };
        for i in 0..n {
            let s = |k: u32| { let mut x = (i as u32).wrapping_mul(2654435761).wrapping_add(k.wrapping_mul(97531)); x ^= x >> 15; x = x.wrapping_mul(2246822519); x ^= x >> 13; (x & 0xffff) as f32 / 65536.0 };
            let mut p = Vec3::new(s(1), s(2), s(3)) * size + vel * t;
            if !pm.0 { p += Vec3::new((t * 0.7 + s(4) * 6.0).sin() * 0.6, 0.0, (t * 0.5 + s(5) * 6.0).cos() * 0.6); }
            // um die Kamera wickeln
            let rel = p - (cp - size * 0.5);
            let wrapped = Vec3::new(rel.x.rem_euclid(size.x), rel.y.rem_euclid(size.y), rel.z.rem_euclid(size.z));
            let c = cp - size * 0.5 + wrapped;
            let to = (cp - c).normalize_or_zero();
            let (a, b, ca): (Vec3, Vec3, [f32; 4]) = if pm.0 {
                let d = vel.normalize();
                let r = d.cross(to).normalize_or_zero() * 0.011;
                (d * 0.55, r, [0.75 * light, 0.82 * light, 0.95 * light, 0.38])
            } else {
                (up * 0.022, right * 0.022, [0.97 * light, 0.98 * light, 1.0 * light, 0.92])
            };
            let base = pos.len() as u32;
            for (sa, sb) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let v = c + a * sa + b * sb;
                pos.push(v.to_array());
                col.push(ca);
            }
            idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        if let Some(m) = meshes.get_mut(&mh.0) {
            if n == 0 { pos = vec![[0.0; 3]; 3]; col = vec![[0.0; 4]; 3]; idx = vec![0, 1, 2]; }
            let nn = vec![[0.0f32, 1.0, 0.0]; pos.len()];
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, pos);
            m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, nn);
            m.insert_attribute(Mesh::ATTRIBUTE_COLOR, col);
            m.insert_indices(Indices::U32(idx));
        }
    }
}

/// Echte Punktlichter an den nächstgelegenen Straßenlaternen (nachts).
fn lamp_lights(sky: Res<SkyState>, near: Res<NearLamps>, player: Res<crate::Player>, mut q: Query<(&StreetLight, &mut PointLight, &mut Transform)>) {
    let mut lamps: Vec<Vec3> = near.0.clone();
    lamps.sort_by(|a, b| a.distance(player.pos).partial_cmp(&b.distance(player.pos)).unwrap());
    let on = smooth(0.0, 0.8, sky.night);
    for (i, mut l, mut t) in &mut q {
        if let Some(p) = lamps.get(i.0) { t.translation = *p; l.intensity = 900_000.0 * on; } else { l.intensity = 0.0; }
    }
}
