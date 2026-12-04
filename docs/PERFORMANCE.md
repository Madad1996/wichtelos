# rkos Performance

Messwerte und die Gründe dahinter. Alle Zahlen sind **gemessen** (QEMU,
1024×768), keine Zielwerte. Wo ein Wert nur unter einer bestimmten
Beschleunigung gilt, steht das dabei.

## 1. Messpunkte

| Szenario | Umgebung | Messwert |
|---|---|---|
| GameBoy, vor dem volatile-/RAM-Pfad | TCG, HVF-Lauf defekt | **12** |
| GameBoy, RAM-Pfad | TCG (`-cpu cortex-a57`) | **23–24** |
| GameBoy, RAM-Pfad | HVF nativ (`-cpu host -accel hvf`) | **55–60** |
| Doom (Software-Renderer) | QEMU | **37** (unverändert) |
| DE-Frame/Baseline, GameBoy-Overlay | HVF nativ | **60,5 fps**, 16,5 ms (min 13,0 / max 33,0) |
| GameBoy-Client (Overlay) | HVF nativ | **62,5 fps** |
| DE-Frame bei GameBoy-Pacing (frühere Messung) | QEMU | **17,9 ms** (≈ 56 fps) |

Die Werte sind Momentaufnahmen; RAM-, Cache- und Host-Auslastung verschieben
sie. Die native Zeile braucht `-smp 1` (siehe
[X86_64.md](X86_64.md#macos-m1-nativ)).

Die früher notierte **19-fps**-Zahl stammt aus dem 21:33-Image mit einem
fehlerhaften Overlay-Zähler und ist **nicht** die Baseline. Die Abnahme misst
60,5 DE-FPS bei 16,5 ms (min 13,0 / max 33,0) und 62,5 fps im GameBoy-Client
(`build/integration/b4-hvf-02-gb-overlay.png`).

## 2. Wo die Zeit hingeht

### 2.1 Der alte Flaschenhals: `write_volatile` pro Pixel

`Framebuffer::new` modelliert MMIO: jeder Pixelzugriff ist ein
`read_volatile`/`write_volatile`. Der Compiler darf solche Stores nicht
zusammenfassen, und unter TCG kostet jeder einzelne davon einen teuren
Emulationsschritt. Im alten Pfad liefen ca. **270.000 Pixel pro Frame** durch
diese Einzelstores (Fensterfläche neu zeichnen, in den Backbuffer kopieren,
nach `/dev/fb0` präsentieren).

### 2.2 Der neue Pfad: RAM-Puffer mit normalen Stores

`crates/gfx` unterscheidet seit dem Fix zwei Arten von `Framebuffer`:

| Konstruktor | Speicher | Zugriff |
|---|---|---|
| `Framebuffer::new` | MMIO (`/dev/fb0`, ramfb) | `read_volatile`/`write_volatile` pro Pixel |
| `Framebuffer::new_ram` | Heap/statisches RAM | normale Loads/Stores, zeilenweises `fill`/`copy_from_slice` |
| `Framebuffer::from_slice` | `&mut [u32]` im RAM | dito; nur 32-bpp-Formate |

Compositor-Backbuffer, Wallpaper-Cache und Surface-Puffer sind RAM und laufen
über `new_ram`/`from_slice`. Der Pixelverkehr ist damit
`Surface → Backbuffer → /dev/fb0` und beträgt bei 1024×768 ca. **2 MB pro
Frame** statt 270k einzelner volatiler Stores. Das ist der Sprung von 12 auf
23–24 fps unter TCG (und auf 55–60 fps unter HVF).

### 2.3 Compositor: Diff gegen einen RAM-Schatten

`rkos-compositor` vergleicht den neuen Backbuffer nicht mit dem
MMIO-Framebuffer, sondern mit einem **RAM-Schatten** des zuletzt
präsentierten Frames (`Compositor::shadow`, ein `Vec<u32>`, bei 1024×768
3 MiB). Ein MMIO-Read pro Pixel entfällt; nur die tatsächlich geänderten
Zeilen werden nach vorn kopiert. Der Schatten kostet Speicher, nicht Zeit.

### 2.4 Direct-Surface: Client-Pixel direkt auf den Schirm

Ein Surface-Client, dessen Puffer das Fenster exakt und deckend füllt, kann
`App::direct_surface` liefern (`crates/de/src/app.rs`,
`crates/de-bin/src/surface_server.rs`). Der WM kopiert die Zeilen dann direkt
in den Scanout, statt sie erst in den Backbuffer zu komponieren und dort
erneut zu diffen (`present_with_overlay`, `present_overlay_only`). Das ist der
Pfad für animierte Apps (GameBoy, Doom); er greift nur, wenn das Fenster oben
liegt und weder Cursor, Menü, Hilfe noch Dialog es überdecken.

Der Backbuffer wird dabei nicht neu gezeichnet: `render_present_overlay_only`
überspringt Wallpaper, Fenster und Taskbar und kopiert nur die Surface-Zeilen.
Der gemeldete Dirty-Anteil wird um das Surface-Rechteck erweitert, damit das
Overlay nicht `dirty 0 %` zeigt, obwohl sichtbar neu gezeichnet wird.

### 2.5 Was unverändert bleibt

Doom bleibt bei **37 fps**: Der Software-Renderer ist CPU-gebunden, nicht
Pixel-Transfer-gebunden. Der Umbau beschleunigt den Weg auf den Schirm, nicht
die Berechnung.

## 3. Selbst messen

- **F9** im DE öffnet das FPS/Profiler-Overlay: `FPS`, `avg ms (min/max)`,
  Sparkline der letzten 60 Frames, Heap, Prozesse, Surfaces, Dirty-Anteil,
  Frame-Bytes und pro Surface-Client `#<client> <name> <fps>`. Die FPS-Zahl ist
  `1000 / mittlere Frame-Zeit` über ein 1-s-Fenster; min/avg/max laufen über
  den Ring von 120 Frames (`crates/de/src/overlay.rs`).
- Serienlog: `de: compositor <w>x<h>, backbuffer <n> MiB`,
  `de: first frame (full) presented`, `de: heap used=…/…`.
- Row-Diff und `present_kb`: `scripts/flicker-test.sh`.
- Gesamtlauf: `scripts/verify-all.sh` (siehe [TESTING.md](TESTING.md)).

## 4. Grenzen

- Die Zahlen gelten für den emulierten/nativen QEMU-Lauf, nicht für echte
  Hardware.
- Das DE-Overlay misst die Zeit zwischen zwei `render_present`-Aufrufen, nicht
  die reine GPU-/Kopierzeit; Idle-Lücken über 250 ms starten ein neues
  FPS-Fenster (`IDLE_GAP_MS`).
- Der Direct-Surface-Pfad ist derzeit nur für deckende XRGB8888-Clients
  aktiv; im System-7-Theme und bei überdeckten Fenstern fällt der WM auf den
  normalen Zeichenpfad zurück.

## 5. Offene Punkte und Korrekturen

- **Timer-/Scheduler-Deadlines sind teilweise erledigt:** `nanosleep`
  blockiert jetzt echt (`block_sleep`/`take_sleep_done`), der Timer wird
  one-shot auf `min(10 ms, Deadline)` programmiert, `wake_expired` weckt die
  Prozesse und der Idle-Pfad nutzt `wfi`. Offen und **optional** ist nur die
  ASID-TLB-Optimierung (2B); die Baseline zeigt, dass `vmalle1is` nicht der
  Flaschenhals ist. Preemption/Timer-Quantum fehlen weiterhin (siehe
  [PROCS.md](PROCS.md)).
- Der Hover-/Indigo-Bug ist **behoben** (Ursache/Fix/Belege:
  [GRAPHICS.md](GRAPHICS.md#33-behobener-fehler-hover-über-surface-fenstern)).
