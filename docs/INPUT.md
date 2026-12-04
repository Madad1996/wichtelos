# rkos Eingabe (Tastatur, Maus, USB-HID)

Status: **verbindlich**.

> **Umsetzungsstand (gegen den Code geprueft):** Der virtio-input-Pfad und
> `/dev/input0` (8-Byte-Records) sind aktiv. USB-HID ist **Stufe 1**: `crates/pci`
> + `usb.rs` erkennen den xHCI-Controller (`scripts/usb-test.sh` PASS); Command-/
> Event-Ring, Address Device und der HID-Interrupt-IN-Transport folgen erst in
> Stufe 2/3. Die QEMU-Geraete `usb-kbd`/`usb-tablet` sind im Test angehaengt,
> liefern aber noch keine Events.

## 1. Kette

```
virtio-keyboard / virtio-tablet  ──> Kernel-Treiber ──> /dev/input0
USB-HID (xHCI, usb-kbd/usb-tablet) ─┘   (Stufe 2/3 geplant)

/dev/input0 (8-Byte-Records, rkos_hid::wire)
   -> de.elf (einziger Leser)
   -> Fenster-Fokus / Surface-CLIENT-Events (KEY, POINTER)
```

## 2. Record-Format (`rkos_hid::wire`)

| Offset | Feld | Bedeutung |
|---|---|---|
| 0 | `kind` | 1 Key, 2 Move, 3 Button, 4 Wheel |
| 1 | `flags` | Bit0 pressed/absolut, Bits4-5 Quelle (1 virtio, 2 USB) |
| 2 | `code` | Key-Code / Button (u16 LE) |
| 4 | `value` | Nutzlast (u32 LE) |

- Key: `code` = Key-Code, `value` = Unicode bei `Char`
- Move: `value = x | (y << 16)`, **Pixel** (keine Rohwerte), Bit0 = absolut
- Button: `code` 0 links, Bit0 = pressed; `code` 1 rechts / 2 mitte sind im
  Format reserviert, der Stufe-1-Decoder akzeptiert nur links
- Wheel: `value` als `i8`-Delta

Beispiele:
```
A press (USB):      01 21 00 00 41 00 00 00
Move (1023,767):    02 11 00 00 FF 03 FF 02
Linksklick press:   03 11 00 00 00 00 00 00
```

## 3. Kernel

- `virtio_input.rs`: Keyboard (`key_transition`, Press **und** Release),
  `virtio_mouse.rs`: Tablet/Maus, Buttons, Wheel.
- **ABS/REL:** Wurde eine absolute Achsrange aus der Config gelesen
  (`abs_configured`), verarbeitet der Treiber **nur ABS**; `REL_X`/`REL_Y`
  werden ignoriert (Wheel bleibt) und `rel` wird bei jedem ABS-Event auf 0
  gesetzt. REL dient nur noch Geraeten ohne ABS-Range (virtio-mouse).
- **Genau eine Skalierung:** `px = round((value - min) * screen / (max - min))`,
  geclampt auf `0..screen-1`; QEMU/VNC kodiert mit Integer-Floor, daher rundet
  die Rueckrechnung. Der `/dev/input0`-Move-Record enthaelt bereits Pixel.
- Debug (max. 1x/250 ms): `input: abs raw=(rx,ry)
  range=(x0..x1,y0..y1) screen=(w,h) -> px=(x,y)`.
- `process.rs` (Linux-ABI ist inzwischen **immer** gelinkt, das Feature ist nur
  noch ein historischer Name): emittiert für `/dev/input0` Key/Move/Button/
  Wheel-Records, pollt Tastatur **und** Pointer (idle Keyboard blockiert Pointer
  nicht). Die Records werden als `usermode::InputEvent` (8 Byte) ausgeliefert.
- Gerät liefert `EAGAIN` wenn leer, `poll(POLLIN)`.

## 4. DE

- `de-bin/src/input.rs`: dekodiert `rkos_hid::wire` (8-Byte-Puffer über
  Read-Grenzen), **keine eigene Skalierung** (absolute Werte sind Pixel),
  unbekannte Records werden ignoriert.
- Pointer → `Desktop::pointer_move_to` (Drag/Resize), Buttons →
  `pointer_button`, Tasten → `handle_key`. Das Live-Log `de: pointer x=… y=…`
  zeigt die dekodierten Pixel.

## 5. USB/HID

- `crates/hid`: Boot-Keyboard, Absolut-Tablet, relative Maus; Mapping-Tabelle
  US-Layout, Rollover, F-Tasten, PgUp/PgDn; 31 Host-Tests.
- `crates/pci` + `kernel/src/usb.rs`: PCIe-ECAM-Scan (QEMU 11: `0x4010_0000_00`,
  Legacy `0x3F00_0000`), xHCI-Erkennung (`1b36:000d`, NEC, Class 0x0C/03/30),
  BAR0-Zuweisung/Capability-Log. **Noch nicht implementiert:** Command-/
  Event-Ring, NoOp/Enable Slot/Address Device, Get Descriptor, HID-Interrupt-IN.
  `scripts/usb-test.sh` prueft nur diese Stufe 1.

## 6. Tests

| Test | prüft |
|---|---|
| `crates/hid` | Wire-Codec, Mapping (31) |
| `crates/de-bin/tests/input.rs` | Decoder: absolute Moves bleiben exakt (100/500/1000 Pixel), relative Moves klemmen |
| `scripts/input-test.sh` | Move/Button/Key-Records im QEMU (`INPUT-TEST: PASS`); setzt einen baubaren `linux-abi`-Stand voraus |
| `scripts/usb-test.sh` | PCIe/xHCI-Erkennung + BAR/Capability-Log (Stufe 1) |
| `scripts/qemu-mouse-test.sh` | historisch: erwartet den entfernten In-Kernel-DE; fuer Input jetzt `mouse-abs-test.sh` + `crates/de-bin/tests/input.rs` |
| `scripts/mouse-abs-test.sh` | exakte Pixel: VNC (100,100)/(500,500)/(1000,700) → Records und Log 1:1 |
| Live-Log | `de: pointer x=… y=…` muss der VNC-Position entsprechen |

## 7. Kalibrierung (wichtig fuer Tests)

Der Treiber rechnet **einmal** von der Geraetrange auf Pixel:

```
px_x = clamp(round((raw_x - min_x) * screen_w / (max_x - min_x)), 0, screen_w - 1)
px_y = clamp(round((raw_y - min_y) * screen_h / (max_y - min_y)), 0, screen_h - 1)
```

`/dev/input0` transportiert diese Pixel; `de-bin` darf **nicht** erneut
skalieren. Typische Fallen:

- QEMU/VNC kodiert `x * 32767 / width` mit Integer-Floor; ohne Rundung landet
  `(100,100)` als `(99,99)`. Deshalb rundet `map_axis`.
- Ein VNC-Client **ohne** `SetEncodings` schickt relative Events; ein
  virtio-tablet hat nur ABS und bekommt dann gar nichts (kein Fehler, aber auch
  keine Bewegung).
- Der Dashboard-Viewer (`dashboard/static/vm.html`) nutzt
  `rfb.scaleViewport = true`: Browser-Koordinaten werden auf die Gastaufloesung
  umgerechnet. Ein Klick bei Browser-`(500,400)` kann daher im Gast bei
  `(913,682)` landen. Fuer 1:1-Kalibrierung einen direkten RFB-Client
  (`scripts/vnc-mouse.py`) verwenden oder `scaleViewport` auf `false` setzen.

`scripts/mouse-abs-test.sh` prueft die Kette ohne Browser-Skalierung:
VNC (100,100)/(500,500)/(1000,700) muessen als `input: mouse move x=… y=…` und
als Move-Record `100,100`/`500,500`/`1000,700` erscheinen.

## 8. Besitzer

Compass (`mouse-driver`) für virtio-Input/HID; Helios (`fbconsole`) für
xHCI/USB; Wright (`de-wm`) für den DE-Decoder.
