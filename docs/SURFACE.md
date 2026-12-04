# rkos Surface-Protokoll (Mini-Compositor)

Status: **verbindlich ab Phase C** (siehe `docs/STRUCTURE.md`).
Ziel: Apps zeichnen in eigene Shared-Memory-Puffer; der **Desktop-Prozess**
(`de.elf`) komponiert sie in den Framebuffer (`/dev/fb0`) und verteilt Eingaben.
Kein Wayland, kein X11 – ein bewusst kleines Protokoll.

## 1. Rollen

```
de.elf (Compositor, /system/start-Kind)
   ├── besitzt /dev/fb0 (mmap) und komponiert alle Surfaces
   ├── hört auf /run/de.sock (AF_UNIX, SOCK_SEQPACKET)
   └── schickt Eingabe-/Fokus-/Configure-Events an die Clients

App-Prozess
   ├── verbindet sich zu /run/de.sock
   ├── legt Shared-Memory-Puffer an (memfd + mmap)
   ├── erzeugt Surface, attached Puffer, schickt Damage + Commit
   └── liest Events (Tastatur, Pointer, Fokus, Resize, Close)
```

Der **Kernel** kennt nur Ressourcen: `memfd_create`, `mmap`, `socketpair`,
`SCM_RIGHTS` (fd-Weitergabe), `poll`. **Keine** Surface-/Fensterlogik.

## 2. Verbindung

- `socket(AF_UNIX, SOCK_SEQPACKET, 0)` + `connect("/run/de.sock")`
- Nach dem Connect: `HELLO {proto_version: 1, app_name}` → `WELCOME {screen_w, screen_h, format}`

## 3. Nachrichten

Jede Nachricht: **8-Byte-Kopf** (Little Endian) + Payload.

```
u16 type; u16 flags; u32 len;   // len = Payload-Bytes
```

### Client → Compositor

| Typ | Payload | Bedeutung |
|---|---|---|
| `0x01 HELLO` | `u16 version, u16 name_len, name[]` | Protokollversion + App-Name |
| `0x10 CREATE_SURFACE` | `u32 id, u32 w, u32 h, u32 format` | Surface anlegen (Format: 0=XRGB8888) |
| `0x11 ATTACH` | `u32 id, i32 fd (SCM_RIGHTS), u32 offset, u32 stride` | Shm-Puffer anhängen |
| `0x12 DAMAGE` | `u32 id, i32 x, y, w, h` | geänderter Bereich |
| `0x13 COMMIT` | `u32 id` | Puffer ist fertig, bitte komponieren |
| `0x14 DESTROY` | `u32 id` | Surface freigeben |
| `0x15 SET_TITLE` | `u32 id, u16 len, title[]` | Fenstertitel |
| `0x16 REQUEST_CONFIGURE` | `u32 id, u32 w, u32 h` | App möchte Größe ändern |

### Compositor → Client

| Typ | Payload | Bedeutung |
|---|---|---|
| `0x80 WELCOME` | `u32 screen_w, screen_h, format` | Bildschirmgröße/Format |
| `0x81 CONFIGURE` | `u32 id, u32 w, u32 h` | neue Clientgröße (nach Resize/Maximize) |
| `0x82 FOCUS` | `u32 id, u8 focused` | Fokus an/aus (Tastatur!) |
| `0x83 KEY` | `u32 id, u16 code, u8 pressed, u8 mods` | Taste |
| `0x84 POINTER` | `u32 id, i32 x, y, u32 buttons, u8 kind` | Move/Enter/Leave/Button/Wheel |
| `0x85 CLOSE` | `u32 id` | Fenster soll geschlossen werden |
| `0x86 FRAME_DONE` | `u32 id` | Commit verarbeitet (Backpressure) |

## 4. Regeln

1. **Nur der Compositor schreibt in `/dev/fb0`.** Apps schreiben ausschließlich in
   ihre eigenen Shm-Puffer.
2. **Doppelpufferung pro Surface:** mindestens zwei Puffer; `COMMIT` tauscht.
   Der Compositor liest immer den zuletzt committeten Puffer.
3. **Damage ist Pflicht:** nur der gemeldete Bereich wird kopiert (Row-Diff im DE).
4. **Eingabe nur bei Fokus:** `KEY` geht an das fokussierte Surface; `POINTER`
   an das Surface unter dem Zeiger; `FOCUS` beim Wechsel.
5. **Resize:** Der Compositor entscheidet (Fensterrahmen), schickt `CONFIGURE`;
   die App legt neue Puffer an und committet.
6. **Fehler:** unbekannte Typen/IDs werden ignoriert (kein Verbindungsabbruch);
   `EPIPE`/Verbindungsende → Surface aufräumen.
7. **Sicherheit:** Puffer werden per `SCM_RIGHTS` übergeben; der Compositor
   validiert `stride >= w*4` und `offset+stride*h <= Puffergröße`.

## 5. Syscalls, die der Kernel bereitstellen muss

| Syscall | Zweck |
|---|---|
| `memfd_create(name, flags)` | Shm-Puffer |
| `mmap`/`munmap` | Puffer + `/dev/fb0` im DE |
| `socket(AF_UNIX, SOCK_SEQPACKET)` / `socketpair` | IPC |
| `bind`/`listen`/`accept`/`connect` | `/run/de.sock` |
| `sendmsg`/`recvmsg` + `SCM_RIGHTS` | fds + Nachrichten |
| `poll`/`ppoll` | Event-Loop (nonblocking) |
| `clock_gettime` | Frame-Pacing |
| `read` auf `/dev/input0` (nur DE) | Roh-Eingabe vom Kernel |

## 6. Implementierungsstand (DE-Prozess)

- **Transport:** `crates/de-bin/src/socket.rs` – `socket(AF_UNIX,
  SOCK_SEQPACKET)`, `mkdirat("/run")`, `bind("/run/de.sock")`, `listen(8)`,
  nonblocking `accept4`, `recvmsg` inkl. `SCM_RIGHTS`-fd, `sendmsg`.
- **Prozess:** `SysIo` hält den Server und die Clients; `DeProcess::step` leert
  eingehende Nachrichten, gibt `HELLO` mit `WELCOME` zurueck, reicht
  `CREATE/ATTACH/DAMAGE/COMMIT/DESTROY/SET_TITLE/REQUEST_CONFIGURE` an den
  `SurfaceServer` weiter, mappt den ATTACH-fd per `mmap` in ein Pixel-Vec und
  sendet `FOCUS`/`CONFIGURE`/`KEY`/`FRAME_DONE`/`CLOSE` ueber den Client.
- **Offen:** Pointer-Weiterleitung an das Surface unter dem Cursor, Mehr-Client-
  Zuordnung (Client-ID == Surface-ID der ersten Verbindung) und der Live-Test,
  sobald `/run`/Pfadsockets im VFS bereitstehen.

## 7. Testplan

1. **Zwei-Prozess-Demo:** `surface-test` verbindet sich, erzeugt 200×120-Surface,
   malt ein Rechteck, committet; `de.elf` zeigt es an, schickt `FOCUS` + `KEY`.
2. **Damage:** nur geänderter Bereich → `present_kb` klein (Ziel < 16 KiB).
3. **Resize:** `CONFIGURE` → App puffert neu → Darstellung bleibt korrekt.
4. **Fehlerfälle:** ungültige `stride`, doppeltes `CREATE_SURFACE`, Verbindungsabbruch.
5. **Regression:** bestehende QEMU-Tests (Maus, Flicker, Apps) laufen weiter.
