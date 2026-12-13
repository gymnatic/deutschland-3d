# Analyse: Kartendaten → detailgetreue 3D-Welt

## Quellen
| Quelle | Nutzbar? |
|---|---|
| Google/Apple Maps | Eigene Daten, Lizenz erlaubt keine Extraktion/eigene Darstellung. Google Photorealistic 3D Tiles nur per API unter deren Bedingungen, ohne Straßenmobiliar/Physik. |
| OpenStreetMap (ODbL) | Gewählt: Gebäude, Straßen mit Tags (Spuren, Bordstein, Belag), Bäume, Mobiliar. Live via Overpass, frei. |
| Höhen | Terrarium (global, ~10 m); besser: DGM1 der Länder. |
| Luftbilder / 3D-Städte | Länderweise offene DOP20, LoD2, teils texturierte Meshes (NRW, Hamburg, Berlin) – Lizenz je Land; Roadmap. |
| Wetter | Open-Meteo (frei). |

## Verfahren
WGS84 → Web-Mercator → lokale Meter (1 Einheit = 1 m, Breitengrad-Korrektur cos φ). Welt in Kacheln (z16 ≈ 385 m), asynchron geladen, auf Platte gecacht, Floating Origin gegen Float-Ungenauigkeit.
Gebäude: Polygon → Triangulation (earcut) → Extrusion, Dachform aus Tags, Fassadenmaterial aus Tags/Hash. Straßen/Flächen: Texturmalerei + Klassenkarte (Oberflächenshader), Gehwege/Bordsteine als 3D-Geometrie. Fehlende Details: Regeln (Laternen ~30 m, Mülleimer, Bäume, Parkplätze), deterministisch per Hash. Oberflächen: prozedurale Shader mit Bump, Nässe, Schnee, Nachtleuchten.
## Engine
Rust + Bevy: nativ, schnell, volle Shaderkontrolle, installierbar; Unity/Unreal wären schwerer reproduzierbar und lizenzbehaftet, Godot weniger Kontrolle über Streaming/Rendering.
