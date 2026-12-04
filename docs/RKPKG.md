# rkpkg — lokale RKPK-Pakete (Stufe 1)

Status: **Stufe 1 implementiert** (lokal, ohne Netz). Systempaket
`system.rkos` bleibt wie in [PACKAGE.md](PACKAGE.md) beschrieben; `rkpkg`
installiert zusätzliche **Anwendungspakete** (`.rkpk`) von der FAT-Datenplatte
nach `/disk/apps/<name>/`.

## 1. Warum ein Manifest

`system.rkos` ist ein namenloser Blob: der Bootloader lädt ihn, der Kernel
mountet ihn als `/`. Für installierbare Pakete braucht der Installer dagegen
Metadaten, die **im Paket** stehen und nicht vom Dateinamen abhängen:

* Name (Zielverzeichnis, Registry-Schlüssel),
* Version,
* Einstiegspunkt für `run`,
* optional Icon (für das spätere Startmenü),
* SHA-256 über die Nutzlast (Integrität).

Das Manifest liegt als `/MANIFEST` im RKPK-Container (Magic `RKP1`, siehe
[PACKAGE.md](PACKAGE.md) für Header/Tabelle/CRC32).

## 2. Manifest-Format

ASCII, eine `key=value`-Zeile pro Eintrag, `#` beginnt einen Kommentar,
`\r\n` wird akzeptiert. Reihenfolge ist frei, unbekannte oder doppelte Keys
werden **abgelehnt**.

```text
# rkos package manifest (RKPK v1)
rkpk=1
name=demo
version=1.0
desc=Kleine Demo-App
entry=bin/demo.elf
icon=icon.ppm
sha256=246793e070caac75a69bb4a4703cb2ebc7297af55fe6f2207394e08e2a4fae1b
```

| Key | Pflicht | Regel |
|---|---|---|
| `rkpk` | ja | Formatversion, aktuell `1` |
| `name` | ja | `[a-z0-9][a-z0-9._-]{0,63}`, nicht `.`/`..`, kein `/` |
| `version` | ja | max. 32 Zeichen aus `[A-Za-z0-9._+-]` |
| `desc` | nein | eine Zeile druckbares ASCII, max. 200 Zeichen |
| `entry` | ja | **relativer** Pfad im Paket, z. B. `bin/demo.elf` |
| `icon` | nein | wie `entry`; Datei muss im Paket liegen |
| `sha256` | ja | 64 Hex-Zeichen, SHA-256 über die Nutzlast |

`entry`/`icon` sind relativ zur Paketwurzel: `entry=bin/demo.elf` wird nach
`/disk/apps/<name>/bin/demo.elf` installiert. `../`, `/...`, `.`-Komponenten,
leere Komponenten und Backslashes sind verboten.

### Nutzlast-Hash

`sha256` ist der SHA-256 über die **Aneinanderreihung der Datei-Payloads** in
Eintrags-Reihenfolge (nach Pfad sortiert), **ohne** `/MANIFEST`. Genau diese
Reihenfolge erzeugt der Builder (`Pkg::build` sortiert die Tabelle) und genau
diese Reihenfolge prüft der Installer. Der CRC32 im RKPK-Header schützt den
Container zusätzlich; die Manifest-Summe bleibt auch nach dem Entpacken
nachvollziehbar.

## 3. Host-Werkzeug

```sh
# Paket bauen (Manifest wird automatisch erzeugt)
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkpkg -- \
  build build/rkpkg-demo \
  --out build/rkpkg-demo.rkpk \
  --name demo --version 1.0 --desc "Demo Paket" \
  --entry bin/demo.elf [--icon icon.ppm]

# Paket pruefen (Magic, CRC32, Manifest, SHA-256, Eintraege)
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkpkg -- \
  check build/rkpkg-demo.rkpk
```

`build` packt jeden regulären File unter dem Verzeichnis (Pfad relativ zum
Verzeichnis, mit `/` davor), setzt das Executable-Bit aus dem Unix-Modus und
erzeugt `/MANIFEST`. Symlinks werden abgelehnt. `--entry` ist optional, wenn
genau eine ELF-Datei im Paket liegt.

Der bestehende Writer für das Systempaket bleibt unverändert:
`cargo run --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- --out
build/apps/system.rkos <root>` (ohne Manifest).

## 4. Kommandos auf dem Gerät

```text
rkpkg install FILE     .rkpk von der Datenplatte installieren
rkpkg list             installierte Pakete anzeigen
rkpkg info NAME        Details (Beschreibung, Start, Datum, Groesse, SHA-256)
rkpkg remove NAME      Paket samt Dateien und Registry-Zeile entfernen
```

Beispiel:

```text
rkos:/> rkpkg install /disk/demo.rkpk
rkpkg: demo 1.0 installiert
  Ziel:  /disk/apps/demo (3 Dateien, 234 Bytes)
  Start: run /disk/apps/demo/bin/demo.elf

rkos:/> rkpkg list
NAME              VERSION   EINTRAG                     INSTALLIERT
demo              1.0       bin/demo.elf                2026-12-04 11:42:03

rkos:/> run /disk/apps/demo/bin/demo.elf
```

`run` prüft nur die ELF-Magic; FAT32 kennt kein Executable-Bit, deshalb ist
jede installierte ELF-Datei startbar.

## 5. Ablage und Registry

```text
/disk/pkg/db.tsv          Registry: eine Zeile je Paket
/disk/pkg/db.tsv.tmp      temporaere Datei fuer den atomaren Rename
/disk/apps/<name>/...     installierter Paketbaum inkl. /MANIFEST
/disk/apps/.rkpkg-<name>  Staging-Verzeichnis waehrend der Installation
```

Registry-Zeilen sind TAB-getrennt, `#`-Zeilen sind Kommentare:

```text
# rkos-pkg registry v1
# name	version	entry	installed_at (unix seconds)
demo	1.0	bin/demo.elf	1764844923
```

Schreibweise: Datei `db.tsv.tmp` schreiben → `fsync` → `rename` auf `db.tsv` →
`fsync` der Zieldatei und (best effort) des Verzeichnisses. Ein Absturz mitten
im Schreiben lässt damit entweder die alte oder die neue Registry übrig.

## 6. Sicherheit und Robustheit

* **Pfad-Traversal**: `Pkg::open` akzeptiert nur kanonische absolute Pfade.
  Einträge mit `..`, `.`, `//`, Backslash oder nicht-ASCII führen zu
  `PkgError::InvalidPath`; der Installer bricht vor dem ersten Schreibvorgang ab.
* **Doppelte Einträge**: der Parser lehnt doppelte Pfade ab
  (`PkgError::InvalidEntry`), der Builder ebenfalls.
* **Groessenlimits**: 32 MiB pro Datei (`MAX_FILE_SIZE`), 32 MiB pro Paket
  (`MAX_PACKAGE_SIZE`), max. 4096 Eintraege (RKPK-Format).
* **Platzpruefung**: vor dem Entpacken wird die Nutzlast plus 4 KiB Reserve
  gegen `available_bytes()` geprueft. Kann das Dateisystem keinen freien Platz
  melden (FAT-Modul aktuell), gilt ein Quota von 64 MiB bezogen auf die
  tatsaechlich belegten Bytes unter `/disk/apps`
  (`DEFAULT_QUOTA`).
* **Nie halb installiert**: alle Dateien gehen zuerst nach
  `/disk/apps/.rkpkg-<name>`; erst wenn alles geschrieben und gesynct ist, wird
  das Verzeichnis auf `/disk/apps/<name>` umbenannt. Bei jedem Fehler wird das
  Staging-Verzeichnis rekursiv entfernt. Schlaegt das Schreiben der Registry
  fehl, wird der frische Paketbaum wieder geloescht.
* **Doppelte Installation**: Name in der Registry oder vorhandenes
  Zielverzeichnis ⇒ `schon installiert`, keine Aenderung.
* **Keine Panik**: alle Fehler sind `Result`; fehlt `/disk`, melden alle
  Unterkommandos `Datenplatte fehlt (/disk nicht eingebunden)`.

## 7. Fehlermeldungen

| Situation | Ausgabe (Auszug) |
|---|---|
| Hash falsch | `rkpkg: /disk/x.rkpk: Pruefsumme falsch` |
| CRC32/Magic kaputt | `...: Paket beschaedigt` / `kein RKPK-Paket (Magic RKP1 fehlt)` |
| Traversal | `...: unsicherer Pfad im Paket (.. oder nicht kanonisch)` |
| doppelt installiert | `...: demo: schon installiert` |
| unbekannt | `rkpkg: demo: nicht gefunden` |
| Platzmangel | `...: kein Platz (benoetigt N Bytes, frei M Bytes)` |
| Datei fehlt | `rkpkg: /disk/x.rkpk: nicht gefunden` |
| keine Datenplatte | `rkpkg: Datenplatte fehlt (/disk nicht eingebunden)` |

## 8. Tests

Host (Pflicht, kein QEMU):

```sh
cargo test --manifest-path crates/pkg/Cargo.toml        # lib + manager + sha256
cargo test --manifest-path crates/terminal/Cargo.toml   # inkl. rkpkg-Kommando
cargo test --manifest-path crates/vfs/Cargo.toml
sh scripts/check-layering.sh
```

Abgedeckt in `crates/pkg/tests/manager.rs`:

1. `install` → `list` → `info` → `remove`-Roundtrip inkl. Dateien und Registry,
2. falsche SHA-256 ⇒ `Pruefsumme falsch`, keine Dateien, keine Registry,
3. `../`-Pfad ⇒ Abbruch vor dem Entpacken,
4. doppelter Eintrag ⇒ Abbruch,
5. zweite Installation ⇒ `schon installiert`,
6. Platzmangel ⇒ Abbruch ohne Dateien,
7. Schreibfehler ⇒ Staging wird aufgeraeumt,
8. Registry-Roundtrip und kaputte Registry-Zeilen,
9. Manifest-/Hash-Verifikation des Builders.

`crates/terminal/tests/rkpkg_cmd.rs` fährt dieselbe Kette über das echte
Shell-Kommando auf dem RAMFS (inkl. fehlender Datenplatte und Usage-Fehler).

## 9. Grenzen / Stufe 2 („Install aus dem Netz“)

Noch **nicht** enthalten:

* **Startmenü-Integration**: `/disk/apps` wird noch nicht automatisch in
  `launcher.conf`/das Startmenü aufgenommen; die Registry liefert dafür bereits
  `name`, `version`, `entry`, `icon`.
* **Netz**: kein HTTP(S)-Client, kein Repo-Index, kein Download, keine
  Fortschrittsanzeige/Resume, keine Proxy-/TLS-Konfiguration.
* **Signaturen**: SHA-256 + CRC32 erkennen Korruption, aber keinen gezielten
  Angreifer (Hash steht im selben Paket). Stufe 2 braucht Ed25519/RSA-Signatur
  mit einem Public Key im Systempaket und eine Trust-Chain für Repos.
* **Versionen/Abhängigkeiten**: kein Upgrade-Pfad, kein Downgrade, keine
  Abhängigkeitsauflösung, kein `--force`, keine parallelen Versionen.
* **Transaktionen ueber Neustarts**: Rollback nur innerhalb eines
  Installationslaufs; ein Stromausfall zwischen Rename und Registry-Write
  hinterlaesst hoechstens ein installiertes Verzeichnis ohne Registry-Zeile.
* **Freier Platz**: das FAT-Modul meldet keine freien Cluster; aktuell greift
  das 64-MiB-Quota. Fuer echte Platten sollte `statfs`/`fat32`-Free-Space
  angebunden werden.
* **Speicher**: der Terminal-Prozess hat 16 MiB Bump-Heap; sehr grosse Pakete
  scheitern praktisch vor dem 32-MiB-Limit. Stufe 2 sollte streamend entpacken
  statt `pkg_bytes` komplett zu laden.
* **Rechte**: FAT32 hat kein Executable-Bit; der `executable`-Flag im RKPK wird
  beim Installieren nicht auf das Dateisystem abgebildet.
