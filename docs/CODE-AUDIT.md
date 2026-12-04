# Schlampereien-Audit (rkos)

Stand: 2026-12-03, nach Theme-/Wallpaper-, Syscall-/VFS-, Grafik-/Performance- und Restart-Runde.

**Methode:** gezielte Suchen (`TODO|FIXME|HACK`, `let _ =`, `NoSys|NotSupp`, `unsafe` vs. `SAFETY`,
`allow(dead_code)`), Testläufe pro Crate, ein `cargo`-Lauf im Repo-Root, Blick in `build/`, `dist/`,
`.live/` und in Live-Serienlogs. Kein Voll-Audit jeder Zeile — nur Dinge, die beim Draufschauen
sofort auffallen oder beweisbar kaputt sind.

Bewertung: **P0** = blockiert/funktioniert nicht, **P1** = funktioniert nur über Workaround,
**P2** = Hygiene/Prozess, **P3** = Härtung/Kosmetik.

---

## Stand 2026-12-03 — Übersicht

| # | Punkt | Status |
|---|---|---|
| 1 | Root-Workspace zeigt in `build/tmp/*` | **behoben** (`members = ["crates/common"]`, Scratch-Crates geloescht; `cargo metadata` exit 0) |
| 2 | Roter `futex_wait_and_wake` | **behoben** (Mock implementiert `futex_wait`/`futex_wake`; Suite gruen) |
| 3 | `/tmp`-Fallback toter Code | **behoben** (`mkdirat` im Kernel, `mkdir` flusht jetzt; `EEXIST` = Erfolg) |
| 4 | `.cache-flush`-Hack | **entfernt** (`flush_pending_writes()` geloescht) |
| 5 | Fehlendes `fsync(2)` | **behoben** (`FileTable::fsync` + Dispatch 82/83, `close` flusht) |
| 6 | Fehlende Doku zur Persistenz | **behoben** (`fsync`/`close`/Metadaten-Flush in `CONFIG.md`, `DE.md`, `GRAPHICS.md`, `VFS.md`) |
| 7 | Doku-Drift Settings-Pfad + Agenten-Tabelle | **behoben** |
| 8 | Pfadkonstanten dreimal hartkodiert | offen |
| 9 | `dist/`-Artefakte gemischt alt | **behoben** (neu gebaut, Manifest/SHAs konsistent) |
| 10 | `.live/tests.json` veraltet/handgepflegt | **teilweise** (`verify.runs.quick/full` + `verify.latest` werden jetzt geschrieben) |
| 11 | 16 GB / 152 ESP-Images in `build/` | **behoben** (16 GB → 7,5 GB, 18 Images) |
| 12 | Compiler-Warnungen `de-bin` | **behoben** (11 → 0) |
| 13 | Handler mit stillem `ENOSYS` | offen |
| 14 | `show_date` ohne Wirkung | offen |
| 15 | `screenshot.sh` blockiert | **behoben** (`--once`, `--frames`, `--timeout`) |
| 16 | `unsafe` ohne `SAFETY` | offen |
| 17 | Mega-Dateien (`wm.rs`, kernel `process.rs`) | offen |
| 18 | Verschluckte Fehler (Unmount-`fsync`, `mkdir_all`) | **teilweise** (`mkdir`/`remove`/`rename` propagieren jetzt) |
| 19 | Vendored GB-TODOs | dokumentiert, offen |
| 20 | Hover ueber einem Surface-Fenster macht die Client-Flaeche einfarbig | **behoben** (Direct-Flags entscheiden vor dem Zeichnen; Belege `build/hover-before.png` vs. `hover-after.png`) |
| 21 | Timer-/Scheduler-Deadlines | **teilweise behoben** (`nanosleep` blockiert via `block_sleep`/`take_sleep_done`, One-Shot `min(10 ms, Deadline)`, `wake_expired` + `wfi`; offen/optional nur ASID-TLB 2B) |
| 22 | Doku-Drift nach dem Grafik-/Syscall-Umbau | **behoben** (DE/GRAPHICS/KERNEL/PROCS/VFS/BUILD/X86_64/AGENTS abgeglichen) |

Zusaetzlich behoben, ohne eigenen Audit-Punkt: `newfstatat`/`fstat`/`mkdirat` im Kernel fehlten (Dateimanager-Navigation, Verzeichnisse anlegen), Quantum-Yield korrumpierte Syscall-Rueckgaben (grosse Datei-Reads), zweite vCPU konnte Kernel-Zustand ueberschreiben (Park am Entry), Geisterfenster nach App-Absturz, `Key::CtrlR`-Match-Arme.

---

> **Hinweis:** Die Abschnitte P0–P2 sind der urspruengliche Befund (Vormittag).
> Erledigte Punkte sind in der Tabelle oben abgehakt; die Detailtexte bleiben
> als Begruendung stehen. Aktuell offen sind vor allem #13, #14, #16 und #17;
> bei #21 ist nur noch die optionale ASID-TLB-Optimierung (2B) offen.

## P0 — kaputt oder blockierend

### 1. Root-Workspace zeigt in Scratch-Verzeichnisse → jedes `cargo` im Repo-Root scheitert
`Cargo.toml:3`

```toml
members = ["build/tmp/jtest", "build/tmp/nstest", "build/tmp/ztest","crates/common"]
```

Beweis:

```
$ cargo metadata --no-deps
error: multiple workspace roots found in the same workspace:
  /home/adrian/Rust-OS/build/tmp/nstest
  /home/adrian/Rust-OS
```

`build/` ist in `.gitignore` — nach einem frischen Clone zeigen die `members` also auf nicht
existierende Pfade und der Workspace lädt gar nicht. Deshalb arbeiten alle Skripte mit `cd crates/<crate>`
statt `-p`; `cargo test -p …` vom Root ist unmöglich. Die drei `build/tmp/*`-Crates sind
Experimentier-Reste (6,6 MB).

**Vorschlag:** `members = ["crates/common"]` (oder Workspace ganz auflösen), `build/tmp` löschen.

### 2. Ein Test ist dauerhaft rot und wird toleriert
`crates/syscalls/tests/misc.rs:353`

```
thread 'futex_wait_and_wake' panicked at tests/misc.rs:353:
assertion `left == right` failed
  left: Err(NoSys)
 right: Err(Again)
```

Der Mock (`MockProc`) implementiert `futex_wait` nicht und fällt auf die Trait-Default-Impl
(`NoSys`) zurück, der Test erwartet `Again` + einen Sleep. Wird beim Testlauf als „vorbestehend"
abgehakt, statt den Mock zu vervollständigen — dadurch ist die Suite nie grün und echte Regressionen
fallen nicht mehr auf.

**Vorschlag:** `futex_wait` im Mock implementieren (`Again` + `sleeps.push(ms)`), Test scharf machen.

### 3. Der `/tmp`-Fallback der Settings-App ist toter Code
`crates/apps/settings-framework/src/main.rs:49-58`

Die App legt `/tmp/rkos` an und schreibt danach `/tmp/rkos/settings.conf`. Live-Log bei **jedem**
Speichern:

```
settings: mkdir tmp=Err(())
settings: write /disk/rkos/settings.conf -> Ok(())
```

Ursache ist direkt daneben: die Default-Mounts werden mit verschluckten Fehlern angelegt —
`crates/vfs/src/lib.rs:1307-1309`:

```rust
let _ = vfs.mount_tmpfs_at("/tmp");
let _ = vfs.mount_tmpfs_at("/run");
let _ = vfs.mount_devfs_at("/dev");
```

Kein Log, kein Fehler, kein Test. Fällt ein Mount aus, merkt es niemand — bis eine App auf `/tmp`
schreiben will.

**Vorschlag:** Mount-Fehler loggen (oder beim Boot hart fehlschlagen), dann entscheiden, ob der
`/tmp`-Fallback überhaupt gebraucht wird.

---

## P1 — funktioniert, aber über einen Workaround

### 4. `.cache-flush`: 128 KiB Nullen auf die Datenplatte, um einen Flush zu erzwingen
`crates/app-framework/src/vfs.rs:169` (aufgerufen aus `crates/apps/settings-framework/src/main.rs:56,73`)

```rust
let scratch = "/disk/rkos/.cache-flush";
let zeros = alloc::vec![0u8; 256 * 512];
if sys::write_file(scratch, &zeros).is_ok() {
    let _ = sys::remove(scratch);
}
```

Der FAT-Treiber hält einen 128-KiB-Write-back-Cache; die App schreibt Müll, damit der Cache
überläuft und die eigentlichen Daten mit rausgehen. Bleibt das `remove` hängen, liegt eine
128-KiB-Müll-Datei auf `/disk`. Zusätzlich liest die Funktion vorher bis zu 128 KiB aus
`/disk/wallpapers`, um den Cache unter Druck zu setzen.

### 5. `fsync(2)` fehlt, obwohl alle Schichten darunter fertig sind
- FAT-Modul: `crates/modules/fat32/src/fat.rs:1332` → `fsync(ino)` flusht den Cache ✅
- VFS: `crates/vfs/src/lib.rs:590` (`OpenFile::fsync`) und `:1983` (`Vfs::fsync(fd)`) ✅
- `FileTable`-Trait (`crates/linux-abi/src/traits.rs:65`) und Syscall-Tabelle
  (`crates/syscalls/src/dispatch.rs`) kennen `fsync` **nicht** → `ENOSYS`.

Deshalb existiert Punkt 4. Der Flush gehört in Kernel/Modul (Close bzw. `fsync`), nicht in die App.

**Vorschlag:** `fsync`/`fdatasync` im `FileTable`-Trait + Dispatch registrieren, `close()`
flusht die Datei, `flush_pending_writes()` ersatzlos löschen.

### 6. Fehlende `fsync`-Semantik wird nirgends dokumentiert
`docs/BUILD.md`, `docs/CONFIG.md` erwähnen weder den 128-KiB-Cache noch die fehlende
Persistenzgarantie. Wer `write()` gefolgt von Reboot testet, verliert Daten und sucht im falschen
Layer.

---

## P2 — Hygiene und Prozess

### 7. Doku driftet vom Code
| Ort | Behauptung | Realität |
|---|---|---|
| `crates/de-bin/src/lib.rs:10` | Fallback `/etc/rkos/settings.conf` | `/etc/rkos/settings.default.conf` |
| `crates/apps/settings/src/lib.rs:252` | Fallback `/etc/rkos/settings.conf` | dito |
| `docs/AGENTS.md` | Tabelle war unvollständig | 27 Sessions existierten; 13 fehlten (u. a. `doom-port`, `de-input`, `kernel-fallback`) — ergänzt; die neuen Sessions stehen ebenfalls in der Tabelle |

### 8. Pfadkonstanten dreimal hartkodiert
`rkos_config::DISK_PATH` (`crates/config/src/lib.rs:41`) existiert, wird aber umgangen:
`crates/apps/settings-framework/src/main.rs:51`, `crates/de-bin/src/sys.rs:101-106`,
`crates/app-framework/src/lib.rs:227`. Dazu drei verschiedene Präzedenzreihenfolgen
(App: `/disk`→`/tmp`; DE: `/disk`→`/tmp`→`/etc`; Settings-Lib: nochmal anders).

### 9. Release-Artefakte in `dist/` sind gemischt alt
`dist/rkos.utm.zip` und `rkos-qemu-mac.zip` (17:52) wurden aus einem ESP mit
`sha256=52615015…` gebaut; das aktuelle `dist/rkos-esp.img` ist `8fd4927…` (19:43).
Die Download-Seite (`/download/…`) liefert also Bundle und Image aus verschiedenen Ständen, ohne
Hinweis.

### 10. `.live/tests.json` ist handgepflegt und war veraltet
Enthielt `apps.rt: pending` (obwohl `crates/apps/rt` baut) und eine Image-SHA von vor drei Builds.
Nur `dashboard/server.py` liest die Datei; niemand schreibt sie. `scripts/verify-all.sh` erzeugt
stattdessen `build/verify/<ts>/summary.json` — zwei Wahrheiten, eine davon veraltet.

### 11. Build-Müll: 16 GB, davon 9,2 GB ESP-Images
```
16G  build/
152  build/*.img      (9,2 GB)
```
Jede Iteration hinterlässt ein 64-MiB-Image (`esp-de7.img` … `esp-fix4.img`, `esp-theme7.img` …).
Nicht versioniert (gut), aber jede Suche/`ls`/Backup läuft dagegen.

### 12. Toter Code, den der Compiler meldet
`de-bin`: **11 Warnungen**, u. a. `show_spawn_hint` nie benutzt, Feld `started` nie gelesen, Feld
`configure` nie gelesen, `HeapStorage.0` nie gelesen; `draw_splash` ignoriert seinen Parameter
(`crates/de-bin/src/process.rs:747` → `let _ = settings;`). Kernel: 2 Warnungen. Wird beim Bauen
einfach weggescrollt.

### 13. Handler, die still `ENOSYS` liefern
`crates/kernel/kernel/src/process_api.rs:865-877`: `KernelHandler::fork` und `::execve` geben
`NoSys` und schlucken ihre Argumente (`let _ = (flags, stack, tls);`). Das ist nur korrekt, solange
der Kernel-Pfad sie vorher abfängt — ein späterer Aufruf schlägt still fehl statt zu panicken.

### 14. Schalter ohne Wirkung: `show_date`
Die Settings-App speichert `show_date` als App-lokalen Key in `Settings::extra`
(`crates/apps/settings/src/config.rs:240-255`), der DE liest ihn nirgends. In der UI steht
„Datum an\*" — das Sternchen erklärt es, aber der Schalter tut nichts.

### 15. `scripts/screenshot.sh` läuft endlos
`while [ -S "$SOCK" ]; do … done` ohne `--once`/Timeout. Ein Aufruf aus einem Skript oder einer
Tool-Zeile blockiert, bis der Monitor-Socket verschwindet (in dieser Session einmal 30 s+).

---

## P3 — Härtung und Kosmetik

### 16. `unsafe` ohne Begründung im Kernel
`crates/kernel/kernel/src/`: 41 Vorkommen von `unsafe`, 17 `// SAFETY:`-Kommentare. Der Rest ist
unbegründetes `unsafe` in einem Kernel, der genau davon lebt, dass es begründet ist.

### 17. Mega-Dateien
`crates/de/src/wm.rs` = 3967 Zeilen, `crates/kernel/kernel/src/process.rs` = 2191 Zeilen.
Beide mischen Struktur, Layout, Rendering, Syscall-Pfade und Sonderfälle.

### 18. Verschluckte Fehler an heiklen Stellen
`crates/vfs/src/lib.rs:1434` (`let _ = entry.fs.fsync(...)` beim Unmount), `:1553`/`:1570`
(`let _ = mkdir_all(...)`). Ein fehlgeschlagenes `fsync` beim Aushängen ist genau der Fall, den
man sehen will.

### 19. Vendored GB-Core: 21 TODO/FIXME
`crates/gb/src/core/**` (mizu-core-Port). Nicht unsere Baustelle, aber im Baum und damit bei jeder
Suche nach „TODO" mit dabei — gehört in `THIRD_PARTY.md` als bekannte Altlast markiert.

---

## Nachtrag 2026-12-03: Hover + Timer

### 20. Hover über einem Surface-Fenster macht die Client-Fläche einfarbig (P1, behoben)

Bis 21:41 verschwanden beim Hover über einem Surface-Fenster (Terminal,
GameBoy, Doom) die Client-Pixel; die Fläche wurde lila. **Ursache:**
`draw_window` übersprang die Backbuffer-Komposition, sobald der Direct-Pfad
nur *erlaubt* war; ob er wirklich greift, entschied erst später
`pick_direct_surface`. Bei Ablehnung (Zeiger über dem Fenster) blieb die
Client-Fläche stale und wurde als Akzentfarbe präsentiert. **Fix:**
`direct_eligible` entscheidet jetzt vor dem Zeichnen; nur dann wird die
Komposition übersprungen, sonst malt die App normal (`crates/de/src/wm.rs`,
Stand 21:41). Belege: `build/hover-before.png` (alt) vs. `build/hover.png`,
`build/hover-after.png`, `build/hover-gb.png` und
`build/integration/b4-mac-03-hover-terminal.png`. **Behoben.**

### 21. Timer-/Scheduler-Deadlines (P2, teilweise behoben)

Der 100-Hz-Timer dient weiterhin Heartbeat/Watchdog, aber `nanosleep` blockiert
jetzt echt: `block_sleep` speichert die Deadline, `wake_expired` weckt den
Prozess, `take_sleep_done` lässt den wiederholten Syscall sofort zurückkehren.
Der Timer wird one-shot auf `min(10 ms, Deadline)` programmiert
(`crates/arch/src/timer.rs`), der Idle-Pfad nutzt `wfi`
(`process.rs`/`process_api.rs`). Es gibt weiterhin keine Preemption und kein
Timer-Quantum. Die ASID-TLB-Optimierung (2B) ist offen, aber **optional**: Die
Baseline zeigt, dass `vmalle1is` nicht der Flaschenhals ist.

## Was positiv auffällt (damit die Liste einordbar bleibt)

- `scripts/check-layering.sh` → **LAYERING: OK**; die Kernel/Userland-Grenze wird tatsächlich geprüft.
- Pro Crate echte Host-Tests (de 133, de-bin 49, image 21, syscalls 24, …) statt nur QEMU-Screenshots.
- `no_alloc`-Test im DE erzwingt allokationsfreies Zeichnen (jetzt inkl. Wallpaper).
- Surface-Protokoll, RKPK-Paket und FAT-Modul sind klein und kommentiert; Fehlercodes statt Panics.
