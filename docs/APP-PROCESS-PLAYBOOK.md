# rkos App-Prozess-Playbook

Status: **verbindlich für neue Apps**. Kurzanleitung für eine App, die als
EL0-Prozess in einem Surface-Fenster läuft. Referenzen:
[`GRAPHICS.md`](GRAPHICS.md) · [`SURFACE.md`](SURFACE.md) ·
[`PROCS.md`](PROCS.md) · [`APPS.md`](APPS.md) · [`APP-FRAMEWORK.md`](APP-FRAMEWORK.md).

## 1. Architektur in fünf Zeilen

1. Der Kernel (`process.rs`) mountet das RKPK-Paket, startet `/system/start`
   (`de.elf`) als PID 1 in einem frischen `UserSpace` (eigene TTBR0) und
   liefert EL0-Runner, Syscall-Handler, Timer/Slices.
2. `de.elf` ist PID 1 und der Desktop-Prozess: er mappt `/dev/fb0` und
   `/dev/input0`, hostet Compositor/Window-Manager und den Surface-Server auf
   `/run/de.sock` und startet beim Boot das Terminal. Weitere Programme laufen
   **ausschließlich im Terminal** (`run <name|pfad>`); das DE-Menü startet
   keine Apps mehr.
3. Der Surface-Server spricht AF_UNIX `SOCK_SEQPACKET`: `accept`, `HELLO`/
   `WELCOME`, `CREATE`/`ATTACH`/`DAMAGE`/`COMMIT`; der Client-fd (memfd) kommt
   per `SCM_RIGHTS` und wird vom DE zero-copy gemappt.
4. Jede App ist ein eigener EL0-Prozess (UserSpace, Stack, BSS, `_start`), der
   `UnixTransport::connect("/run/de.sock")` aufruft, zwei Shm-Puffer anlegt und
   in einer Event-Loop Tasten/Fokus/Configure verarbeitet.
5. Der gemeinsame Puffer ist ein page-granularer memfd-`mmap`: die App schreibt
   Pixel, `ATTACH` schickt den fd, der DE liest ihn direkt – der Kernel kopiert
   nichts.

## 2. Schritt für Schritt: neue App

### 2.1 Gerüst

```sh
scripts/new-app.sh demo "Demo"      # crates/apps/<name> + framework-apps.list
scripts/build-apps.sh               # baut /apps/demo.elf ins system.rkos
```

Das Template (Prozess-Pfad) nutzt `rkos-app`: `app_main!`, `App::window`,
`on_key`, `on_frame`, `step`/`run_loop`. Die App wird als ET_EXEC an
`0x6000_0000` gelinkt und als `/apps/<base>.elf` verpackt. Start nach dem
Deploy im Terminal: `run <base>` (kein DE-Menü).

> **Fallstrick `new-app.sh`:** `build-apps.sh` strippt bei Listeneinträgen
> `-framework` zum Binärnamen (`<name>-framework` → Bin `<name>`). Das Template
> erzeugt aber `[[bin]] name="<name>"`. Also entweder Namen ohne `-framework`
> verwenden oder Listeneintrag/Binärnamen konsistent halten. Template/`rkos-app`
> war lange der App-ABI-Pfad (0x5000_0000, `rkos_app_exports`, `--features app`);
> Prozess-Apps nach dem `crates/apps/terminal-shell`-Muster bauen
> (`_start`, UnixTransport, memfd/ATTACH). Daedalus stellt das Template endgültig
> auf den Prozess-Pfad um; im Zweifel das erzeugte ELF prüfen (Entry `_start`,
> Linkadresse `0x6000_0000`, kein `rkos_app_exports`).

### 2.2 `rkos-app`-API (Prozess)

```rust
fn main(app: &mut App) {
    app.window("Demo", 480, 320);              // Titel + Clientgröße
    app.on_key(|key: AppKey| { /* Linux-Codes + 0x8000|char */ });
    app.on_pointer(|event| { /* Move/Enter/Leave/Button/Wheel */ });
    app.on_frame(|surface: &mut SurfaceBuffer| {
        let Some(mut fb) = surface.framebuffer() else { return };
        fb.clear(rkos_app::rkos_theme::Palette::dark().window);
        fb.fill_rect(24, 24, 160, 96, rkos_app::rkos_theme::Palette::dark().accent);
    });
    app.load_settings();
}
app_main!(main);
```

`run_loop()` zeichnet zuerst ein Initialframe, dann `step()` pro Event; gezeichnet
wird nach `KEY`/`FOCUS`/`CONFIGURE`/`FRAME_DONE` bzw. `request_frame`.
Fehlercodes: 10 Connect, 11 Create, 12 Protocol, 13 NoSurface, 14 VFS.

### 2.3 Surface-Client-Sequenz (Low-Level)

```rust
use rkos_surface_client::unix::UnixTransport;
use rkos_surface_client::{Client, wire::Event};

let transport = UnixTransport::connect("/run/de.sock")?; // SOCK_SEQPACKET
let mut client = Client::connect(transport, "demo")?;    // HELLO -> WELCOME
client.create(480, 320)?;                                // memfd 480*320*4
client.set_title("Demo")?;
{
    let mut buffer = client.buffer()?;                   // SurfaceBuffer
    let mut fb = buffer.framebuffer().unwrap();          // rkos-gfx-View
    fb.clear(rkos_app::rkos_theme::Palette::dark().window);
    fb.fill_rect(24, 24, 160, 96, 0x7c6cf5);
}
client.damage(0, 0, 480, 320);
client.commit()?;   // ATTACH(fd,stride=B*W*4) + DAMAGE + COMMIT, dann Flip
```

**`stride` ist überall Bytes (`width * 4`)**, nie Pixel: `ATTACH`, `DAMAGE`,
`SurfaceBuffer`, Client. Der DE rechnet für seinen `SurfaceState.stride` nur
lokal `/4`. Das erste `commit()` ist Pflicht – ohne ATTACH+DAMAGE+COMMIT bleibt
das Fenster schwarz, selbst wenn `CREATE` geklappt hat.

### 2.4 Event-Loop

```rust
loop {
    match client.poll_event()? {          // blockierend (poll/recvmsg)
        Some(Event::Key { id, code, pressed: true, mods }) if id == client.surface_id() => {
            // 0x8000|ASCII oder Linux-Code -> Taste
        }
        Some(Event::Configure { id, width, height }) if id == client.surface_id() => {
            // Client legt Puffer neu an (memfd/ftruncate/mmap), Full-Damage
        }
        Some(Event::Close { id }) if id == client.surface_id() => break,
        Some(_) => {}
        None => {}
    }
}
```

`FRAME_DONE` gibt den nächsten Puffer frei (Backpressure); `FOCUS` steuert
Redraw. **Ohne blockierenden Syscall (`poll`/`recvmsg`/`nanosleep`) bekommt die
App keinen CPU-Slice**: eine reine Userspace-Spinne läuft nicht. Der DE gibt
die CPU nur in seinem Wartesyscall ab und führt das Kind bis zum Block; ein
beim Resume zurückgesetzter Syscall wird um 4 Bytes zurückgespult und
wiederholt. Debug: `proc: run pid N` gefolgt von `proc: pid N blocked` ist
normal; fehlt `blocked`, hängt die App in einer Spinne.

### 2.5 VFS und Config

`ProcessVfs` (`rkos_terminal::Vfs`) nutzt `openat`/`read`/`write`/`getdents64`/
`mkdirat`/`unlinkat`/`renameat`. Konfiguration über `rkos-config`:
`/disk/rkos/settings.conf`, Fallback `/etc/rkos/settings.conf`;
`app.load_settings()`/`save_settings()` benutzen denselben Parser wie Kernel
und Shell. Daten unter `/disk`, Programme unter `/apps` (RKPK-Paket).

### 2.6 Build und Packen

- `scripts/framework-apps.list` enthält Framework-App-Verzeichnisse; der Build
  strippt `-framework`, baut `--bin <base>` und kopiert `/apps/<base>.elf`.
- `scripts/build-apps.sh` baut zusätzlich Terminal/Settings/Sysinfo als
  Prozess-ELFs und packt `build/apps/system.rkos` (RKPK, `/apps`, `/system`,
  `/etc`, `/roms`, `/modules`).
- ELF: ET_EXEC, Linkadresse `0x6000_0000` (eigener UserSpace; Größe durch
  Prozess-Heap/Physik begrenzt). Host-Tests (`cargo test`) sind Pflicht, der
  QEMU-Beleg folgt unten.
- **Start nur im Terminal:** `run <base>` bzw. `run /apps/<base>.elf [args…]`;
  das DE-Menü startet keine Apps. Der Terminal-Prozess braucht dafür
  `ShellContext::exec` (Daedalus/Hermes-Anbindung).

## 3. Die sieben Fallstricke

| # | Symptom | Ursache | Fix |
|---|---|---|---|
| 1 | `proc: mmap failed: requested=0x127500 memfd=0x127000` oder Exit 32/Schwarzbild | mmap-Länge nicht 4-KiB-aligned bzw. gerundete requested-Pages > memfd-Pages | memfd exakt `w*h*4` truncaten; Kernel rundet `requested` und memfd-Länge page-up und mappt die kleinere Page-Zahl; `EINVAL` nur, wenn die gerundeten requested-Pages die memfd-Pages übersteigen. Erfolg: `proc: mmap ok va=… len=… fd=…` |
| 2 | `de: attach rejected (geometry) id=…` oder verzerrtes Bild | `stride` als Pixel statt Bytes gesendet | Wire/ATTACH/DAMAGE immer Bytes (`w*4`); DE teilt nur intern `/4`; Client-`commit()` sendet bereits `width*4` |
| 3 | `de: attach unknown surface id=…`, keine Events | Client-ID ≠ Surface-ID verwechselt | Wire-ID ist client-lokal (`1`); der DE globalisiert `client*1000 + wire%1000` (z. B. `1001`). In Nachrichten die Wire-ID (`client.surface_id()`) nutzen, DE-Logs zeigen die globale ID (`de: attach ok id=1001 client=1`) |
| 4 | `de: attach length rejected len=…`, `de: attach mmap failed errno=…`, `de: attach rejected (overflow)` | ATTACH-Größe (`stride*height`) > memfd-`ftruncate` oder > 64 MiB / `stride`/`height` unsinnig | memfd **vor** ATTACH auf `w*h*4` truncaten; `stride <= 16384`, `height <= 4096`, `size <= 64 MiB` |
| 5 | Fenster da, aber schwarz/leer | `CREATE` allein reicht nicht; erster Commit fehlt | Erstes `commit()` muss ATTACH (fd + Byte-stride) + DAMAGE + COMMIT senden – auch ohne Zeichnen Full-Damage |
| 6 | App hängt, kein Slice, Timeout | reine Spinne ohne blockierenden Syscall | `poll`/`recvmsg`/`nanosleep` benutzen; `run_loop()`/`step()` tun das; `runtime::pace()` nicht entfernen |
| 7 | `de: heap used=…/…` nahe Limit, Attach schlägt fehl, DE-OOM | DE-Heap (32 MiB, Free-List mit `dealloc`); 3-MiB-Kopien pro Attach, doppelte Backbuffer, große Recv-Puffer | Zero-copy-`map_shm` (page-aligned) nutzen, nur ein Surface-View, kleine Recv-Puffer (2 KiB); `de: heap used` beobachten |

## 4. Debug-Checkliste

**12-Punkte-Schnellcheck (Serilog, in dieser Reihenfolge):**

1. `proc: execve /apps/<app>.elf (entry=…, sp=…, pid N)` – sonst Paket/Entry.
2. `de: surface client connected (client N)` – sonst `/run/de.sock`.
3. `proc: mmap ok va=…` – sonst memfd/Länge (Fallstrick 1).
4. `de: attach ok id=… client=…` – sonst ID/stride/Size (2–4).
5. `proc: run pid N` und `proc: pid N blocked` – sonst Spinne (6).
6. `de: first frame (full) presented` – sonst erster COMMIT (5).
7. Screenshot zeigt Fenster (nicht schwarz).
8. Tastendruck erzeugt `KEY` an der Surface-ID und ändert die App.
9. `FOCUS`-Wechsel (Taskbar/Klick) funktioniert.
10. `CONFIGURE` (Resize) legt Puffer neu an, nächster Commit ist korrekt.
11. `de: heap used=…/…` bleibt deutlich unter 32 MiB; keine OOM-Warnung (7).
12. `rklog -g <app> -l warn` (sobald Provider) zeigt keine unerwarteten Fehler.

Serilog (UART; `rklog` sobald `/dev/kmsg`-Provider steht):

```text
proc: execve /apps/demo.elf (entry=0x60000000, sp=…, pid 2)
de: surface client connected (client 1)
de: attach ok id=1001 client=1
proc: mmap ok va=… len=… fd=…
proc: run pid 2
proc: pid 2 blocked
de: first frame (full) presented
```

Fehlerbilder:

| Log | Bedeutung |
|---|---|
| `proc: execve(path) failed: not found` | ELF fehlt in `/apps` (Paket/Build) |
| `run: foo: ENOENT (nicht gefunden)` | `run`-Name/Pfad nicht auflösbar |
| `run: foo: ENOEXEC (kein ELF-Programm)` | Datei vorhanden, aber kein ladbares ELF |
| `run: foo: EISDIR (ist ein Verzeichnis)` | `run` auf ein Verzeichnis |
| `proc: execve(path) failed: load NoExec` | ELF nicht als Prozess ladbar/Entry falsch (App-ABI statt `_start`) |
| `proc: mmap failed: requested=… memfd=…` | memfd zu klein / Länge nicht page-aligned (Fallstrick 1) |
| `de: attach unknown surface id=…` | falsche ID-Namespace (Fallstrick 3) |
| `de: attach rejected (geometry/overflow) id=…` | stride/height-Validierung (Fallstricke 2/4) |
| `de: attach length rejected len=…` | `stride*height > 64 MiB` oder 0 |
| `de: attach mmap failed errno=… len=…` | memfd-Mapping im DE fehlgeschlagen |
| `de: attach mapping failed id=…` / `de: surface attach failed id=…` | fd fehlt, Registry lehnt ab; ohne `de: attach ok` gibt es kein Bild |
| kein `attach ok` + schwarzes Fenster | ATTACH/Commit fehlt (Fallstrick 5) |

`rklog` (wenn Kernel-Provider gesetzt): `rklog -f` live, `rklog -g demo -l warn`
gefiltert, `rklog --json` maschinenlesbar, `rklog --save /disk/log/boot.log`
persistieren.

## 5. Abnahme pro App

- [ ] Start ausschließlich im Terminal: `run <app>` → `proc: execve
      /apps/<app>.elf` + `de: surface client connected`; kein Framework-Exit
      10–14 bzw. 32 (Surface-mmap), kein DE-Menü-Start.
- [ ] `de: attach ok id=…` und `de: first frame (full) presented`; Screenshot
      (`screendump`) zeigt ein Fenster, nicht schwarz.
- [ ] Tippen: `KEY`-Events kommen an der Surface-ID an (Text/Zähler ändert
      sich), Fokuswechsel funktioniert.
- [ ] Resize: `CONFIGURE` → Client installiert Puffer neu (memfd/ftruncate/
      mmap) → nächster Commit; Fenster bleibt korrekt, keine Artefakte.
- [ ] Belege: Serilog + PNG (`build/<app>-test/…`) und ein `scripts/*-test.sh`-
      bzw. Screenshot-Lauf.
