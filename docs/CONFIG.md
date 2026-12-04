# Konfiguration (`rkos-config`)

`rkos-config` speichert die persistenten Benutzereinstellungen als kleines
`key=value`-Format. Das Crate hat **keine Abhaengigkeiten** (nur `core` +
`alloc`), ist `no_std` und wird von Shell, Desktop und Apps gemeinsam genutzt.

## Dateien und Prioritaet

| Prioritaet | Pfad | Eigenschaft |
|---|---|---|
| 1 | `/disk/rkos/settings.conf` | FAT32-Datenplatte, **persistent** ueber Reboots |
| 2 | `/etc/rkos/settings.conf` | writable Overlay im RAM, nur fuer die laufende Sitzung |

Beim Laden wird zuerst `/disk/rkos/settings.conf` gelesen. Existiert die Datei
nicht (oder ist `/disk` nicht gemountet), wird `/etc/rkos/settings.conf`
verwendet. Die Dateien werden **nicht gemischt**: fehlende Keys in der
gefundenen Datei bekommen ihre Defaults. Ist keine Datei vorhanden, gelten
komplett die Defaults.

Beim Speichern schreibt der Aufrufer nach `/disk/rkos/settings.conf`, wenn
`/disk` gemountet ist; sonst nach `/etc/rkos/settings.conf` (fluechtig).
Vor dem ersten Schreiben muss `/disk/rkos` per `Vfs::mkdir("/disk/rkos", 0o755)`
angelegt werden, falls es fehlt.

Die Konstanten stehen im Crate:

```rust
pub const DISK_PATH: &str = "/disk/rkos/settings.conf";
pub const ETC_PATH: &str = "/etc/rkos/settings.conf";
pub const PATHS: [&str; 2] = [DISK_PATH, ETC_PATH];
```

## Format

* eine `key=value`-Zeile pro Eintrag, getrennt am **ersten** `=`,
* fuehrende/abschliessende Leerzeichen werden entfernt,
* Zeilen, deren erstes Nicht-Leerzeichen `#` ist, sind Kommentare,
* CRLF und LF sind erlaubt,
* unbekannte Keys werden in `Settings::extra` gespeichert und von `to_text`
  wieder ausgegeben (Roundtrip; ein neueres Config-File ueberlebt einen
  aelteren Reader),
* fehlende Keys behalten den Default,
* kaputte Werte/Zeilen werden gemeldet (`ParseReport::warnings`) und durch den
  Default ersetzt, nie ein Panic,
* maximal **4096 Bytes** pro Datei.

Beispiel (`/disk/rkos/settings.conf`):

```ini
# rkos settings -- one key=value per line, # starts a comment
# theme: orchis-dark | classic | orchis-light | system7 | symptom7
# accent: #RRGGBB, 0xRRGGBB or none
# utc_offset_minutes: minutes east of UTC (-720..=840)
# clock_24h: true | false
# show_seconds: true | false
# display_width: even screen width in pixels (320..=3840)
# display_height: even screen height in pixels (200..=2160)
# show_date: true | false          (rkos-Erweiterung, landet in Settings::extra)
# timezone_label: short label, e.g. CET
# wallpaper: absolute path to a PNG/JPEG or none
accent=#7aa2f7
clock_24h=true
display_height=720
display_width=1280
show_seconds=false
theme=orchis-dark
timezone_label=CET
utc_offset_minutes=60
wallpaper=none
```

`to_text` sortiert die bekannten Keys alphabetisch, kommentiert sie kurz und
haengt unbekannte Keys unter `# preserved unknown keys` an (ebenfalls sortiert).
Die Ausgabe ist auf 4096 Bytes begrenzt; dabei koennen am Ende stehende
unbekannte Keys abgeschnitten werden.

## Keys

| Key | Typ | Default | Bedeutung |
|---|---|---|---|
| `theme` | `orchis-dark`, `classic`, `orchis-light`, `system7`, `symptom7` | `orchis-dark` | Desktop-Theme (Gross-/Kleinschreibung und `-`/`_` sind tolerant); `system7` = 1-Bit-Look, `symptom7` = Macintosh-System-7-Look nach dem XFCE-Theme |
| `accent` | `#RRGGBB`, `0xRRGGBB`, `none` | `none` | Akzentfarbe, 24 Bit |
| `utc_offset_minutes` | `i32`, `-720..=840` | `60` | Minuten oestlich von UTC |
| `clock_24h` | `true/false`, `1/0`, `yes/no`, `on/off` | `true` | 24-Stunden-Uhr |
| `show_seconds` | wie `clock_24h` | `false` | Sekunden in der Uhr |
| `display_width` | `u16`, **gerade**, `320..=3840` | `1024` | Bildbreite in Pixeln |
| `display_height` | `u16`, **gerade**, `200..=2160` | `768` | Bildhoehe in Pixeln |
| `timezone_label` | Text | `UTC` | kurzes Label, z. B. `CET` |
| `wallpaper` | absoluter Pfad oder `none` | `none` | Desktop-Hintergrundbild (PNG/JPEG) |

Ungerade oder ausserhalb des Bereichs liegende Aufloesungen werden mit einer
Warnung auf den Default zurueckgesetzt; die Werte gehen an das ramfb-Mode-
Setting des Kernels. Die Grenzen stehen als `DISPLAY_WIDTH_MIN/MAX` und
`DISPLAY_HEIGHT_MIN/MAX` im Crate, die Defaults als
`DEFAULT_DISPLAY_WIDTH/HEIGHT`.

Unbekannte Keys bleiben erhalten, solange sie nicht mit einem bekannten Key
kollidieren.

### Hintergrundbilder (`wallpaper`)

`wallpaper` ist entweder `none` (Theme-Hintergrund: Verlauf bzw. System-7-
Schachbrett) oder ein **absoluter Pfad** zu einer PNG- oder JPEG-Datei. Der
Wert wird nur als Konfiguration gespeichert; der Desktop oeffnet ihn ueber
seine VFS-Fassade. Empfohlene Ablageorte (die Settings-App listet beide):

| Verzeichnis | Inhalt | Lebensdauer |
|---|---|---|
| `/etc/wallpapers/` | mitgelieferte Beispielbilder (System-Paket) | wird bei Paket-Update ersetzt |
| `/disk/wallpapers/` | eigene Bilder des Nutzers | persistent auf der FAT32-Datenplatte |

Gespeichert wird z. B.:

```ini
wallpaper=/etc/wallpapers/berge.png
# oder
wallpaper=/disk/wallpapers/urlaub.jpg
```

Die Settings-App (Zeile „Hintergrund") zyklisch durch `none` und alle
`.png`/`.jpg`/`.jpeg`-Dateien aus beiden Verzeichnissen; die Auswahl wird
sofort gespeichert, damit der Desktop sie beim naechsten 1-s-Poll anwendet.
Gespeichert wird zuerst nach `/disk/rkos/settings.conf`; ohne Datenplatte
fallen die App-Pfade auf `/tmp/rkos/settings.conf` (fluechtig) und
`/etc/rkos/settings.conf` (RAM-Overlay) zurueck. Der Kernel bietet
`fsync(2)`/`fdatasync(2)` (NR 82/83) und flusht beim `close`; da die App ueber
`Sys::write_file` schreibt (das schliesst), ist kein separater App-Flush noetig
(siehe `docs/DE.md`).
Ungueltige Werte (leer, relativ, Kontrollzeichen, laenger als 255 Bytes)
werden mit einer Warnung auf `none` zurueckgesetzt. Dateigroesse und
Bildabmessungen prueft der Decoder (siehe `docs/DE.md` und `docs/GRAPHICS.md`).

## API

```rust
use rkos_config::{parse, parse_with_report, to_text, Settings, DISK_PATH, ETC_PATH};

let settings = parse(text);                       // Warnungen verwerfen
let (settings, report) = parse_with_report(text); // Warnungen sammeln
for warning in &report.warnings {
    rkos_log::logln!("config: {warning}");
}
let rendered = to_text(&settings);
```

`Settings` ist `Clone + Debug + PartialEq + Eq`; `Default` liefert die oben
genannten Werte. `ThemeName` ist ein `Copy`-Enum mit `as_str()`/`parse()`,
`ThemeName::ALL` (alle Varianten in UI-Reihenfolge: Orchis Dark, Classic,
Orchis Light, System 7, Symptom 7) und `label()` (Anzeigename, z. B.
`"Orchis Dark"`, `"System 7"` oder `"Symptom 7"`); serialisiert wird weiterhin
nur `as_str()` (`"system7"`, `"symptom7"`).

### System 7 / Symptom 7

`theme=system7` waehlt den 1-Bit-Look (schwarz/weiss, gestreifte Titelleisten,
Menueleiste oben, Doppellinien-Dialoge). `theme=symptom7` waehlt den
Macintosh-System-7-Look nach dem XFCE4/GTK3-Theme "Symptom 7" (Chrome
`#efe8ef`, weisser Dokumentbereich, graue Titelstreifen, kein Schatten). Der
`accent`-Key wird fuer beide Themes ignoriert; ein Radius wird nicht
verwendet. Die Zeile „Design" der
Settings-App zyklisch ueber `ThemeName::ALL`, speichert den Namen und der
Desktop uebernimmt die Aenderung ohne Neustart, sobald er die Datei erneut
liest (1x/s).

## Nutzung in Kernel/Apps

Laden (Beispiel mit `rkos-vfs`; Fehler werden geloggt, nie fatal):

```rust
fn load_settings(vfs: &Vfs) -> rkos_config::Settings {
    let text = if let Ok(bytes) = vfs.read_file(rkos_config::DISK_PATH) {
        String::from_utf8_lossy(&bytes).into_owned()
    } else if let Ok(bytes) = vfs.read_file(rkos_config::ETC_PATH) {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        return rkos_config::Settings::default();
    };
    let (settings, report) = rkos_config::parse_with_report(&text);
    for warning in report.warnings {
        rkos_log::logln!("config: {warning}");
    }
    settings
}
```

Speichern (persistente Platte bevorzugt):

```rust
fn save_settings(vfs: &Vfs, settings: &rkos_config::Settings) -> Result<(), Errno> {
    let target = if vfs.is_dir("/disk") {
        rkos_config::DISK_PATH
    } else {
        rkos_config::ETC_PATH
    };
    if vfs.is_dir("/disk") {
        let _ = vfs.mkdir("/disk/rkos", 0o755);
    }
    vfs.write_file(target, rkos_config::to_text(settings).as_bytes())
}
```

Der Desktop liest die Werte beim Start (Theme/Farben/Uhr) und schreibt sie bei
Aenderungen ueber den Settings-Dialog zurueck.

### Nutzung durch Userland (Desktop/Apps)

Der Kernel parst `settings.conf` **nicht** mehr fuer UI-Zwecke und wendet keine
Theme-/Uhr-/Anzeige-Politik an. Er stellt nur VFS, Zeit und die Geraete bereit;
die Einstellungen gehoeren dem Desktop-Prozess (`/system/start`-Kind) und der
Settings-App.

Ablauf im Desktop-Prozess:

1. Beim Start `/disk/rkos/settings.conf` ueber `rkos_vfs` lesen, sonst
   `/etc/rkos/settings.conf`, sonst Defaults.
2. `rkos_config::parse_with_report()` aufrufen; Warnungen loggen und bei
   Bedarf im UI anzeigen.
3. Theme/Farben/Uhr im Userland anwenden; die Anzeige-Aufloesung
   (`display_width`/`display_height`) ueber die Display-Schnittstelle
   (`/dev/fb0`/Display-ABI) setzen.
4. Die Datei periodisch (max. 4 KiB) erneut lesen, Text vergleichen und bei
   Aenderung erneut parsen/anwenden.
5. Aenderungen der Settings-App schreiben ueber
   `vfs.write_file(DISK_PATH, to_text(&settings).as_bytes())` zurueck
   (Fallback `ETC_PATH`). `show_date` bleibt als `extra`-Key erhalten.

Die Settings-App (`crates/apps/settings`) und der Desktop nutzen **dieselbe**
`rkos_config::Settings`; es gibt keinen zweiten Parser und keine zweiten
Defaults. Der Kernel liest die Datei nicht und kennt keine Theme-Namen.

## Grenzen

* Kein verschachteltes Format, keine Listen, keine Quotes/Escapes.
* Kommentare werden beim Parsen verworfen; `to_text` erzeugt eigene Kommentare.
* Werte duerfen Leerzeichen enthalten (`timezone_label=Central Europe`), aber
  keine Zeilenumbrueche.
* `timezone_label` wird nicht auf eine feste Laenge gekuerzt; die 4-KiB-Grenze
  der Datei gilt trotzdem.
