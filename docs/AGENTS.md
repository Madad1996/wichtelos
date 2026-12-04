# Agenten und Aliase

Der **technische Name** ist die Session-Adresse für `send_message`; er lässt
sich nach der Erstellung nicht umbenennen. Die **Aliase** sind reine
Anzeigenamen für Dashboard, Doku und Nachrichten. In `.live/state.json` steht
weiterhin der technische Name im Feld `agent`; das Dashboard mappt ihn beim
Lesen auf den Alias und behält den technischen Namen als `agent_id`/Tooltip.
Unbekannte technische Namen werden unverändert angezeigt.

Stand: 2026-12-03.

| Alias | Technischer Name | Rolle | Aktueller Auftrag | Status |
|---|---|---|---|---|
| Vulcan | `kernel-core` | Kernel: MMU, Exceptions, Heap, Timer, Shell | Kernel-Regression; Timer-/Scheduler-Deadlines offen | aktiv |
| Helios | `fbconsole` | Framebuffer-Textterminal (fbcon/DualIo) | Terminal-Backend | retired |
| Wright | `de-wm` | Window-Manager, Taskbar, Fokus, Hilfe | Launcher-/Cursor-Tests + DE-Doku | aktiv |
| Daedalus | `de-apps` | Desktop-Apps (Terminal, Sysinfo, Dateien) | GameBoy-App/ABI-v2-Datenübergabe | aktiv |
| Arrow | `de-cursor` | Mauszeiger, Hover, Drag, Click-Routing | Cursor/Click-Routing | retired |
| Prism | `de-flicker` | Doppelbuffer + Dirty-Rects | Flackerfreiheit (0,033 % max. Pixeländerung) | retired |
| Mosaic | `gfx-core` | Framebuffer, 2D-Primitive, Font, ramfb | Grafik-Grundlagen | retired |
| Portal | `web-emu` | Browser-Emulator, noVNC, Dashboard | Testmatrix, Browser-/Disk-Verifikation, Release-Image | aktiv |
| Hermes | `apps-as-binaries` | Apps als ELF-Binaries im System-Paket | App-Integration | retired |
| Archive | `vfs` | VFS, FAT32, System-Paket, Block-Device | Persistenz `/disk` (FAT32 write/read) | retired |
| Conductor | `proc` | Prozesse, Signale, Scheduler | Prozess-/Signal-Tests | retired |
| Gatekeeper | `syscalls` | Syscall-Tabelle und Dispatch | 46 Syscalls, 39 Tests grün | retired |
| Frontier | `usermode` | EL0-Runner + Kernel-Integration | Linux-ABI-Userland | aktiv |
| Pilot | `busybox-harness` | BusyBox-Binaries + QEMU-Test | BusyBox 1.37 static-PIE (exit 0) | retired |
| Scribe | `term-core` | Line-Editor, History, Tab-Completion | Terminal-Tests | aktiv |
| Bashful | `shell-cmd` | RAMFS + Shell-Kommandos | Shell-Kommandos | retired |
| Boots | `uefi-boot` | UEFI-Bootloader, Bootmenü, Handover | UEFI→Kernel-Handover | retired |
| Compass | `mouse-driver` | virtio-tablet, absolute Maus | Maus-E2E + Flacker-Messung | retired |
| Archive + Helios | `vfs/fbconsole` | Kombinierte Session | Persistenz: virtio-blk + FAT32 + einheitliches VFS | retired |
| Lead | `lead` | Orchestrierung, Meilensteine | Gesamtintegration | läuft |
| — | `system7-theme` | System-7-Look im DE | Theme umgesetzt | retired |
| — | `de-input` | Tastatur/Maus an Surface-Clients | Key-Zustellung gefixt | retired |
| — | `doom-port` | Doom-Port (WAD, Software-Renderer) | läuft mit 35–38 FPS | retired |
| — | `kernel-fallback` | Notbildschirm bei DE-Ausfall | Notbildschirm verifiziert | retired |
| — | `wallpaper` | Hintergrundbilder (PNG/JPEG, Auto-Resize) | Decoder + Settings + Persistenz | retired |
| — | `files-nav` | Dateimanager-Navigation | `newfstatat`/`fstat` im Kernel ergänzt | retired |
| — | `gb-crash` | GameBoy-Crash beim ROM-Laden | in Arbeit | aktiv |
| — | `qa-all` | Automatischer Volltest (`verify-all.sh`) | Test-Gate | aktiv |
| — | `gfx-perf` | Grafik-Performance: volatile-/RAM-Pfad, RAM-Schatten, Direct-Surface | Messungen + Umbau | fertig |
| — | `de-hud` | FPS/Profiler-Overlay (F9) im DE | Overlay + Per-Client-FPS | fertig |
| — | `hvf-native` | HVF nativ auf Apple M1 | GameBoy 55–60 fps | fertig |
| — | `mac-hvf` | Mac-HVF-Läufe, Screenshots, Diagnose | Belege in `build/agents/hvf/` | fertig |
| — | `de-restart` | F5/Strg+R-Userland-Restart + Geisterfenster | Restart + PID-Sweep live verifiziert | fertig |
| — | `vm-config` | VM-Spec, UTM-Bundle, Paritätscheck | `vm-spec.sh` + Generator + Gate | fertig |
| — | `x86-bringup` | x86_64-M1 (Steam Deck) | Boot bis GOP-Screen | fertig |
| — | `mkdir-fix` | `mkdirat` im Kernel + Metadaten-Flush | Settings-`/tmp`-Fallback entfällt | fertig |
| — | `syscall-fixes` | `newfstatat`/`fstat`/`fsync` + Quantum-Resume | Datei-Reads und Navigation | fertig |
| — | `repo-hygiene` | Workspace, Artefakte, Build-Müll | Root-Workspace + `dist/` konsistent | fertig |
| — | `dead-code` | Compiler-Warnungen/toter Code | `de-bin` 11 → 0 Warnungen | fertig |
| — | `integrator` | Gesamtintegration, Konfliktlösung | laufende Zusammenführung | aktiv |
| — | `docs-update` | Doku-Abgleich gegen den Code | dieser Durchgang | aktiv |

Status: **fertig** = abgeschlossen, **aktiv** = laufend, **offen** = Auftrag
noch nicht begonnen. `retired` bleibt die Kennzeichnung für abgeschlossene
Bereiche mit reserviertem Alias; die neuen Sessions haben keinen Alias.

## Regeln

- **retired** = Bereich abgeschlossen, keine neuen Aufträge. Die Session bleibt
  technisch adressierbar und der Alias reserviert; eine Reaktivierung ist nur
  durch den Lead möglich. Das Dashboard blendet retired Agenten standardmäßig
  aus (Toggle „Auch retired anzeigen“).

- **Technischer Name** = Adresse in `send_message`, niemals für die Anzeige
  umbenennen.
- **Alias** = Anzeige in Dashboard, Doku und Statusmeldungen.
- Neue Agenten ohne Alias erscheinen mit ihrem technischen Namen; die Tabelle
  kann jederzeit um eine Zeile ergänzt werden.
- `.live/state.json` bleibt maschinenlesbar (technischer Name); die
  Alias-Abbildung und die Retired-Liste liegen in `dashboard/server.py`
  (`AGENT_ALIASES`, `RETIRED_AGENTS`).
