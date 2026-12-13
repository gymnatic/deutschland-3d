# Deutschland 3D

3D-Spiel im Maßstab 1:1. Die Welt wird zur Laufzeit aus echten Kartendaten erzeugt, je nachdem wo du in Deutschland bist.
Rust + Bevy 0.16 (wgpu, nativ).

## Starten
```bash
cargo run --release
```
Voraussetzung: Rust (rustup.rs), Internet beim ersten Besuch eines Ortes (danach Cache). Linux braucht zusätzlich die Bevy-Systembibliotheken (siehe `.github/workflows/release.yml`).
Installer für Windows/macOS/Linux baut der GitHub-Workflow `Installer bauen` (cargo-packager).

## Steuerung
WASD gehen · Shift rennen · Leertaste springen · Maus umsehen · F fliegen (Mausrad = Tempo) · E Auto · Esc Menü (Orte, Suche: Text + Enter)
T/Shift+T Uhrzeit ±2 h · Y echte Zeit · V Wetter wechseln (Live/Klar/Heiter/Bewölkt/Regen/Gewitter/Schnee/Nebel) · [ ] Sichtweite

## Datenquellen
- © OpenStreetMap-Mitwirkende (ODbL) via Overpass: Straßen, Gebäude, Bäume, Mobiliar, Orte
- Höhen: Terrarium-Kacheln (AWS Open Data) · Wetter: Open-Meteo · Suche: Nominatim (Nutzungsrichtlinie beachten)
- Schrift: DejaVu Sans (freie Lizenz)
Fehlende Details (Laternen, Mülleimer, Bordsteine, Pfützen, parkende Autos, Bäume) werden regelbasiert plausibel generiert.
Overpass-Server ändern: Umgebungsvariable `DEUTSCHLAND3D_OVERPASS`.

## Neu in dieser Version
Fassadenstile nach Baujahr/Gebäudeart (Altbau, Plattenbau, Glasbau, Ladenzonen, Kirchen), fensterlose Wahrzeichen (Tore, Dome, Denkmäler), Terrassen/Außengastronomie, Straßentunnel mit Rampen und Portalen, Bahnübergänge mit Schranken und Andreaskreuzen, Kreuzungen mit Haltelinien/Zebrastreifen, feineres Gelände mit Straßenkorridoren.
Dazu: Balkone (Altbau/Plattenbau), Dachgauben, Garagentore, Carports, Dachaufbauten (Treppenhaus, Lüftung, Solar, Dachterrasse).
Hinweis: Nach dem Update werden die Kartendaten neu geladen (Cache-Ordner `osm-v3`).

## Grenzen / Roadmap
Keine Luftbilder (länderweise DOP20 mit eigener Lizenz geplant), keine echten Fassaden (geplant: offene texturierte 3D-Stadtmodelle der Länder, Pilot Berlin; bis dahin prozedural nach Tags), keine LoD2-Dächer, keine volumetrischen Wolken/Nebel, kein Ton, keine Fußgänger/Verkehr. Bordsteine heben die Spielerhöhe noch nicht an. die Fassadenstile sind Heuristiken aus OSM-Tags, keine echten Fassaden. Am Horizont kann bei Hanglagen noch ein dunkles Band sichtbar sein.
Testmodus: `D3D_START=lat,lon D3D_SCREENSHOT=pfad.png D3D_WEATHER=Regen D3D_HOUR=22`.
