# rkos App-Framework (`rkos-app`)

Status: **verbindlich fuer neue Apps**. `crates/app-framework` buendelt das, was
bisher jede App selbst hatte: EL0-Startup, Allocator, Panic-Handler, Fenster,
Event-Loop, VFS, Settings und optional Audio.

## 1. Minimal-App

```rust
#![no_std]
#![no_main]

use rkos_app::{app_main, App};

fn main(app: &mut App) {
    app.window("Demo", 480, 320);
    app.on_key(|key| { /* AppKey */ });
    app.on_frame(|surface| {
        if let Some(mut fb) = surface.framebuffer() {
            fb.fill_rect(20, 20, 120, 60, rkos_app::rkos_theme::Palette::dark().accent);
        }
    });
}

app_main!(main);
```

`scripts/new-app.sh demo "Demo"` erzeugt daraus
`crates/apps/<name>/{Cargo.toml,app.ld,.cargo/config.toml,src/main.rs}` und
traegt die App in `scripts/framework-apps.list` ein. `scripts/build-apps.sh`
baut sie als Prozess-ELF, kopiert sie nach `/apps/demo.elf` und nimmt sie ins
Startmenue auf.

## 2. API

| Methode | Wirkung |
|---|---|
| `App::connect(Box<dyn Transport>, name, w, h)` | `HELLO`/`WELCOME`; Host-Tests injizieren einen Mock-Transport |
| `app.window(title, w, h)` | Fenstertitel + Clientgroesse (Surface wird lazy erzeugt) |
| `app.on_key(fn(Key))` | Tastendruck (nur Presses, Linux-Keycodes + `0x8000|char`) |
| `app.on_pointer(fn(PointerEvent))` | Move/Enter/Leave/Button/Wheel |
| `app.on_frame(fn(&mut SurfaceBuffer))` | Zeichnen; der Framework cleart mit `Palette::window` und committet |
| `app.step()` | Ein Event verarbeiten; `false` bei CLOSE/Fehler |
| `app.run_loop()` | Initialframe + Step-Schleife; Exit-Code aus `AppError` |
| `app.load_settings()` / `save_settings()` | `rkos-config::Settings` ueber die VFS-Fassade (`/disk/rkos/settings.conf`) |
| `app.play_sound(Sound)` / `set_volume(0..100)` | optionaler `rkos-audio`-Mixer, `/dev/snd`-Chunks |
| `app.request_frame()` | naechsten Frame erzwingen |
| `app.with_surface(fn(&mut SurfaceBuffer))` | einmaliger Draw ohne `on_frame` |

`SurfaceBuffer` ist der Shm-Puffer (XRGB8888); `surface.framebuffer()` liefert
den `rkos-gfx`-View. `CONFIGURE` legt im Client neue Puffer an; `FOCUS` und
`FRAME_DONE` steuern Redraw/Backpressure.

## 3. Startup und Fehler

`app_main!(main)` erzeugt `_start`; die Runtime in
`crates/app-framework/src/runtime.rs` besitzt:

- 2-MiB-Bump-Allocator (BSS, kleiner App-BSS),
- `#[panic_handler]` mit `file:line` ueber `rkos-log`,
- Log-Writer auf fd 2 (`write`-Syscall),
- `UnixTransport::connect("/run/de.sock")`.

Schlaegt `connect`/`create` fehl, loggt die Runtime `app panic`/Fehler und
beendet mit `AppError::exit_code()` (10 Connect, 11 Create, 12 Protocol,
13 NoSurface, 14 VFS). Ein sichtbares Hinweisfenster kann die App derzeit nicht
selbst oeffnen (kein `/dev/fb0`-Schreibrecht); der DE bleibt fuer den Hinweis
zustaendig.

## 4. VFS und Settings

`ProcessVfs` implementiert `rkos_terminal::Vfs` mit
`openat`/`read`/`write`/`getdents64`/`mkdirat`/`unlinkat`/`renameat`.
`App::load_settings`/`save_settings` nutzen `rkos-config::parse`/`to_text`
(Default `/disk/rkos/settings.conf`). Kein eigener Parser/Serializer in Apps.

## 5. Audio (optional)

`rkos-audio` ist eingebunden; `/dev/snd` wird lazy geoeffnet. Fehlt es, sind
`play_sound`/`set_volume` still. 20-ms-Chunks (960 Frames, S16 stereo 48 kHz)
werden im `step` gepumpt. Volume kommt aus `Settings.volume`.

## 6. Grenzen

- Der Event-Loop ist eventgetrieben; `on_frame` laeuft nach Events und
  `FRAME_DONE`, nicht als harter 60-Hz-Timer. Animationen muessen
  `request_frame`/`FRAME_DONE` nutzen.
- Pointer/Kontextmenues sind vorhanden, aber noch nicht von allen Apps genutzt.
- Der native Pfad setzt einen funktionierenden DE-Surface-Server
  (`/run/de.sock`) und den Prozess-ELF-Loader voraus. Solange
  `proc: execve ... load NoExec` auftritt, laesst sich kein Prozessfenster
  sehen; Host-Tests und der Mock-Transport laufen trotzdem.

## 7. Erste Nutzer

- **Settings**: `crates/apps/settings-framework` (620x470, `SettingsApp::render`,
  `ROOT_MOUNTS`/`ProcessMount`, `load_settings`); Build ersetzt
  `/apps/settings.elf`.
- **Sysinfo**: `crates/apps/sysinfo-framework` (620x380, `SysInfoApp` in
  `on_frame`); Build ersetzt `/apps/sysinfo.elf`.

## 8. Tests

| Test | Umfang |
|---|---|
| `crates/app-framework` | 4 Host-Tests: Fenster/Key/Frame/Close, CONFIGURE, Key-Mapping, Fehlerpfad |
| `crates/surface-client` | 7 Tests: Wire, Doppelpuffer, Damage, Mock-Server |
| `crates/apps/terminal-shell` | 3 Tests: Prozess-Key-Mapping + Surface-Rendering |
| Template | `new-app.sh` + zwei generierte Apps bauen als ET_EXEC `0x60000000` |
