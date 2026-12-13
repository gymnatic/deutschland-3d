//! Deutschland 3D – begehbares 1:1-Modell Deutschlands auf Basis von OpenStreetMap + Höhendaten.
mod atmos;
mod build;
mod dem;
mod geo;
mod osm;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::{AccumulatedMouseMotion, MouseWheel};
use bevy::pbr::{CascadeShadowConfigBuilder, ExtendedMaterial, NotShadowCaster};
use bevy::prelude::*;
use bevy::render::mesh::{Indices, PrimitiveTopology};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::render::view::screenshot::{save_to_disk, Screenshot};
use bevy::tasks::{block_on, futures_lite::future::poll_once, AsyncComputeTaskPool, Task};
use bevy::window::{CursorGrabMode, PrimaryWindow};
use atmos::*;
use build::*;
use geo::*;
use osm::TileData;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

const PLACES: &[(&str, f64, f64)] = &[
    ("Berlin – Brandenburger Tor", 52.51628, 13.37771),
    ("Berlin – Alexanderplatz / Fernsehturm", 52.52084, 13.40940),
    ("Köln – Dom", 50.94133, 6.95813),
    ("München – Marienplatz", 48.13743, 11.57549),
    ("Hamburg – Rathausmarkt", 53.55046, 9.99276),
    ("Hamburg – Elbphilharmonie", 53.54130, 9.98400),
    ("Frankfurt – Römerberg", 50.11032, 8.68256),
    ("Dresden – Frauenkirche", 51.05160, 13.74160),
    ("Stuttgart – Schlossplatz", 48.77880, 9.18030),
    ("Schloss Neuschwanstein", 47.55760, 10.74980),
];

// ============================================================ Daten-Dienst (Worker-Threads)
struct SvcState {
    wanted: Vec<TileKey>,
    started: HashSet<TileKey>,
}
struct DataService {
    st: Mutex<SvcState>,
    cv: Condvar,
    rx: Mutex<Receiver<(TileKey, Result<TileData, String>)>>,
}
impl DataService {
    fn start(cache: PathBuf, workers: usize) -> Arc<Self> {
        let (tx, rx) = channel();
        let svc = Arc::new(DataService { st: Mutex::new(SvcState { wanted: vec![], started: HashSet::new() }), cv: Condvar::new(), rx: Mutex::new(rx) });
        for _ in 0..workers {
            let (svc, tx, cache): (Arc<DataService>, Sender<_>, PathBuf) = (svc.clone(), tx.clone(), cache.clone());
            std::thread::spawn(move || loop {
                let key = {
                    let mut s = svc.st.lock().unwrap();
                    loop {
                        let pos = s.wanted.iter().position(|k| !s.started.contains(k));
                        if let Some(p) = pos {
                            let k = s.wanted.remove(p);
                            s.started.insert(k);
                            break k;
                        }
                        s = svc.cv.wait(s).unwrap();
                    }
                };
                dem::ensure(&cache, key);
                let r = osm::load_tile(&cache, key);
                let _ = tx.send((key, r));
            });
        }
        svc
    }
    fn set_wanted(&self, w: Vec<TileKey>) {
        self.st.lock().unwrap().wanted = w;
        self.cv.notify_all();
    }
    fn release(&self, k: TileKey) { self.st.lock().unwrap().started.remove(&k); }
    fn is_started(&self, k: TileKey) -> bool { self.st.lock().unwrap().started.contains(&k) }
}

// ============================================================ Ressourcen
struct TileMeta {
    lamps: Vec<[f32; 3]>,
    colliders: Vec<Collider>,
    roads: Vec<RoadLocal>,
    water: Vec<Vec<[f32; 2]>>,
    labels: Vec<LabelB>,
}
enum Slot {
    Requested,
    Building,
    Ready(Entity, Arc<TileMeta>),
    Failed(f64),
}
#[derive(Resource)]
struct Tiles {
    map: HashMap<TileKey, Slot>,
    data: HashMap<TileKey, Arc<TileData>>,
    jobs: Vec<(TileKey, Task<BuiltTile>)>,
    svc: Arc<DataService>,
    radius: i32,
    last_center: Option<TileKey>,
    last_radius: i32,
    last_refresh: f64,
    errors: usize,
}
#[derive(Resource)]
struct Mats {
    facade: Handle<WMat>,
    plain: Handle<WMat>,
    paving: Handle<WMat>,
}
#[derive(Clone, Copy, PartialEq)]
enum Mode { Walk, Fly, Car }
#[derive(Resource)]
struct Player {
    pos: Vec3,
    yaw: f32,
    pitch: f32,
    vy: f32,
    mode: Mode,
    fly_mult: f32,
    car_speed: f32,
    frozen: bool,
    speed: f32,
}
#[derive(Resource, Default)]
struct Menu {
    open: bool,
    sel: usize,
    search: String,
    status: String,
    result: Arc<Mutex<Option<Result<(f64, f64, String), String>>>>,
}
#[derive(Resource, Default)]
struct Pending(Option<(f64, f64)>);
#[derive(Resource, Default)]
struct Street(String);
#[derive(Resource)]
struct Test {
    shot: Option<String>,
    started: f64,
    taken: bool,
    wait_tiles: usize,
    exit_at: Option<f64>,
}
#[derive(Component)] struct TileGroup(TileKey);
#[derive(Component)] struct PlayerCam;
#[derive(Component)] struct Sun;
#[derive(Component)] struct CarModel;
#[derive(Component)] struct HudText;
#[derive(Component)] struct StreetText;
#[derive(Component)] struct MenuRoot;
#[derive(Component)] struct MenuText;
#[derive(Component)] struct LabelUi(usize);
#[derive(Component)] struct MiniMap;
#[derive(Resource)] struct MiniImg(Handle<Image>);

fn cache_dir() -> PathBuf {
    std::env::var("D3D_CACHE").map(PathBuf::from).unwrap_or_else(|_| dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("Deutschland3D"))
}

fn main() {
    let (lat, lon) = std::env::var("D3D_START")
        .ok()
        .and_then(|s| { let mut it = s.split(','); Some((it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?)) })
        .unwrap_or((PLACES[0].1, PLACES[0].2));
    let test = std::env::var("D3D_SCREENSHOT").ok();
    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window { title: "Deutschland 3D".into(), resolution: (1280., 720.).into(), ..default() }),
        ..default()
    }))
    .add_plugins(AtmosPlugin)
    .insert_resource(Origin::from_latlon(lat, lon))
    .insert_resource(Tiles {
        map: HashMap::new(),
        data: HashMap::new(),
        jobs: vec![],
        svc: DataService::start(cache_dir(), 3),
        radius: std::env::var("D3D_RADIUS").ok().and_then(|s| s.parse().ok()).unwrap_or(4),
        last_center: None,
        last_radius: 0,
        last_refresh: 0.0,
        errors: 0,
    })
    .insert_resource(Player { pos: Vec3::ZERO, yaw: std::env::var("D3D_YAW").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0), pitch: std::env::var("D3D_PITCH").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0), vy: 0.0, mode: if std::env::var("D3D_FLY").is_ok() { Mode::Fly } else { Mode::Walk }, fly_mult: 1.0, car_speed: 0.0, frozen: true, speed: 0.0 })
    .insert_resource(Menu { open: test.is_none(), ..default() })
    .insert_resource(Pending(Some((lat, lon))))
    .insert_resource(Street::default())
    .insert_resource(Test { shot: test, started: 0.0, taken: false, wait_tiles: std::env::var("D3D_WAIT_TILES").ok().and_then(|s| s.parse().ok()).unwrap_or(9), exit_at: None })
    .insert_resource(AmbientLight { color: Color::WHITE, brightness: 450.0, ..default() })
    .add_systems(Startup, setup)
    .add_systems(Update, (menu_input, world_maintenance, player_move, camera_follow, stream_tiles, poll_builds, radius_keys, near_lamps, cursor_state).chain())
    .add_systems(Update, (update_street, update_hud, update_labels, update_minimap, test_driver));
    app.run();
}

// ============================================================ Setup
fn make_image(data: Vec<u8>, size: u32, mips: u32, repeat: bool) -> Image {
    let n0 = (size * size * 4) as usize;
    let mut img = Image::new(Extent3d { width: size, height: size, depth_or_array_layers: 1 }, TextureDimension::D2, data[..n0].to_vec(), TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::RENDER_WORLD);
    img.data = Some(data);
    img.texture_descriptor.mip_level_count = mips;
    let m = if repeat { ImageAddressMode::Repeat } else { ImageAddressMode::ClampToEdge };
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: m, address_mode_v: m,
        mag_filter: ImageFilterMode::Linear, min_filter: ImageFilterMode::Linear, mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    });
    img
}
fn to_mesh(b: MeshBuf) -> Mesh {
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, b.pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, b.nor)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, b.uv)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, b.col)
        .with_inserted_indices(Indices::U32(b.idx))
}

fn setup(mut commands: Commands, mut fonts: ResMut<Assets<Font>>, mut images: ResMut<Assets<Image>>, mut mats: ResMut<Assets<StandardMaterial>>, mut wmats: ResMut<Assets<WMat>>, mut meshes: ResMut<Assets<Mesh>>, tiles: Res<Tiles>) {
    let font = fonts.add(Font::try_from_bytes(include_bytes!("../assets/DejaVuSans.ttf").to_vec()).expect("Schrift"));
    let (fd, fs, fl) = facade_texture();
    let mk = |base: StandardMaterial, kind: f32, tex: Option<Handle<Image>>| ExtendedMaterial { base, extension: WeatherExt { v: Vec4::new(0.0, 0.0, 0.0, kind), t: Vec4::ZERO, class_map: None } }.with_tex(tex);
    let facade = wmats.add(mk(StandardMaterial { base_color_texture: Some(images.add(make_image(fd, fs as u32, fl, true))), perceptual_roughness: 0.95, reflectance: 0.04, ..default() }, 1.0, None));
    let plain = wmats.add(mk(StandardMaterial { perceptual_roughness: 0.95, reflectance: 0.04, ..default() }, 2.0, None));
    let paving = wmats.add(mk(StandardMaterial { perceptual_roughness: 0.9, reflectance: 0.04, ..default() }, 3.0, None));
    commands.insert_resource(Mats { facade, plain, paving });

    let far = tile_far(tiles.radius);
    commands.spawn(camera_bundle(far));
    commands.spawn((
        DirectionalLight { illuminance: 12000.0, shadows_enabled: true, color: Color::WHITE, ..default() },
        CascadeShadowConfigBuilder { num_cascades: 3, minimum_distance: 0.2, maximum_distance: 420.0, first_cascade_far_bound: 30.0, overlap_proportion: 0.2 }.build(),
        Transform::from_xyz(50.0, 80.0, 30.0).looking_at(Vec3::ZERO, Vec3::Y),
        Sun,
    ));
    // Auto
    let body = meshes.add(Cuboid::new(1.9, 0.7, 4.3));
    let cab = meshes.add(Cuboid::new(1.7, 0.6, 2.0));
    let wheel = meshes.add(Cylinder::new(0.35, 0.25));
    let red = mats.add(StandardMaterial { base_color: Color::srgb(0.75, 0.1, 0.1), perceptual_roughness: 0.4, ..default() });
    let dark = mats.add(StandardMaterial { base_color: Color::srgb(0.08, 0.1, 0.14), perceptual_roughness: 0.2, ..default() });
    commands.spawn((Transform::default(), Visibility::Hidden, CarModel)).with_children(|c| {
        c.spawn((Mesh3d(body), MeshMaterial3d(red.clone()), Transform::from_xyz(0.0, 0.65, 0.0)));
        c.spawn((Mesh3d(cab), MeshMaterial3d(dark.clone()), Transform::from_xyz(0.0, 1.25, 0.2)));
        for (x, z) in [(-0.95, -1.4), (0.95, -1.4), (-0.95, 1.4), (0.95, 1.4)] {
            c.spawn((Mesh3d(wheel.clone()), MeshMaterial3d(dark.clone()), Transform::from_xyz(x, 0.35, z).with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2))));
        }
    });

    // --- UI
    let bg = BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.5));
    commands.spawn((Text::new(""), TextFont { font: font.clone(), font_size: 16.0, ..default() }, TextColor(Color::WHITE), bg, Node { position_type: PositionType::Absolute, left: Val::Px(8.0), top: Val::Px(8.0), padding: UiRect::all(Val::Px(6.0)), ..default() }, HudText));
    commands.spawn((Text::new(""), TextFont { font: font.clone(), font_size: 26.0, ..default() }, TextColor(Color::WHITE), BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)), Node { position_type: PositionType::Absolute, bottom: Val::Px(26.0), left: Val::Percent(35.0), ..default() }, StreetText));
    commands.spawn((Node { position_type: PositionType::Absolute, left: Val::Percent(50.0), top: Val::Percent(50.0), width: Val::Px(4.0), height: Val::Px(4.0), margin: UiRect { left: Val::Px(-2.0), top: Val::Px(-2.0), ..default() }, ..default() }, BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.7))));
    for i in 0..48 {
        commands.spawn((Text::new(""), TextFont { font: font.clone(), font_size: 14.0, ..default() }, TextColor(Color::WHITE), BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.45)), Node { position_type: PositionType::Absolute, display: Display::None, padding: UiRect::all(Val::Px(2.0)), ..default() }, LabelUi(i)));
    }
    let mut mm = Image::new_fill(Extent3d { width: 220, height: 220, depth_or_array_layers: 1 }, TextureDimension::D2, &[30, 34, 40, 255], TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::default());
    mm.sampler = ImageSampler::linear();
    let mmh = images.add(mm);
    commands.insert_resource(MiniImg(mmh.clone()));
    commands.spawn((Node { position_type: PositionType::Absolute, right: Val::Px(10.0), bottom: Val::Px(10.0), width: Val::Px(220.0), height: Val::Px(220.0), border: UiRect::all(Val::Px(2.0)), ..default() }, ImageNode::new(mmh), BorderColor(Color::srgb(0.9, 0.9, 0.9)), MiniMap));
    commands.spawn((
        Node { position_type: PositionType::Absolute, left: Val::Px(0.0), top: Val::Px(0.0), width: Val::Percent(100.0), height: Val::Percent(100.0), justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
        BackgroundColor(Color::srgba(0.03, 0.05, 0.09, 0.82)),
        MenuRoot,
    )).with_children(|p| {
        p.spawn((Text::new(""), TextFont { font: font.clone(), font_size: 20.0, ..default() }, TextColor(Color::WHITE), MenuText));
    });
}

trait WithTex { fn with_tex(self, t: Option<Handle<Image>>) -> Self; }
impl WithTex for WMat { fn with_tex(mut self, t: Option<Handle<Image>>) -> Self { self.extension.class_map = t; self } }

fn tile_far(radius: i32) -> f32 { (radius as f32 + 0.4) * (TS as f32 * 0.62) }

// ============================================================ Menü
fn menu_input(
    mut menu: ResMut<Menu>,
    keys: Res<ButtonInput<KeyCode>>,
    mut evs: EventReader<KeyboardInput>,
    mut pending: ResMut<Pending>,
    mut root: Query<&mut Node, With<MenuRoot>>,
    mut text: Query<&mut Text, With<MenuText>>,
    player: Res<Player>,
) {
    for ev in evs.read() {
        if !ev.state.is_pressed() || !menu.open { continue; }
        match &ev.logical_key {
            Key::Character(s) if s.chars().all(|c| !c.is_control()) && menu.search.len() < 60 => menu.search.push_str(s),
            Key::Space if !menu.search.is_empty() => menu.search.push(' '),
            _ => {}
        }
    }
    if keys.just_pressed(KeyCode::Escape) || keys.just_pressed(KeyCode::F1) { menu.open = !menu.open; }
    if menu.open {
        if keys.just_pressed(KeyCode::ArrowDown) { menu.sel = (menu.sel + 1) % PLACES.len(); menu.search.clear(); }
        if keys.just_pressed(KeyCode::ArrowUp) { menu.sel = (menu.sel + PLACES.len() - 1) % PLACES.len(); menu.search.clear(); }
        if keys.just_pressed(KeyCode::Backspace) { menu.search.pop(); }
        if keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::NumpadEnter) {
            if menu.search.trim().is_empty() {
                pending.0 = Some((PLACES[menu.sel].1, PLACES[menu.sel].2));
                menu.open = false;
            } else {
                let q = menu.search.trim().to_string();
                menu.status = format!("Suche „{q}“ …");
                let slot = menu.result.clone();
                std::thread::spawn(move || *slot.lock().unwrap() = Some(osm::search(&q)));
            }
        }
        let res = menu.result.lock().unwrap().take();
        if let Some(r) = res {
            match r {
                Ok((lat, lon, name)) => { pending.0 = Some((lat, lon)); menu.open = false; menu.status = name; menu.search.clear(); }
                Err(e) => menu.status = format!("Fehler: {e}"),
            }
        }
    }
    if let Ok(mut n) = root.single_mut() { n.display = if menu.open { Display::Flex } else { Display::None }; }
    if let Ok(mut t) = text.single_mut() {
        let mut s = String::from("DEUTSCHLAND 3D  –  Deutschland im Maßstab 1:1\n\n");
        for (i, p) in PLACES.iter().enumerate() { s += &format!("{} {}\n", if i == menu.sel && menu.search.is_empty() { "▶" } else { "  " }, p.0); }
        s += &format!("\nOrtssuche (einfach lostippen, Enter):  {}_\n{}\n", menu.search, menu.status);
        s += "\n↑/↓ Ort wählen · Enter starten · Esc Menü an/aus\n\nW A S D laufen · Shift rennen · Leertaste springen · Maus umsehen\nF fliegen (Mausrad = Tempo) · E Auto · [ ] Sichtweite\nT Uhrzeit +2 h (Shift: −2 h) · Y Echtzeit · V Wetter (Live/Klar/…/Schnee/Nebel)";
        if player.frozen { s += "\n\nKartendaten werden geladen …"; }
        t.0 = s;
    }
}

fn cursor_state(menu: Res<Menu>, mut win: Query<&mut Window, With<PrimaryWindow>>, test: Res<Test>) {
    if let Ok(mut w) = win.single_mut() {
        let lock = !menu.open && test.shot.is_none();
        w.cursor_options.grab_mode = if lock { CursorGrabMode::Locked } else { CursorGrabMode::None };
        w.cursor_options.visible = !lock;
    }
}

// ============================================================ Weltverwaltung
fn despawn_all(commands: &mut Commands, tiles: &mut Tiles, q: &Query<Entity, With<TileGroup>>) {
    for e in q.iter() { commands.entity(e).despawn(); }
    for k in tiles.map.keys().cloned().collect::<Vec<_>>() { if !matches!(tiles.map[&k], Slot::Requested) { tiles.svc.release(k); tiles.data.remove(&k); } }
    tiles.map.clear();
    tiles.jobs.clear();
    tiles.last_center = None;
}

fn world_maintenance(
    mut commands: Commands,
    mut origin: ResMut<Origin>,
    mut player: ResMut<Player>,
    mut tiles: ResMut<Tiles>,
    mut pending: ResMut<Pending>,
    groups: Query<Entity, With<TileGroup>>,
    mut tfs: Query<(&TileGroup, &mut Transform)>,
) {
    if let Some((lat, lon)) = pending.0.take() {
        despawn_all(&mut commands, &mut tiles, &groups);
        *origin = Origin::from_latlon(lat, lon);
        player.pos = Vec3::ZERO;
        player.frozen = true;
        player.car_speed = 0.0;
        return;
    }
    if player.frozen { return; }
    let (x, z) = (player.pos.x, player.pos.z);
    let (lat, lon) = origin.latlon(x, z);
    if (lat.to_radians().cos() / origin.k - 1.0).abs() > 0.004 {
        // Breitengrad hat sich so verändert, dass der Maßstab neu justiert werden muss.
        let y = player.pos.y;
        despawn_all(&mut commands, &mut tiles, &groups);
        *origin = Origin::from_latlon(lat, lon);
        player.pos = Vec3::new(0.0, y, 0.0);
        player.frozen = true;
        return;
    }
    if x.abs() > 4000.0 || z.abs() > 4000.0 {
        origin.shift(x, z);
        player.pos.x = 0.0;
        player.pos.z = 0.0;
        for (g, mut t) in &mut tfs {
            let (tx, tz) = origin.tile_translation(g.0);
            t.translation.x = tx;
            t.translation.z = tz;
        }
    }
}

fn desired_tiles(origin: &Origin, pos: Vec3, radius: i32) -> Vec<TileKey> {
    let c = TileKey::from_merc(origin.to_merc(pos.x, pos.z));
    let mut v = vec![];
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if ((dx * dx + dy * dy) as f32).sqrt() <= radius as f32 + 0.5 { v.push(TileKey { x: c.x + dx, y: c.y + dy }); }
        }
    }
    v.sort_by_key(|k| (k.x - c.x).pow(2) + (k.y - c.y).pow(2));
    v
}

fn stream_tiles(mut commands: Commands, origin: Res<Origin>, player: Res<Player>, mut tiles: ResMut<Tiles>, time: Res<Time>, groups: Query<(Entity, &TileGroup)>) {
    let now = time.elapsed_secs_f64();
    // Fortschritt der Datenladung einsammeln
    let results: Vec<_> = { let rx = tiles.svc.rx.lock().unwrap(); std::iter::from_fn(|| rx.try_recv().ok()).collect() };
    for (k, r) in results {
        match r {
            Ok(d) => { tiles.data.insert(k, Arc::new(d)); }
            Err(_) => {
                tiles.errors += 1;
                tiles.svc.release(k);
                if tiles.map.contains_key(&k) { tiles.map.insert(k, Slot::Failed(now)); }
            }
        }
    }
    let center = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
    if tiles.last_center == Some(center) && tiles.last_radius == tiles.radius && now - tiles.last_refresh < 1.0 && !tiles.map.values().any(|s| matches!(s, Slot::Requested)) { return; }
    tiles.last_center = Some(center);
    tiles.last_radius = tiles.radius;
    tiles.last_refresh = now;

    let want = desired_tiles(&origin, player.pos, tiles.radius);
    let set: HashSet<TileKey> = want.iter().cloned().collect();
    // Entladen
    let far: Vec<TileKey> = tiles.map.keys().filter(|k| !set.contains(k) && ((k.x - center.x).abs().max((k.y - center.y).abs()) > tiles.radius + 1)).cloned().collect();
    for k in far {
        if let Some(Slot::Ready(e, _)) = tiles.map.remove(&k) { commands.entity(e).despawn(); } else { tiles.map.remove(&k); }
        tiles.jobs.retain(|(jk, _)| *jk != k);
        tiles.svc.release(k);
    }
    if tiles.data.len() > 400 {
        let keep: HashSet<TileKey> = want.iter().cloned().collect();
        let tl = &mut *tiles;
        tl.data.retain(|k, _| keep.contains(k) || tl.map.contains_key(k));
    }
    let _ = groups;
    // Anfordern / Bauen starten
    let mut wanted = vec![];
    for k in want {
        let retry = matches!(tiles.map.get(&k), Some(Slot::Failed(t)) if now - t > 12.0);
        if tiles.map.contains_key(&k) && !retry && !matches!(tiles.map.get(&k), Some(Slot::Requested)) { continue; }
        if let Some(d) = tiles.data.get(&k).cloned() {
            if tiles.jobs.len() < 4 {
                let o = *origin;
                let task = AsyncComputeTaskPool::get().spawn(async move { build_tile(&d, k, o) });
                tiles.jobs.push((k, task));
                tiles.map.insert(k, Slot::Building);
            }
        } else {
            tiles.map.insert(k, Slot::Requested);
            if retry { tiles.svc.release(k); }
            if !tiles.svc.is_started(k) || retry { wanted.push(k); }
        }
    }
    tiles.svc.set_wanted(wanted);
}

fn poll_builds(
    mut commands: Commands,
    mut tiles: ResMut<Tiles>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut wmats: ResMut<Assets<WMat>>,
    shared: Res<Mats>,
    puddle_mat: Res<PuddleMat>,
    weather: Res<Weather>,
    sky: Res<SkyState>,
    origin: Res<Origin>,
    mut player: ResMut<Player>,
) {
    let mut done = vec![];
    let mut spawned = 0;
    for (i, (_, task)) in tiles.jobs.iter_mut().enumerate() {
        if spawned >= 2 { break; }
        if let Some(b) = block_on(poll_once(task)) { done.push((i, b)); spawned += 1; }
    }
    for (i, b) in done.into_iter().rev() {
        let (k, _) = tiles.jobs.remove(i);
        let (tx, tz) = origin.tile_translation(k);
        let mut cimg = Image::new(Extent3d { width: TEX, height: TEX, depth_or_array_layers: 1 }, TextureDimension::D2, b.class_map, TextureFormat::R8Unorm, RenderAssetUsages::RENDER_WORLD);
        cimg.sampler = ImageSampler::nearest();
        let gmat = wmats.add(ExtendedMaterial {
            base: StandardMaterial { base_color_texture: Some(images.add(make_image(b.ground_rgba, TEX, 11, false))), perceptual_roughness: 1.0, reflectance: 0.03, ..default() },
            extension: WeatherExt { v: Vec4::new(weather.cur.snow_cover, weather.wet, sky.night, 0.0), t: Vec4::ZERO, class_map: Some(images.add(cimg)) },
        });
        let (g, w, p, pv) = (meshes.add(to_mesh(b.ground)), meshes.add(to_mesh(b.walls)), meshes.add(to_mesh(b.plain)), meshes.add(to_mesh(b.paving)));
        let pud = if b.puddles.pos.is_empty() { None } else { Some(meshes.add(to_mesh(b.puddles))) };
        let e = commands.spawn((Transform::from_xyz(tx, 0.0, tz), Visibility::default(), TileGroup(k))).with_children(|c| {
            c.spawn((Mesh3d(g), MeshMaterial3d(gmat), NotShadowCaster));
            c.spawn((Mesh3d(w), MeshMaterial3d(shared.facade.clone())));
            c.spawn((Mesh3d(p), MeshMaterial3d(shared.plain.clone())));
            c.spawn((Mesh3d(pv), MeshMaterial3d(shared.paving.clone())));
            if let Some(pd) = pud { c.spawn((Mesh3d(pd), MeshMaterial3d(puddle_mat.0.clone()), NotShadowCaster)); }
        }).id();
        let meta = Arc::new(TileMeta { lamps: b.lamps, colliders: b.colliders, roads: b.roads, water: b.water, labels: b.labels });
        tiles.map.insert(k, Slot::Ready(e, meta));
    }
    if player.frozen {
        let c = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
        if matches!(tiles.map.get(&c), Some(Slot::Ready(..))) {
            let m = origin.to_merc(player.pos.x, player.pos.z);
            player.pos.y = dem::height(m[0], m[1]) + if player.mode == Mode::Fly { 60.0 } else { 0.0 };
            player.frozen = false;
        }
    }
}

fn radius_keys(keys: Res<ButtonInput<KeyCode>>, mut tiles: ResMut<Tiles>) {
    if keys.just_pressed(KeyCode::BracketRight) { tiles.radius = (tiles.radius + 1).min(7); }
    if keys.just_pressed(KeyCode::BracketLeft) { tiles.radius = (tiles.radius - 1).max(1); }
}

fn near_lamps(time: Res<Time>, player: Res<Player>, tiles: Res<Tiles>, origin: Res<Origin>, mut near: ResMut<NearLamps>, mut last: Local<f64>) {
    if time.elapsed_secs_f64() - *last < 0.4 { return; }
    *last = time.elapsed_secs_f64();
    near.0.clear();
    let c = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
    for dy in -1..=1 {
        for dx in -1..=1 {
            let k = TileKey { x: c.x + dx, y: c.y + dy };
            let Some(Slot::Ready(_, m)) = tiles.map.get(&k) else { continue };
            let (tx, tz) = origin.tile_translation(k);
            for l in &m.lamps { near.0.push(Vec3::new(tx + l[0], l[1], tz + l[2])); }
        }
    }
}

// ============================================================ Spieler
fn ground_y(o: &Origin, x: f32, z: f32) -> f32 {
    let m = o.to_merc(x, z);
    dem::height(m[0], m[1])
}
fn collide(pos: &mut Vec3, r: f32, tiles: &Tiles, o: &Origin) {
    let c = TileKey::from_merc(o.to_merc(pos.x, pos.z));
    for dy in -1..=1 {
        for dx in -1..=1 {
            let k = TileKey { x: c.x + dx, y: c.y + dy };
            let Some(Slot::Ready(_, meta)) = tiles.map.get(&k) else { continue };
            let (tx, tz) = o.tile_translation(k);
            for _ in 0..2 {
                let (px, pz) = (pos.x - tx, pos.z - tz);
                for col in &meta.colliders {
                    if px < col.min[0] - r || px > col.max[0] + r || pz < col.min[1] - r || pz > col.max[1] + r { continue; }
                    let n = col.ring.len();
                    for i in 0..n {
                        let (a, b) = (col.ring[i], col.ring[(i + 1) % n]);
                        let (ex, ez) = (b[0] - a[0], b[1] - a[1]);
                        let l2 = ex * ex + ez * ez;
                        if l2 < 1e-6 { continue; }
                        let t = (((pos.x - tx - a[0]) * ex + (pos.z - tz - a[1]) * ez) / l2).clamp(0.0, 1.0);
                        let (qx, qz) = (a[0] + ex * t, a[1] + ez * t);
                        let (dx2, dz2) = (pos.x - tx - qx, pos.z - tz - qz);
                        let d = (dx2 * dx2 + dz2 * dz2).sqrt();
                        if d < r && d > 1e-4 {
                            pos.x += dx2 / d * (r - d);
                            pos.z += dz2 / d * (r - d);
                        }
                    }
                }
            }
        }
    }
}

fn player_move(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<AccumulatedMouseMotion>,
    mut wheel: EventReader<MouseWheel>,
    menu: Res<Menu>,
    mut player: ResMut<Player>,
    tiles: Res<Tiles>,
    origin: Res<Origin>,
) {
    let dt = time.delta_secs().min(0.1);
    for w in wheel.read() { if player.mode == Mode::Fly { player.fly_mult = (player.fly_mult * 1.25f32.powf(w.y)).clamp(0.05, 400.0); } }
    if menu.open || player.frozen { player.speed = 0.0; return; }
    if keys.just_pressed(KeyCode::KeyF) { player.mode = if player.mode == Mode::Fly { Mode::Walk } else { Mode::Fly }; player.vy = 0.0; }
    if keys.just_pressed(KeyCode::KeyE) {
        if player.mode == Mode::Car { player.mode = Mode::Walk; } else { player.mode = Mode::Car; player.car_speed = 0.0; }
    }
    player.yaw -= mouse.delta.x * 0.0022;
    player.pitch = (player.pitch - mouse.delta.y * 0.0022).clamp(-1.5, 1.5);
    let fwd = Vec3::new(-player.yaw.sin(), 0.0, -player.yaw.cos());
    let right = Vec3::new(player.yaw.cos(), 0.0, -player.yaw.sin());
    let axis = |p: KeyCode, n: KeyCode| (keys.pressed(p) as i32 - keys.pressed(n) as i32) as f32;
    let (mf, mr) = (axis(KeyCode::KeyW, KeyCode::KeyS), axis(KeyCode::KeyD, KeyCode::KeyA));
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let before = player.pos;
    match player.mode {
        Mode::Walk => {
            let v = if shift { 7.5 } else { 3.2 };
            let mut d = fwd * mf + right * mr;
            if d.length() > 1.0 { d = d.normalize(); }
            let mut np = player.pos + d * v * dt;
            collide(&mut np, 0.4, &tiles, &origin);
            let g = ground_y(&origin, np.x, np.z);
            player.vy -= 14.0 * dt;
            if keys.just_pressed(KeyCode::Space) && player.pos.y <= g + 0.05 { player.vy = 4.6; }
            np.y = player.pos.y + player.vy * dt;
            if np.y <= g { np.y = g; player.vy = 0.0; }
            player.pos = np;
        }
        Mode::Fly => {
            let look = Quat::from_euler(EulerRot::YXZ, player.yaw, player.pitch, 0.0);
            let v = 25.0 * player.fly_mult * if shift { 5.0 } else { 1.0 };
            let mut d = look * Vec3::NEG_Z * mf + right * mr + Vec3::Y * axis(KeyCode::Space, KeyCode::KeyC);
            if d.length() > 1.0 { d = d.normalize(); }
            player.pos += d * v * dt;
            let g = ground_y(&origin, player.pos.x, player.pos.z);
            player.pos.y = player.pos.y.max(g + 2.0);
        }
        Mode::Car => {
            let maxv = if shift { 70.0 } else { 36.0 };
            let throttle = mf;
            let mut s = player.car_speed;
            if throttle != 0.0 { s += throttle * if throttle * s < 0.0 { 30.0 } else { 11.0 } * dt; } else { s -= s.signum() * (4.0 * dt).min(s.abs()); }
            s = s.clamp(-10.0, maxv);
            let steer = -mr * 0.9 * (s / 6.0).clamp(-1.0, 1.0) / (1.0 + s.abs() / 25.0);
            player.yaw += steer * dt * 1.6;
            let dir = Vec3::new(-player.yaw.sin(), 0.0, -player.yaw.cos());
            let mut np = player.pos + dir * s * dt;
            let pre = np;
            collide(&mut np, 1.6, &tiles, &origin);
            if (np - pre).length() > 0.02 { s *= 0.3; }
            np.y = ground_y(&origin, np.x, np.z);
            player.car_speed = s;
            player.pos = np;
        }
    }
    let moved = player.pos - before;
    player.speed = Vec2::new(moved.x, moved.z).length() / dt.max(1e-4);
}

fn camera_follow(
    player: Res<Player>,
    origin: Res<Origin>,
    mut cam: Query<(&mut Transform, &mut DistanceFog), (With<PlayerCam>, Without<CarModel>)>,
    mut car: Query<(&mut Transform, &mut Visibility), (With<CarModel>, Without<PlayerCam>)>,
    tiles: Res<Tiles>,
) {
    let Ok((mut ct, mut fog)) = cam.single_mut() else { return };
    let far = tile_far(tiles.radius);
    fog.falloff = FogFalloff::Linear { start: far * 0.35, end: far };
    if let Ok((mut t, mut vis)) = car.single_mut() {
        if player.mode == Mode::Car {
            *vis = Visibility::Inherited;
            let f = |dx: f32, dz: f32| { let (s, c) = player.yaw.sin_cos(); let (x, z) = (player.pos.x + dx * c + dz * s, player.pos.z - dx * s + dz * c); ground_y(&origin, x, z) };
            let (hf, hb, hl, hr) = (f(0.0, -2.0), f(0.0, 2.0), f(-1.0, 0.0), f(1.0, 0.0));
            let pitch = ((hf - hb) / 4.0).atan();
            let roll = ((hr - hl) / 2.0).atan();
            t.translation = player.pos + Vec3::Y * 0.05;
            t.rotation = Quat::from_euler(EulerRot::YXZ, player.yaw, pitch, -roll);
        } else { *vis = Visibility::Hidden; }
    }
    match player.mode {
        Mode::Car => {
            let back = Vec3::new(player.yaw.sin(), 0.0, player.yaw.cos());
            let target = player.pos + back * 8.5 + Vec3::Y * 3.2;
            ct.translation = target;
            ct.look_at(player.pos + Vec3::Y * 1.2, Vec3::Y);
        }
        _ => {
            ct.translation = player.pos + Vec3::Y * if player.mode == Mode::Walk { 1.7 } else { 0.0 };
            ct.rotation = Quat::from_euler(EulerRot::YXZ, player.yaw, player.pitch, 0.0);
        }
    }
}

// ============================================================ HUD
fn update_street(time: Res<Time>, player: Res<Player>, tiles: Res<Tiles>, origin: Res<Origin>, mut street: ResMut<Street>, mut t: Local<f64>, mut q: Query<&mut Text, With<StreetText>>) {
    if time.elapsed_secs_f64() - *t > 0.3 {
        *t = time.elapsed_secs_f64();
        let c = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
        let (mut best, mut name) = (30.0f32, String::new());
        for dy in -1..=1 {
            for dx in -1..=1 {
                let k = TileKey { x: c.x + dx, y: c.y + dy };
                let Some(Slot::Ready(_, m)) = tiles.map.get(&k) else { continue };
                let (tx, tz) = origin.tile_translation(k);
                let p = Vec2::new(player.pos.x - tx, player.pos.z - tz);
                for r in &m.roads {
                    let Some(n) = &r.name else { continue };
                    for w in r.pts.windows(2) {
                        let (a, b) = (Vec2::from(w[0]), Vec2::from(w[1]));
                        let e = b - a;
                        let l2 = e.length_squared();
                        let u = if l2 > 0.0 { ((p - a).dot(e) / l2).clamp(0.0, 1.0) } else { 0.0 };
                        let d = p.distance(a + e * u);
                        if d < best { best = d; name = n.clone(); }
                    }
                }
            }
        }
        street.0 = name;
    }
    if let Ok(mut x) = q.single_mut() { x.0 = street.0.clone(); }
}

fn update_hud(time: Res<Time>, player: Res<Player>, origin: Res<Origin>, tiles: Res<Tiles>, weather: Res<Weather>, sky: Res<SkyState>, mut q: Query<&mut Text, With<HudText>>, mut fps: Local<f32>) {
    *fps = *fps * 0.95 + (1.0 / time.delta_secs().max(1e-4)) * 0.05;
    let Ok(mut t) = q.single_mut() else { return };
    let (lat, lon) = origin.latlon(player.pos.x, player.pos.z);
    let m = origin.to_merc(player.pos.x, player.pos.z);
    let ready = tiles.map.values().filter(|s| matches!(s, Slot::Ready(..))).count();
    let mode = match player.mode { Mode::Walk => "Gehen", Mode::Fly => "Fliegen", Mode::Car => "Auto" };
    let mut s = format!("{:.5}° N  {:.5}° O   Höhe {:.0} m\n{} · {:.0} km/h · {:.0} FPS\nWetter: {} · Sonne {:.0}°\nKacheln {}/{}  (Sichtweite {} m)", lat, lon, dem::height(m[0], m[1]), mode, if player.mode == Mode::Car { player.car_speed.abs() } else { player.speed } * 3.6, *fps, weather.name(), sky.elev, ready, tiles.map.len(), (tiles.radius as f64 * TS * origin.k) as i32);
    if player.mode == Mode::Fly { s += &format!("\nFlugtempo ×{:.1}", player.fly_mult); }
    if player.frozen { s += "\nLade Karten …"; }
    if tiles.errors > 0 && ready == 0 { s += &format!("\n⚠ Kartenserver nicht erreichbar: {}", osm::last_error()); }
    t.0 = s;
}

fn update_labels(
    player: Res<Player>,
    tiles: Res<Tiles>,
    origin: Res<Origin>,
    cam: Query<(&Camera, &GlobalTransform), With<PlayerCam>>,
    menu: Res<Menu>,
    mut ui: Query<(&LabelUi, &mut Text, &mut Node)>,
) {
    let Ok((camera, gt)) = cam.single() else { return };
    let eye = gt.translation();
    let c = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
    let mut cands: Vec<(f32, Vec2, &str)> = vec![];
    if !menu.open && !player.frozen {
        for dy in -2..=2 {
            for dx in -2..=2 {
                let k = TileKey { x: c.x + dx, y: c.y + dy };
                let Some(Slot::Ready(_, m)) = tiles.map.get(&k) else { continue };
                let (tx, tz) = origin.tile_translation(k);
                for l in &m.labels {
                    let wp = Vec3::new(tx + l.pos[0], l.pos[1], tz + l.pos[2]);
                    let d = wp.distance(eye);
                    if d > if l.major { 350.0 } else { 55.0 } || d < 2.0 { continue; }
                    if let Ok(sp) = camera.world_to_viewport(gt, wp) { cands.push((d, sp, &l.text)); }
                }
            }
        }
    }
    cands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut placed: Vec<(f32, f32, f32)> = vec![];
    cands.retain(|(_, sp, s)| {
        let w = s.chars().count() as f32 * 8.5 + 8.0;
        if placed.iter().any(|(x, y, pw)| sp.x < x + pw && x < &(sp.x + w) && (sp.y - y).abs() < 20.0) { return false; }
        placed.push((sp.x, sp.y, w));
        true
    });
    for (i, mut text, mut node) in &mut ui {
        if let Some((_, sp, s)) = cands.get(i.0) {
            node.display = Display::Flex;
            node.left = Val::Px(sp.x - 4.0);
            node.top = Val::Px(sp.y - 8.0);
            if text.0 != *s { text.0 = s.to_string(); }
        } else { node.display = Display::None; }
    }
}

fn update_minimap(time: Res<Time>, player: Res<Player>, tiles: Res<Tiles>, origin: Res<Origin>, img: Res<MiniImg>, mut images: ResMut<Assets<Image>>, mut last: Local<f64>) {
    if time.elapsed_secs_f64() - *last < 0.2 || player.frozen { return; }
    *last = time.elapsed_secs_f64();
    let mut pm = tiny_skia::Pixmap::new(220, 220).unwrap();
    pm.fill(tiny_skia::Color::from_rgba8(36, 40, 46, 255));
    let (sy, cy) = player.yaw.sin_cos();
    let scale = 0.8f32;
    let c = TileKey::from_merc(origin.to_merc(player.pos.x, player.pos.z));
    let tf = tiny_skia::Transform::identity();
    let paint = |c: [u8; 3]| { let mut p = tiny_skia::Paint::default(); p.set_color_rgba8(c[0], c[1], c[2], 255); p.anti_alias = true; p };
    let to_s = |tx: f32, tz: f32, p: [f32; 2]| -> (f32, f32) {
        let (dx, dz) = (tx + p[0] - player.pos.x, tz + p[1] - player.pos.z);
        (110.0 + (dx * cy - dz * sy) * scale, 110.0 + (dx * sy + dz * cy) * scale)
    };
    for dy in -2..=2 {
        for dx in -2..=2 {
            let k = TileKey { x: c.x + dx, y: c.y + dy };
            let Some(Slot::Ready(_, m)) = tiles.map.get(&k) else { continue };
            let (tx, tz) = origin.tile_translation(k);
            let poly = |pts: &[[f32; 2]]| { let mut pb = tiny_skia::PathBuilder::new(); for (i, p) in pts.iter().enumerate() { let (x, y) = to_s(tx, tz, *p); if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) } } pb.close(); pb.finish() };
            for w in &m.water { if let Some(p) = poly(w) { pm.fill_path(&p, &paint([84, 136, 190]), tiny_skia::FillRule::Winding, tf, None); } }
            for b in &m.colliders { if let Some(p) = poly(&b.ring) { pm.fill_path(&p, &paint([92, 90, 88]), tiny_skia::FillRule::Winding, tf, None); } }
            for r in &m.roads {
                let mut pb = tiny_skia::PathBuilder::new();
                for (i, p) in r.pts.iter().enumerate() { let (x, y) = to_s(tx, tz, *p); if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) } }
                if let Some(p) = pb.finish() {
                    let st = tiny_skia::Stroke { width: 0.8 + r.rank as f32 * 0.35, ..Default::default() };
                    pm.stroke_path(&p, &paint(if r.rank >= 5 { [236, 226, 170] } else { [200, 200, 200] }), &st, tf, None);
                }
            }
        }
    }
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(110.0, 100.0); pb.line_to(116.0, 118.0); pb.line_to(110.0, 114.0); pb.line_to(104.0, 118.0); pb.close();
    if let Some(p) = pb.finish() { pm.fill_path(&p, &paint([255, 80, 60]), tiny_skia::FillRule::Winding, tf, None); }
    if let Some(i) = images.get_mut(&img.0) { i.data = Some(pm.data().to_vec()); }
}

// ============================================================ Testmodus (Screenshot)
fn test_driver(mut commands: Commands, time: Res<Time>, mut test: ResMut<Test>, tiles: Res<Tiles>, player: Res<Player>, mut exit: EventWriter<AppExit>) {
    let Some(path) = test.shot.clone() else { return };
    let now = time.elapsed_secs_f64();
    if test.started == 0.0 { test.started = now; }
    let ready = tiles.map.values().filter(|s| matches!(s, Slot::Ready(..))).count();
    let all_built = tiles.map.values().all(|s| matches!(s, Slot::Ready(..) | Slot::Failed(_))) && !tiles.map.is_empty();
    if !test.taken && !player.frozen && (all_built || ready >= test.wait_tiles && now - test.started > 240.0) && now - test.started > 6.0 {
        test.taken = true;
        test.exit_at = Some(now + 6.0);
        commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
        println!("Screenshot angefordert, {ready} Kacheln fertig");
    }
    if let Some(t) = test.exit_at { if now > t { exit.write(AppExit::Success); } }
    if !test.taken && now - test.started > 600.0 { println!("Timeout"); exit.write(AppExit::error()); }
}
