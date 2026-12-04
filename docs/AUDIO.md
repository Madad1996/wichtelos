# rkos Audio

Status: **verbindlich**.

> **Umsetzungsstand (gegen den Code geprueft):** Der Kernel initialisiert
> `virtio_snd` beim Device-Setup und stellt `/dev/snd` (Pseudo-FD 1002) bereit.
> Ein Userland-Test schreibt 200 ms 440 Hz + 200 ms 660 Hz und wird als WAV
> verifiziert (`scripts/audio-test.sh`, PASS). Der Mixer/die System-Sounds
> bleiben Userland; `de-bin` bindet `crates/audio` noch nicht an.

## 1. Kette

```
virtio-snd (mmio, DeviceID 25)  ->  PCM-Stream (48 kHz, S16, stereo)
crates/drivers/src/virtio_snd.rs         Kernel-Treiber (nur Hardware)
/dev/snd (Pseudo-FD 1002)            PCM-Sink, ioctl/poll, EAGAIN
de.elf / Apps                        Mixer/System-Sounds (Userland)
```

Der Kernel haelt **keinen** Sound-Katalog und keinen Mixer – nur den PCM-Sink.

## 2. Kernel-Treiber + `/dev/snd`

- Control-Queue 0 + Tx-Queue 2; `PCM_INFO`, `SET_PARAMS`, `PREPARE`, `START`,
  `STOP`/`RELEASE`. Stream: 48 kHz, 2 Kanaele, S16, 1024-Frame-Perioden,
  2 Perioden Buffer.
- `VirtioSnd::init()` wird **beim Device-Setup** des EL0-Runners aufgerufen und
  nur dann in den Device-Zustand uebernommen, wenn das Geraet vorhanden ist.
  Log: `proc: /dev/snd ready (48000 Hz, 2 ch, S16, period 4096 B, buffer 8192 B)`
  bzw. `proc: /dev/snd not available`.
- `/dev/snd`:
  - `open`: ohne Geraet `ENODEV` (kein Crash).
  - `write`: S16-LE, stereo, 48 kHz, interleaved. Es werden bis zu 1024 Frames
    pro Aufruf angenommen (Rest als Teilschreibvorgang); sind beide Tx-Slots
    belegt, liefert `write` `EAGAIN`.
  - `ioctl RKIO_SND_INFO` (0x524b2001): `RkSndInfo` (16 Byte) mit
    `rate`, `channels`, `format` (0 = S16-LE), `period_frames`,
    `buffer_frames`.
  - `ioctl RKIO_SND_VOLUME` (0x524b2002): Software-Lautstaerke 0..=255.
  - `poll`: `POLLOUT`, solange ein Tx-Slot frei ist; sonst kein Event.
- ABI: Nummern/Struct in `crates/abi` (`rkos-abi`); Linux-ALSA-Nummern sind
  nicht erforderlich. Ohne Geraet bleibt der Treiber ungebunden.

## 3. Mixer/Sounds (`crates/audio`)

- 4 Stimmen, Sine/Square/Triangle, ADSR, Clamp statt Wrap.
- `Sound::{Boot, Click, Error, Notify, Ok}`; `Audio::play`, `mix_into`.
- Bibliothek fuer den Desktop-Prozess; **keine** Kernel-Hooks mehr. Die
  Anbindung an `de-bin` (Boot-Chime/Klick/Error) erfolgt durch Daedalus.

## 4. Starten

- QEMU-Test: `-audiodev wav,id=snd,path=... -device
  virtio-sound-device,audiodev=snd,streams=1`; der Test bootet per UEFI/ESP
  (`scripts/audio-test.sh`).
- macOS/UTM: `virtio-sound-device` am mmio-Bus; Browser-VM hat kein Audiogeraet
  und bleibt bewusst stumm.
- `virtio-sound-pci` funktioniert **nicht** (nur virtio-mmio); PCI-Support ist
  Teil des virtio-pci-Transports.

## 5. Tests

- `scripts/audio-test.sh`: baut `crates/usermode/testdata/snd-test.rs`, startet
  es als `/system/start`, prueft `snd-test: OK` und das QEMU-WAV:
  Dauer, RMS, Peak, zwei Frequenzabschnitte. Letzter Lauf:
  `0.400 s, 44100 Hz, 2ch s16, RMS 6357, Peak 8994, f1=438 Hz, f2=662 Hz` — PASS.
- `crates/audio`: 5 Host-Tests.
- `crates/abi`: ABI-Layout/Nummern-Tests.
- Nicht abgedeckt: `poll`- und `ENODEV`-Pfad im Userland-Test (Code vorhanden).

## 6. Offen

- Mixer/System-Sounds im Desktop-Prozess (`de-bin`) anbinden.
- GB-APU: 48-kHz-Stereo-PCM im Core (`rkos-gb`), Ausgabe im
  `gb-framework`-Prozess ueber `/dev/snd`; WAV-Diagnose mit
  `gb_audio_dump=/disk/gb.wav` (5 s, 16 Bit, 48 kHz, stereo). Host-Tests fuer
  Frequenz, Duty, Envelope, LFSR, NR52-Power-Off und Panning liegen in
  `crates/gb/src/core/apu.rs`.
- App-Threads: `rkos_app::thread::spawn(name, stack, f)` (clone mit
  `CLONE_VM|CLONE_THREAD|CLONE_SETTLS`, Join ueber `CLONE_CHILD_CLEARTID` +
  `futex`) und `rkos_app::SpscRing` (lockfreier 8-KiB-PCM-Ring). Der
  GB-Audio-Thread schlaeft mit `nanosleep`; dafuer musste
  `ProcessService::wake` auch Threads ohne eigenen Adressraum wecken
  (`crates/kernel/kernel/src/process_api.rs`).
- QEMU-Aufruf fuer den Live-Test (virtio-mmio, kein PCI):
  `-audiodev wav,id=snd,path=build/gb-audio/qemu.wav -device virtio-sound-device,audiodev=snd,streams=1`.
- virtio-pci-Transport, damit `virtio-sound-pci` unter UTM/Apple-VZ funktioniert.
- Optionaler Linux-ALSA-Kompatibilitaetsalias (nicht erforderlich).

## 7. Besitzer

Helios (`fbconsole`) fuer Treiber/PCM/`/dev/snd`; Mixer/Sounds im Userland
(Daedalus/Scribe).
