# rkos Logging (Kernel-Ring + `/dev/kmsg`)

Status: **verbindlich** für Kernel-Logs. Kein `journalctl`, kein
Linux-`syslog`-Daemon: der Kernel hält einen kleinen Ring, Userland liest ihn
über `/dev/kmsg`.

## 1. Ringpuffer (`crates/log`)

- **16 KiB statisch** (`256 × 64 Byte`), keine Allokation im Log-Pfad.
- Ein Slot: `seq: u32`, `ts_ms: u64`, `level: u8`, `subsystem: [u8;10]`,
  `len: u16`, `text` (max. 39 Byte, wird bei Bedarf gekürzt).
- Voller Ring überschreibt den **ältesten** Slot; `seq` läuft monoton weiter.
- Schreiben ist lock-frei im Normalfall (`try_lock`): ein IRQ-Log verliert
  höchstens seine Zeile, blockiert aber nie den Kernel.
- `logln!` = Level `info`, Subsystem `kernel`; `logln_level!(level, subsystem, …)`
  für strukturierte Zeilen. `log!` (ohne Newline) schreibt nur UART und
  erzeugt keinen Record.
- Zeitstempel: `install_clock(fn() -> u64)` (Kernel: `arch::timer::now_ms`).

## 2. `/dev/kmsg` (Textzeilen, read-only)

`read(fd, buf, n)` liefert **einen Record pro Aufruf** als ASCII-Zeile (ohne
NUL, mit abschliessendem `\n`):

```text
<epoch_ms> <level> <subsystem> <message>
1796318401123 info proc exec /system/start (pid 1)
```

- `epoch_ms`: Millisekunden seit Unix-Epoch (voller Wert; der Kernel-Ring
  speichert ihn, der Provider setzt ihn in die Zeile).
- `level`: `debug` | `info` | `warn` | `error` (numerische Syslog-Severities
  0..7 akzeptiert `rklog` ebenfalls).
- `subsystem`: ein Token ohne Leerzeichen (max. 10 Zeichen im Ring).
- `message`: Rest der Zeile, Leerzeichen erlaubt.

Semantik:

- **Cursor pro offener FD**: jeder `read` liefert den naechsten Record;
  ueberschriebene Records des Rings werden uebersprungen. `read` liefert
  `EAGAIN`, wenn der Cursor am Ende ist.
- `poll(POLLIN)` ist bereit, sobald ein Record hinter dem Cursor liegt;
  `rklog -f` blockiert dort.
- `ioctl(RKIO_LOG_CLEAR)`: Ring leeren (nur erlaubt, wenn die Policy es
  zulaesst; `rklog -c` meldet sonst `Ring leeren nicht erlaubt`).
- `ioctl(RKIO_LOG_WRITE)`: optionaler strukturierter Userland-Record
  (`level`, `subsystem`, Text) in denselben Ring.

> **Abstimmung Vulcan:** Der aktuell dokumentierte 8-Byte-Read-Header
> (`seq u32, ts_ms u16 low, level u8, len u8` + Text) enthaelt **weder das
> volle `ts_ms` noch das Subsystem** und reicht fuer `rklog` nicht. Der
> VFS-Provider muss die obige Textzeile mit vollem Zeitstempel und Subsystem
> liefern (der binaere Ring in `crates/log` bleibt unveraendert). Dieses
> Dokument ist der verbindliche Vertrag fuer die Userspace-Seite.

## 3. `rklog` (Userspace)

`crates/terminal/src/log.rs` implementiert `rklog` (`crates/terminal`-Shell),
Aliase `logs` und `dmesg`. Der Shell-Kontext bekommt dafuer
`ShellContext::kmsg: Option<&'static dyn Kmsg>`; `Kmsg` kapselt nur
`read_record`/`has_more`/`clear` (`read`/`poll`/`ioctl`), keine
Kernel-Interna.

```text
rklog                                     gesamter Ring, Klartext
rklog -n 50                               letzte 50 Records
rklog -f                                  follow (poll bis keine Daten)
rklog --since 12:00                      ab 12:00 Ortszeit (UTC-Offset der Shell)
rklog --boot                             nur aktueller Boot (now - uptime)
rklog -l warn                            Level warn/error
rklog -s proc -g exec                    Subsystem + Substring (case-insensitive)
rklog --json                             eine JSON-Zeile pro Record
rklog -c                                 Ring leeren (falls erlaubt)
rklog --save /disk/log/boot.log          anhaengen, Rotation bei 1 MiB
```

Klartextformat (Beispiel):

```text
2026-12-03 17:20:01.123 info  proc   exec /system/start (pid 1)
```

`--json`:

```json
{"ts":1796318401123,"time":"2026-12-03 17:20:01.123","level":"info","subsystem":"proc","msg":"exec /system/start (pid 1)"}
```

`--save PATH` haengt die formatierten Zeilen (mit `--json`: JSON-Zeilen) an
`PATH` an. Ueberschreitet die Datei dabei 1 MiB (`MAX_LOG_BYTES`), wird die
alte Datei vorher nach `PATH.1` rotiert (eine Generation).

## 4. Boot-Log

Userland-Politik: der erste Prozess bzw. ein Dienst kann den Ring einmalig
mit `rklog --save /disk/log/boot.log` sichern; der Kernel selbst schreibt
nichts auf die Platte. Ein `journalctl`-Daemon existiert bewusst nicht.

## 5. Tests

| Test | prueft |
|---|---|
| `crates/log` Host-Tests | 16-KiB-Groesse, Level/Subsystem/Text, Cursor, Overwrite, zu kleiner Puffer |
| `crates/abi` Host-Test | 8-Byte-Header, eindeutige RKIO-Nummern |
| `crates/terminal` `tests/rklog.rs` | Record-Parser (Text/Severity), Filter (Level/Subsystem/Pattern/`-n`/`--since`/`--boot`), Follow mit Mock-Device, JSON-Escaping, `-c`, Append + Rotation, Aliase |
| QEMU/`handover-test.sh` | `logln!`-Zeilen erscheinen weiterhin auf UART, Boot bleibt gruen |

Offen (Vulcan): VFS-Device `DevId::Kmsg` + Provider, der die Textzeilen aus
dem Ring erzeugt (voller `ts_ms` + Subsystem), sowie `RKIO_LOG_WRITE` und der
Linux-`syslog(2)`-Kompatibilitaetsarm. `rklog` funktioniert ohne
Kernel-Aenderung gegen jeden `Kmsg`-Provider, der den Vertrag aus Abschnitt 2
erfuellt.
