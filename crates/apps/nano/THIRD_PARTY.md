# Drittanbieter-Code: NanoRust

Der rkos-Editor (`crates/apps/nano`) ist ein Port von **NanoRust**:

- Upstream: <https://github.com/supakornn/nanorust>
- Autor: Supakornn
- Lizenz: MIT (Copyright (c) 2025 [Supakornn])
- Lizenztext: [`LICENSE-NANORUST`](LICENSE-NANORUST)
- Stand des Vendors: 2026-12-03, Upstream `Cargo.toml` Version 0.1.0
- Vollstaendiger Upstream-Quelltext (Referenz, nicht einkompiliert):
  [`third_party/nanorust`](../../../third_party/nanorust)

## Was wurde uebernommen?

NanoRust ist eine Terminal-Anwendung mit `crossterm`, `termion`, `syntect`,
`regex` und `std::fs`. Diese Abhaengigkeiten gibt es in rkos nicht, deshalb
wurde der Kern portiert und die IO-Schicht ersetzt:

| Bereich | Upstream | Port |
| --- | --- | --- |
| Dokument/Puffer, Cursor | `src/buffer.rs` | `src/doc.rs` (Zeilen als `Vec<char>`, `alloc`, keine `PathBuf`s) |
| Undo/Redo | `src/edit.rs` | `src/doc.rs` (`Edit`-Gruppen, `MAX_UNDO`; wiederhergestellte `JoinLines`-Splits) |
| Suche/Ersetzen | `src/search.rs` | `src/doc.rs` (`find_from`/`find_next`/`replace_current`/`replace_all`, Wrap-around, ASCII-Case-insensitive) |
| Tastenbelegung | `src/input.rs`, `src/editor.rs` | `src/keymap.rs` (`NanoKey`/`Action`, Nano-Shortcuts) |
| Anzeige | `src/display.rs` (termion) | `src/screen.rs` (Zell-Grid mit Stil, Zeilennummern, Wrap, Scrollen, Hilfe-Overlay) |
| Status/Shortcut-Zeilen | `src/display.rs` | `src/screen.rs` + `src/app.rs` (zwei Zeilen unten, Nano-Stil) |
| Datei-I/O | `src/file.rs` (`std::fs`) | `src/fileio.rs` (`FileIo`, Kernel-`MountFs`/Initramfs, `RKOSMNT1`-Payload) |
| App-Integration | `src/main.rs`/`terminal.rs` | `src/app.rs` (`rkos_de::app::App`, ABI v2, Gfx-Font) |

## Aenderungen gegenueber Upstream

- **no_std + alloc**: `std::path`, `std::fs`, `std::io`, `clap`, `nix`,
  `signal-hook`, `syntect`, `regex` entfallen. Dateipfade sind `String`.
- **Zeichenindizes statt Byteindizes**: Cursor/Spalten zaehlen `char`, damit
  Umlaute nicht mitten in UTF-8-Sequenzen landen.
- **Undo-Gruppen**: eine Nutzeraktion (Enter mit Auto-Indent, Ersetzen,
  Einfuegen) ist eine Gruppe; `JoinLines` merkt sich die Spalte, damit Undo
  exakt zurueckkehrt.
- **Speichergrenzen**: `MAX_FILE_SIZE = 256 KiB`, `MAX_UNDO = 256`; die App
  meldet zu grosse Dateien statt zu paniken (Arena: 768 KiB).
- **Eingabe**: Tasten kommen als `rkos_terminal::Key`; das Backend liefert
  derzeit nur wenige `Ctrl`-Kombis, daher ist jeder Befehl zusaetzlich ueber
  ein `Esc`-Menue erreichbar. `Ctrl`/`Alt`-Varianten sind in `NanoKey`
  abgebildet und getestet, sobald das Backend sie weiterreicht.
- **Kein Syntax-Highlighting** (syntect fehlt); Zeilen werden einfarbig
  gerendert.
