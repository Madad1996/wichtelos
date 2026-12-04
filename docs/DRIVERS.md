# Treiber

Alle Treiber liegen in `crates/kernel/kernel/src/drivers/` (Ziel: eigenes Crate
`rkos-drivers`, siehe [COMPONENTS.md](COMPONENTS.md)). MMIO-Adressen sind QEMU-virt-
spezifisch und in `arch/mmu.rs::DEVICE_REGIONS` als Device-Sections gemappt.

## PL011 UART

- Basis `0x0900_0000`, 24 MHz Referenz, 115200 8N1.
- Register: `DR`, `FR`, `IBRD`, `FBRD`, `LCR_H`, `CR`, `ICR`.
- `Uart::init()` setzt FIFO, Baudrate und TX/RX; `putc` pollt `FR.TXFF`.
- Wird **immer** initialisiert, auch wenn ein Framebuffer existiert: UART ist der
  Notausgang (Logs, Panic, Testharness).
- `kprint!`/`kprintln!` schreiben ausschließlich dorthin.

## Generic Timer (ARMv8)

- `CNTFRQ_EL0` = Frequenz (QEMU: 62,5 MHz), `CNTPCT_EL0` = Zähler.
- `timer::now_ms()` = `CNTPCT * 1000 / CNTFRQ`, `sleep_ms()` pollt den Zähler.
- Der 100-Hz-IRQ nutzt per Default den **virtual timer** (`CNTV_TVAL_EL0`/
  `CNTV_CTL_EL0`, GIC **PPI 27**): Apple HVF/Apple Virtualization verbietet
  `CNTP_*` auf EL1 (unknown-reason exception), KVM/HVF und Linux machen es
  genauso. Auf QEMU-TCG/Bare-Metal ist `CNTVOFF_EL2 = 0`, also identisch.
- Opt-in `--features timer-physical` schaltet auf `CNTP_*`/PPI 30.
- Im Kernel ist der Timer die Zeitbasis für Uptime, `fetch`, Taskbar-Uhr,
  Audio-Takt und Eingabe-Timeouts.

## PL031 RTC

- QEMU `virt`: `0x0901_0000` (2 KiB Device-Fenster im 0x0900_0000-Block).
- [`Pl031`](../crates/drivers/src/pl031.rs): `init()` prüft PeriphID0
  (`0xfe0` = `0x31`) **und** CellID0 (`0xff0` = `0x0d`), aktiviert `CR.RTCEN`
  und liest `DR` (Sekunden seit 1970). `set_epoch()` schreibt `LR` und liest
  zurueck. Ohne passende ID: `None`, kein Panic.
- `clock::init()` (Kernel) merkt sich RTC-Epoch + `CNTPCT`-Basis;
  `now_epoch()`/`uptime_ms()`/`local_time()`/`format_hm()`/`date_info()`.
  Log: `clock: PL031 @0x9010000, epoch=...` bzw. `clock: keine RTC, nur Uptime`.
- `ShellContext::now` zeigt auf `clock::date_info`, damit `date` echte Zeit liefert;
  `uptime` nutzt weiter den Timer.

## ramfb (QEMU-Framebuffer)

- QEMU-Gerät `-device ramfb`, Konfiguration über **fw_cfg** (`etc/ramfb`).
- MMIO `0x0902_0000`; der Schreibpfad läuft ausschließlich per **DMA**
  (Register `0x10`), QEMU hat die Selector/Data-Schreibpfade entfernt.
- Konfiguration ist **big endian**: `{ addr: u64, fourcc: u32, flags: u32,
  width: u32, height: u32, stride: u32 }`, `fourcc = XR24` (XRGB8888).
- Framebuffer liegt in einem 8 MiB großen, 4 KiB-aligned `.bss`-Bereich
  (max. **1920x1080**); die physische (= virtuelle, identity-gemappte) Adresse
  wird an QEMU übergeben.
- Nach dem Zeichnen `ramfb::flush(&fb)` (Cache-Clean über `dc civac`), sonst sieht QEMU
  veraltete Pixel.
- **NEON**: LLVM erzeugt im optimierten Code NEON-Instruktionen; `ramfb::init` setzt
  daher `CPACR_EL1.FPEN = 3`, sonst trap't die erste Vektorinstruktion (EC=0x07).

### Laufzeit-Modi

`ramfb` kann die Auflösung im Betrieb wechseln: `ramfb::set_mode(w, h)` schreibt
`etc/ramfb` mit derselben Pufferadresse und neuem `stride = width * 4`; QEMU
ersetzt die Scanout-Oberfläche. Der Kernel baut danach seine
`Framebuffer`-View neu und ruft `fbcache::flush`/`flush` auf. Kuratierte Modi:

| Mode | Notiz |
|---|---|
| 800x600 | klein, 4:3 |
| 1024x768 | Boot-Default |
| 1280x720 | 16:9 |
| 1280x800 | 16:10 |
| 1920x1080 | größter Modus (8 MiB Backing Store) |

`ramfb::modes()` liefert die Liste, `current_mode()` den aktiven Modus,
`set_mode` gibt bei ungültiger Geometrie/fehlendem ramfb einen
`RamfbError::{InvalidMode, Unsupported, FwCfg, Readback}` zurück.
Der Settings-Dialog schreibt `display_width`/`display_height`; der Kernel
wendet sie beim Boot und beim Live-Reload an. **GOP bleibt fest/read-only**
(`display: GOP 800x600 (fest)`), `set_mode` ist dort `Unsupported`; eine
echte virtio-gpu-2D-Anbindung über PCIe ist eine spätere Ausbaustufe.

## virtio-mmio

- Fenster `0x0A00_0000`, Geräte im 0x200-Abstand; QEMU 11 legt Geräte von Slot 31
  abwärts an. Scan über alle 32 Slots (`Magic = 0x74726976`, `Version`, `DeviceID`).
- **Legacy v1 und Modern v2**: Legacy über `QueuePFN`/`QueueAlign`, Modern über
  `QueueDesc/Avail/Used`-Adressen, `FEATURES_OK` und `VIRTIO_F_VERSION_1`.
- **Mehrere Queues pro Gerät**: `find_with_queues(id, &[0, 2])` richtet alle
  gewünschten Queues vor `DRIVER_OK` ein (virtio-snd: Control 0 + Tx 2).
  `queue_add_chain_on(q, ...)` / `queue_used_pop_chain_on(q)` bedienen sie.
- **Modern-Register**: Queue Desc `0x080`, Avail `0x090`, Used `0x0a0`
  (Legacy richtet die Queue über `QueuePFN` ein).
- Bis zu `MAX_RINGS = 8` Ringe (je 8 KiB, page-aligned, identity-mapped,
  zusammen 64 KiB `.bss`) können gleichzeitig aktiv sein. Belegt: Tastatur 1,
  Tablet 1, virtio-blk 1, virtio-net RX+TX 2, virtio-snd 2.
- Vor dem Doorbell Cache-Clean (`dc civac`), vor dem Lesen der Used-Ringe
  `dc ivac`.

## virtio-input (Tastatur)

- `DeviceID 18`, Event-Queue (Queue 0) mit mehreren 8-Byte-Event-Buffern
  (`type: u16, code: u16, value: u32`).
- `EV_KEY (1)`: `value 1 = down`, `value 0 = up`; `EV_SYN (0)` ignorieren.
- Linux-Keycodes werden auf `rkos_terminal::Key` gemappt (US-Layout, Shift berücksichtigt).
- Feste Tabelle (`special_key`), Linux `input-event-codes.h`:

| Code | Linux-Name | `Key` |
|---|---|---|
| 1 | `KEY_ESC` | `Escape` |
| 14 / 15 / 28 | Backspace / Tab / Enter | `Backspace` / `Tab` / `Enter` |
| 57 | `KEY_SPACE` | `Char(' ')` |
| 102 | `KEY_HOME` | `Home` |
| 103 | `KEY_UP` | `Up` |
| **104** | **`KEY_PAGEUP`** | **`PageUp`** |
| 105 / 106 | `KEY_LEFT` / `KEY_RIGHT` | `Left` / `Right` |
| 107 | `KEY_END` | `End` |
| 108 | `KEY_DOWN` | `Down` |
| **109** | **`KEY_PAGEDOWN`** | **`PageDown`** |
| 111 | `KEY_DELETE` | `Delete` |
| 59..68, 87, 88 | `KEY_F1`..`F12` | `F(1)`..`F(12)` |

  Alles andere geht durch die Zeichen-Tabelle; unbekannte Codes bleiben
  `Key::Unknown` (der DE nutzt `Unknown` als F1-Sentinel, deshalb duerfen
  PageUp/PageDown nicht dort landen). Verifikation:
  `sendkey pgup`/`pgdn` im QEMU-Monitor -> Serilog
  `input: kbd code=104 ... key=PageUp` / `code=109 ... key=PageDown`.
- Polling statt Interrupt (GIC folgt in Phase 3/4).

## virtio-input (Maus/Tablet)

- QEMU `-device virtio-tablet-device` ist eine **zweite** virtio-input-Instanz
  (DeviceID 18). Der Transport vergibt pro Gerät/Queue einen eigenen statischen
  Ring (`MAX_RINGS = 8`); Tastatur und Tablet belegen je Queue 0.
- Auswahl über den Config-Namen (`VIRTIO_INPUT_CFG_ID_NAME`): Tastatur enthält
  "Keyboard", Tablet enthält "Tablet".
- Events: `EV_ABS` (ABS_X/ABS_Y, Bereich aus `VIRTIO_INPUT_CFG_ABS_INFO`, Fallback
  0..32767), `EV_REL` (REL_X/REL_Y/REL_WHEEL), `EV_KEY` (BTN_LEFT/RIGHT/MIDDLE),
  `EV_SYN` schließt einen Frame ab.
- Mapping: `px = round((value - min) * screen / (max - min))`, Clamp auf
  `0..screen-1`. QEMU/VNC kodiert `x * 32767 / width` mit Integer-Floor, daher
  rundet die Rueckrechnung (sonst landet 100 bei 99).
- **Genau eine Skalierung:** der Treiber liefert Pixel; die `/dev/input0`-Move-
  Records enthalten diese Pixel (Bit0 = absolut). `de-bin`/der DE skalieren
  absolute Werte **nicht** erneut.
- **ABS-Geraete nutzen nur ABS:** `VirtioMouse::init` bindet ausschliesslich
  den Tablet (Name); er hat immer absolute Achsen (`abs_configured`, auch bei
  fehlender absinfo mit Fallback 0..32767). `REL_X`/`REL_Y` werden ignoriert
  (Wheel bleibt) und `rel` wird bei jedem ABS-Event auf 0 gesetzt. ABS und REL
  koennen sich so nie addieren.
- Debug (max. 1x/250 ms): `input: abs raw=(rx,ry) range=(x0..x1,y0..y1)
  screen=(w,h) -> px=(x,y)`; dazu `input: mouse move x=.. y=..` und Button-Zeilen.
- `VirtioMouse::init(w, h)`, `poll() -> Option<PointerEvent>`, `position()`,
  `buttons()`, `set_screen_size()`, `events_seen()`.
- Wichtig für RFB-Clients: ohne `SetEncodings` behandelt QEMU Pointer-Events als
  **relativ**; das virtio-tablet versteht nur absolute Events. noVNC sendet
  `SetEncodings`, der Browser-Pfad funktioniert daher.
- **Kalibrierung:** der Dashboard-Viewer nutzt `scaleViewport=true`; Browser-
  Koordinaten werden dabei auf die Gastaufloesung skaliert (ein Klick bei
  Browser-(500,400) landet z. B. bei Gast-(913,682)). Fuer 1:1-Tests einen
  direkten RFB-Client (`scripts/vnc-mouse.py`) verwenden oder
  `scaleViewport=false`. `scripts/mouse-abs-test.sh` prueft die exakte
  Pixelabbildung ohne Browser-Skalierung.

## HID (Boot-Protocol)

- Crate `rkos-hid` (`crates/hid`): hardwareunabhaengig, `no_std`, keine
  MMIO/PCI-Abhaengigkeit, host-testbar (`cargo test` in `crates/hid`).
- Transport (xHCI) liefert nur die Report-Bytes; das Parsen und die
  Uebersetzung in [`Key`]/`PointerEvent` passiert hier.
- **Boot-Protocol, Stufe 1:** Keyboard 8 Byte (`modifiers`, reserviert,
  `key[6]`), Tablet 6-7 Byte (`buttons`, X/Y LE `0..=32767`, optional Wheel),
  Maus 3-4 Byte (`buttons`, dx, dy, optional Wheel). Keine
  Report-Descriptor-Auswertung, keine Report-IDs, kein NKRO.

| HID-Usage (Page 0x07) | `Key` |
|---|---|
| `0x04..=0x1D` | `Char('a'..'z')`, mit Shift Grossbuchstaben |
| `0x1E..=0x27` | `1..0`, mit Shift `!@#$%^&*()` |
| `0x28..=0x2C` | Enter, Escape, Backspace, Tab, Space |
| `0x2D..=0x38` | Sonderzeichen im US-Layout, Shift liefert das obere Zeichen |
| `0x3A..=0x45` | `F(1)..F(12)` |
| `0x4A..=0x4E` | Home, PageUp, Delete, End, PageDown |
| `0x4F..=0x52` | Right, Left, Down, Up |
| `0xE0..=0xE7` | Modifier (nur im Modifier-Byte; im Key-Array ignoriert) |
| andere | ignoriert (Caps/Num Lock, Keypad, Insert, Non-US/Umlaute) |

- Modifier-Konvention wie `virtio_input`: Shift waehlt das obere Zeichen,
  Ctrl erzeugt `Interrupt` (C), `CtrlD` (D), `CtrlL` (L), sonst `Unknown`;
  Alt/GUI werden in [`Modifiers`] gefuehrt, haben aber keine `Key`-Variante.
- Tasten werden gegen den vorherigen Report **diffed** (kein Auto-Repeat);
  Releases verwenden den beim Press erzeugten `Key` (Shift-Aenderung zwischen
  Press und Release aendert das Zeichen nicht). `0x01` im Key-Array ist
  Rollover und loest alle getrackten Releases aus.
- Tablet/Maus skalieren wie das virtio-tablet: `screen = w * value / 32767`,
  Clamp auf `0..w-1`; Pointer-Events sind `Move`/`Button`/`Wheel`.
- Integration: `InputSource::{Keyboard,Tablet,Mouse}` mit
  `feed_report(&[u8]) -> Events` (fixe Kapazitaet, keine Allokation) und
  `feed_report_with(report, callback)`. Die Kernel-Anbindung an den
  xHCI-Interrupt-Pfad folgt, sobald die `Xhci::poll_interrupt()`-API steht;
  bis dahin keine Aenderungen in `crates/kernel`.
- **`/dev/input0`:** `rkos_hid::wire` kodiert die Events als feste 8-Byte-
  Records (Little Endian, Quelle in `flags` Bits 4-5). Format und Key-Codes
  stehen in [INTERFACES.md](INTERFACES.md) Abschnitt 4b; der Kernel schreibt
  die Bytes, der DE-Prozess liest sie. `rkos-hid` bleibt frei von Kernel-,
  MMIO- und Framebuffer-Typen (nur `rkos-terminal::Key` als gemeinsamer
  Vertrag).

## virtio-net

- `DeviceID 1`, zwei Queues: **RX 0** und **TX 1**, beide vor `DRIVER_OK`
  eingerichtet (`find_with_queues_and_features(1, &[0, 1], ...)`).
- Jeder Puffer beginnt mit `virtio_net_hdr`: **10 Bytes** auf Legacy-v1,
  **12 Bytes** auf Modern-v2 (zusaetzlich `num_buffers`). Offloads werden nicht
  verhandelt; Frames mit GSO/Checksum-Flags werden verworfen.
- MAC aus dem Config-Space (6 Bytes ab Offset 0), Link-Status aus Offset 6
  (`VIRTIO_NET_F_STATUS`). Negotiiert werden `VIRTIO_NET_F_MAC` (5) und
  `VIRTIO_NET_F_STATUS` (16), jeweils nur als vom Gerät angebotene Teilmenge.
- RX: 8 Puffer vorab gepostet; `receive()` liefert einen Frame **ohne** Header
  als Borrow und postet den Puffer erst beim naechsten Aufruf wieder (kein
  Kopieren, keine Allokation).
- TX: 8 statische Puffer, asynchron; `transmit()` kopiert Header+Frame,
  `tx_pending()` zaehlt die noch beim Geraet liegenden Puffer, `poll_tx()`
  raeumt Abschluesse ohne neuen Frame ab.
- API: `VirtioNet::init()`, `mac()`, `link_up()`, `receive()`,
  `transmit(frame) -> Result<(), NetError>`, `tx_pending()`.
- Selbsttest (`--features net-selftest`, `scripts/net-selftest.sh`): MAC lesen,
  Broadcast-ARP fuer 10.0.2.2 senden, bis zu 2 s auf die Antwort warten. Beleg
  (QEMU user-net, Legacy und Modern):
  `virtio-net: mac 52:54:00:12:34:56, ARP reply von 10.0.2.2`.

## virtio-snd + Audio

- `DeviceID 25`; Queues **Control (0)** und **Tx (2)** werden über
  `VirtioMmio::find_with_queues` eingerichtet. Event/Rx bleiben unbenutzt.
- Control: `PCM_INFO` (erster Output-Stream), `SET_PARAMS` (48 kHz, 2 Kanäle,
  S16, 1024-Frame-Period / 4096 B, Buffer 8192 B), `PREPARE`, `START`;
  `STOP`/`RELEASE` über `VirtioSnd::stop()`.
- Tx-Kette: `virtio_snd_pcm_xfer { stream_id }` (4 B) + S16-Daten +
  `virtio_snd_pcm_status { status, latency_bytes }` (8 B). Maximal zwei
  Perioden (2 × 20 ms) in Flight; `write_frames` skaliert die Software-Lautstärke
  und liefert `Ok(0)` bei vollem Ring (Underrun-Zähler).
- QEMU-Test: `-audiodev wav,id=snd,path=... -device
  virtio-sound-device,audiodev=snd,streams=1`; WAV-Capture ohne Host-Soundkarte.
- `rkos-audio` (Host-Tests): 4 Stimmen, Sine/Square/Triangle, ADSR; Sounds
  `Boot/Click/Error/Notify/Ok`; `mix_into(&mut [i16])` (48 kHz stereo, Clamp).
- Kernel `sound.rs`: der 100-Hz-Timer liefert den 10-ms-Takt; der DE-Loop mischt
  und pusht (kein blockierendes MMIO im IRQ). Boot-Chime nach ~300 ms, Klick bei
  Maus-Klick/Ctrl+D, Error-Beep bei App-Ladefehlern.
- **Browser-VM**: `dashboard/vm.py` startet **kein** Audio-Device; `sound::init`
  loggt einmal `sound: kein virtio-snd, stumm`, alle Sounds sind No-Ops.

## PCIe + xHCI (USB Stufe 1)

- QEMU 11 `virt` legt die PCIe-ECAM bei **`0x4010_0000_00`** ab (256-GiB-Fenster;
  `info mtree`: `pcie-ecam`), nicht bei `0x3F00_0000`. Die MMU mappt beide
  2-MiB-Fenster als Device; der Scan probiert zuerst die echte QEMU-Basis, dann
  die Legacy-Basis.
- PCIe-MMIO-Fenster `0x1000_0000..0x1020_0000` (2 MiB gemappt); BARs werden bei
  Bedarf (Direktboot ohne UEFI) in dieses Fenster programmiert.
- Neu `crates/pci` (`rkos-pci`, no_std): ECAM-Scan Busse 0..1, Vendor/Device/
  Class/Header, BAR0..5 inkl. 64-Bit, BAR-Groessenprobe (All-Ones), BAR-Zuweisung,
  `enable_memory`/`enable_bus_master`, xHCI-Match (1b36:000d, NEC 1033,
  Class 0C/03/30). 3 Host-Tests.
- `usb.rs` (`--features usb-selftest`): BAR0-Zuweisung, Memory/Bus-Master,
  Capability-Log. QEMU-Beleg:
```
pci: 3 Geraete auf ECAM 0x4010000000 (Busse 0..2)
pci: xHCI BAR0 unassigned, size=0x4000 -> 0x10000000
pci: qemu-xhci 00:02.0 bar0=0x10000000 irq=0
usb: xhci hciversion=0x100 caplen=64 ports=8 slots=64 hcsparams2=0xf
```
- Test: `scripts/usb-test.sh` (QEMU `-device qemu-xhci -device usb-kbd -device usb-tablet`),
  PASS. **Stufe 2–4** (Command/Event-Ring, Address Device, HID-Input, UTM) offen.
- Folgepunkt: virtio-pci-Transport (BAR0 Common Config/Notify/ISR), damit
  `virtio-snd-pci`/`virtio-input-pci` unter UTM/Apple-VZ funktionieren.

## Compositing & Maus

Das Compositing liegt im DE (`rkos-de` + `rkos-compositor`): `Desktop` hält
einen lazy 3 MiB großen Backbuffer und `Desktop::render_present` kopiert nur die
geänderten Zeilen-Spans in den Frontbuffer; `fbcache::flush`/`flush_range`
reinigt danach nur das Dirty-Rechteck. Präsentiert wird max. alle 16 ms
(60 Hz), Pointer-Events dazwischen bündeln sich zu einem Frame.
Direkte Präsentation ist nur der Fallback: bei `Bgr32`-GOP-Oberflächen
(`de: direct presentation (Bgr32)`) und wenn der Backbuffer nicht in den Heap
passt, rendert das DE ohne Compositor direkt in den Frontbuffer. Der Kernel
kennt den Compositor nicht; er ruft nur `render_present` und flusht.

Der Kernel loggt alle 5 s `desktop: fps=<n> present_kb=<k>` (gemittelt pro
Present). Gemessen mit `scripts/flicker-test.sh` (20 RFB-Positionen) und
`scripts/qemu-mouse-test.sh` (24 Positionen, 1024x768, ohne Klicks):

| Szene | fps | present_kb |
|---|---|---|
| Vollbild-Referenz (1024x768x4) | — | **3072** |
| Leerlauf (nur Taskbar-Uhr) | 1 | 0 |
| **reine Mausbewegung (20 RFB-Positionen)** | **1–2** | **1** (~0,9 KiB pro Present) |

`present_kb=1` ist die Aufrundung von ~0,9 KiB pro Present; das ist **über
Faktor 3000 unter einem Vollbild** (3072 KiB). Auf das 5-s-Fenster gerechnet
(fps=2) werden so weniger als 10 KiB kopiert, gegenüber 3072 KiB für einen
einzigen Vollbild-Present. Der Screenshot-Diff pro Mausbewegung liegt bei
246 Pixeln (0,031 %); kein Schritt überschreitet 1 %, das Maximum bleibt unter
0,1 % (`scripts/flicker-test.sh`). Die fps-Zahl ist ohne KVM von der vollen
DE-Render-Zeit in den Backbuffer begrenzt (TCG), nicht von der Präsentation.

## Geplant

| Gerät | Zweck | Status |
|---|---|---|
| virtio-gpu | beschleunigte Grafik (Alternative zu ramfb) | optional |

## MMIO-Fenster (QEMU virt)

| Basis | Gerät | Mapping |
|---|---|---|
| `0x0800_0000` | GIC Distributor | Device-nGnRnE |
| `0x0801_0000` | GIC CPU-Interface | Device-nGnRnE |
| `0x0900_0000` | PL011 UART | Device-nGnRnE |
| `0x0901_0000` | PL031 RTC | Device-nGnRnE |
| `0x0902_0000` | fw_cfg (ramfb) | Device-nGnRnE |
| `0x0A00_0000` | virtio-mmio (32 Slots) | Device-nGnRnE |
| `0x1000_0000` | PCIe MMIO | Device-nGnRnE |
| `0x3F00_0000` | PCIe ECAM | Device-nGnRnE |
