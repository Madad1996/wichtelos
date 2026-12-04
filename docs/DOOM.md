# Doom auf rkos

Status: **spielbarer E1M1-Port** als Framework-App `crates/apps/doom` mit
`no_std`-Engine in `crates/doom`. Kein OpenGL, kein `std`, kein GPU-Treiber:
ein Software-Rasterizer schreibt 320×200 XRGB8888 und skaliert 2× in die
640×400-Surface des Desktops.

![Doom in QEMU](doom.png)

## 1. Was läuft

| Stufe | Stand | Beleg |
|---|---|---|
| 1. WAD-Parser | IWAD/PWAD, Directory, E1M1/MAP01, alle acht Karten-Lumps, TEXTURE1/2, PNAMES, PLAYPAL, Patches, Flats, Sprites | 4 Host-Tests, `cargo test` |
| 2. Level-Renderer | BSP-Traversal, texturierte Wände, 64×64-Flats perspektivisch, Light-Shading, Sky-Gradient | `build/doom-level.png`, `build/doom-views.png`, `build/doom-topdown.png` |
| 3. Spieler/Input | WASD/Pfeile, Drehen, 35-Hz-Tick, Kollision gegen Linedefs, Step-Up | Bewegung im QEMU-Screenshot/Log |
| 4. Sprites/HUD | Billboard-Gegner/Items, Pistole-Hitscan, Pickups, Statusbar (Health/Armor/Ammo/Kills/FPS) | `build/doom.png`, Kills 1/52 |
| 5. Türen/Lifts | Sector-Specials 1/2/3/4/31 (Türen), 62/88 (Lifts), Trigger per `E` über Linedefs | `build/doom-lift.png` (Meldung „Lift“) + Host-Test |
| 6. Sound | optional: `rkos_audio`-UI-Sounds für Schuss/Tür/Pickup; keine Doom-Sound-Lumps | Code |
| 7. Paketierung/Doku | `/apps/doom.elf`, WAD per `populate-data-disk.sh` nach `/disk/roms` (E1M1-Subset), Startmenü + Terminal `run`, diese Doku | Paket 3,8 MB ohne ROMs, ESP bootet |

QEMU-Messwerte (512 MiB, Cortex-A57, TCG): Ladezeit **173–253 ms**,
**35–37 FPS**, Render **11–13 ms**, Blit **3–4 ms** pro Frame. Der
Lift-Screenshot zeigt die Engine bei aktiviertem Sector-Special.

## 2. Architektur

```
crates/apps/doom/src/main.rs     EL0-Prozess, App-Framework, VFS-Streaming, HUD, Tasten
crates/doom/src/wad.rs           WAD-Header/Directory + ReadAt (Slice oder VFS-Datei)
crates/doom/src/map.rs           E1M1/MAP01-Lumps -> Level, BSP-Punkt-Lookup
crates/doom/src/texture.rs       PLAYPAL, TEXTURE1/2, PNAMES, Patch-Decoder, Flats, Sprites
crates/doom/src/render.rs        Software-Renderer (BSP, Wände, Visplanes, Billboards)
crates/doom/src/game.rs          35-Hz-Simulation, Kollision, Türen/Lifts, Items, Hitscan
crates/doom/src/math.rs          BAM-Sinustabelle, sqrt, floor/ceil (kein libm)
crates/doom/src/sin_table.rs     generierte 1024er-Q15-Tabelle
```

Der WAD wird **nicht** komplett geladen: `Wad::open` liest Header und
Directory über `ReadAt`, einzelne Lumps werden per `lseek`+`read` gelesen.
Das komplette Freedoom-IWAD ist 28 MB, der Bump-Heap der Runtime 16 MB
(Feature `heap-16m`).

### Portierungsentscheidungen (rust-doom → rkos)

* **OpenGL → Software:** rust-doom rendert mit glium/GL 3.3. rkos hat keinen
  GPU-Pfad; `render.rs` implementiert BSP-Traversal, Wand-Clipping, Visplanes
  und Billboards direkt. Die WAD-/Map-Strukturen und das BSP-Konzept sind an
  rust-doom angelehnt (MIT, siehe `THIRD_PARTY.md`), der Rasterizer ist neu.
* **std → no_std/alloc:** kein `std::fs`, `std::thread`, `std::time`. Dateien
  über `rkos_app::vfs::File` (openat/lseek/read), Zeit über
  `clock_gettime(CLOCK_MONOTONIC)`, kein Thread.
* **Speicher:** Texturen werden als `u16`-Paletten-Texel komponiert
  (`0xffff` = transparent). Flats werden als 64×64-Rohdaten geladen und
  perspektivisch gemappt; Light-Shading über eine vorberechnete 16×256-Tabelle.
* **Flats/Sky:** Flats sind echte Texturen, kein Solid-Color-Fallback mehr.
  `F_SKY1` bekommt einen Himmel-Gradienten (kein SKY1-Patch nötig).
* **Sprites:** Billboards, ein Frame pro Thing-Typ (erste vorhandene
  Rotation), Tiefentest gegen die Wand-Spalten. Keine Monster-KI, kein
  Projektil, keine Explosionen.
* **Sound:** `rkos_audio`/`/dev/snd` ist optional; Schuss/Tür/Pickup lösen
  kurze UI-Sounds aus. Doom-Sound-Lumps (DMX/PC Speaker) sind nicht dekodiert.

### Notwendige API-Fixes

Beim Port fehlten drei Dinge, die für Spiele zwingend sind:

1. **`rkos-surface-client`:** `commit()` schickte jedes Frame ein `ATTACH` mit
   demselben Shm-Fd. Der DE mappte ihn jedes Mal neu und leakte FDs/VAs; nach
   ~1000 Frames (≈30 s bei 35 Hz) folgte ein Data Abort im DE. Jetzt wird jeder
   der zwei Doppelpuffer genau einmal attached.
2. **`rkos-app`:** `on_key_event` existierte, wurde aber im Key-Zweig von
   `App::step` nie aufgerufen. Jetzt werden Press **und** Release an den
   Callback gegeben (`on_key` bleibt Press-only).
3. **`de-bin`:** Der Input-Decoder verwarf Key-Releases. Sie werden jetzt als
   `InputEvent::KeyRelease` an die fokussierte Surface weitergereicht
   (`queue_key_release` + sofortiges `deliver_keys`), damit WASD halten
   funktioniert.

Zusätzlich: `File::open` fällt bei `st_size == 0` (RKPK-/ROFS-Schicht) auf
`lseek(SEEK_END)` zurück; ohne das meldete der Parser „WAD zu kurz“.

## 3. Steuerung

| Taste | Wirkung |
|---|---|
| `W` / `S` / `↑` / `↓` | vorwärts / rückwärts |
| `A` / `D` | seitwärts (Strafe) |
| `←` / `→` | drehen |
| `Space` | Pistole feuern |
| `E` | benutzen (Tür/Lift) |

Laufen ist immer aktiv (48 Units/Tick). Es gibt kein Mouse-Look und kein
Springen. `Esc` beendet die App nicht; das Fenster wird über den DE geschlossen.

## 4. Bauen und Starten

```bash
# Einmalig: Freedoom-WAD (nicht committen)
curl -L -o /tmp/freedoom.zip \
  https://github.com/freedoom/freedoom/releases/download/v0.13.0/freedoom-0.13.0.zip
unzip -j /tmp/freedoom.zip '*/freedoom1.wad' -d roms/

# Apps + Paket
scripts/build-apps.sh                 # baut doom.elf, erzeugt das E1M1-Subset
bash scripts/build-de-elf.sh
cp build/de.elf build/apps/root/system/start
crates/pkg/target/release/rkos-pkg-build \
  --out build/apps/system-de.rkos build/apps/root

# ESP
scripts/build-esp.sh \
  crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi \
  build/esp-doom.img 64 \
  crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel \
  build/apps/system-de.rkos
```

Start im Desktop über das Startmenü (`Doom`) oder im Terminal:

```
run /apps/doom.elf
```

Startmenü-Eintrag „Doom“ oder Terminal `run /apps/doom.elf`; der
Terminal-Weg funktioniert unabhängig von der jeweils aktiven
DE-Launcher-Policy.

## 5. WAD-Paketierung und die 16-MiB-Grenze

Das vollständige `freedoom1.wad` ist **28.795.076 Bytes**. Der Bootloader
akzeptiert Pakete nur bis **16 MiB** (`crates/bootloader/src/kernel.rs`,
`MAX_PACKAGE_FILE`). Deshalb erzeugt `scripts/make-doom-wad.py` aus dem vollen
IWAD ein gültiges E1M1-Subset:

* E1M1 + THINGS/LINEDEFS/SIDEDEFS/VERTEXES/SEGS/SSECTORS/NODES/SECTORS/
  REJECT/BLOCKMAP,
* PLAYPAL, TEXTURE1, TEXTURE2, PNAMES,
* die von E1M1 verwendeten Patches (163),
* die 43 verwendeten Flats,
* je einen Sprite-Lump pro Thing-Typ (27).

Ergebnis: **1.517.545 Bytes, 248 Lumps**; das Gesamtpaket bleibt mit
**6,3 MB** unter der Grenze. Das Subset ist ein vollwertiges IWAD und wird
von den Host-Tests wie das Original geparst/gerendert.

Für alle Episoden: das volle WAD auf die beschreibbare Datenpartition legen,
z. B. `/disk/roms/freedoom1.wad`. Die App probiert diese Pfade in dieser
Reihenfolge:

```
/disk/roms/freedoom1.wad
/roms/freedoom1.wad
```

Fehlt beides, nennt der Fehlerschirm beide Pfade. `scripts/populate-data-disk.sh`
kopiert das E1M1-Subset (erzeugt von `scripts/make-doom-wad.py`) nach
`/disk/roms`; das WAD ist nicht Teil des Systempakets (16-MiB-Limit) und in
`.gitignore` ausgenommen.

## 6. Tests

```bash
cd crates/doom && cargo test --release
```

Aktuell **9 Host-Tests** (alle grün):

* `wad`: Header/Directory (3163 Lumps im vollen Freedoom), PLAYPAL,
* `parse_e1m1_sections`: E1M1 mit **1196 Vertices, 1175 Linedefs, 1829
  Sidedefs, 182 Sektoren, 2057 Segs, 682 Subsectors, 681 Nodes, 292 Things**;
  BSP-Validierung, Punkt-in-Sektor,
* `load_textures_and_flats`: **114 Wände, 43 Flats**, TEXTURE2 vorhanden,
* `mini_wad`: das gepackte 1,5-MB-Subset parst und rendert identisch,
* `render`: erster Blick erzeugt **205 Farben**, untere Bildhälfte nicht leer,
  PPM `build/doom-level.ppm`,
* `views`: vier Blickrichtungen + Top-Down-Karte,
* Bewegung, Tür-Special (Host-Simulation).

QEMU-Belege:

| Datei | Inhalt |
|---|---|
| `build/doom.png` | Spiel in QEMU, Gegner-Sprites, HUD, Ammo 45, Kills 1/52 |
| `build/doom-lift.png` | aktivierter Lift („Lift“-Meldung), blaue Slime-Flat |
| `build/doom-level.png` | Host-Renderer, erster Blick |
| `build/doom-views.png` | vier Blickrichtungen |
| `build/doom-topdown.png` | Top-Down-Sektorkarte |

## 7. Grenzen / nächste Schritte

* Nur E1M1 aus dem Paket; weitere Karten über das volle WAD auf `/disk`.
* Keine Monster-KI, keine Schusswechsel der Gegner, keine Projektile.
* Keine Türen mit Schlüsseln (Special 26/27/28 meldet nur „verschlossen“).
* Kein Mouse-Look, kein Springen, kein Speichern/Laden.
* Keine Doom-Musik/Sound-Lumps; nur UI-Sounds.
* Mid-Texturen (Gitter) werden nicht gezeichnet; transparente Wände fehlen.
* Der DE übergibt Tasten erst nach Fokus; im Startmenü per Tastatur
  navigieren (`↓`, `Enter`) oder `run /apps/doom.elf` im Terminal nutzen.
