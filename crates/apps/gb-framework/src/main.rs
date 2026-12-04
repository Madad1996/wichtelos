#![no_std]
#![no_main]
extern crate alloc;

use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

mod audio;
mod pcm;

use rkos_app::spsc::SpscRing;

use rkos_app::rkos_config::Settings;
use rkos_app::rkos_theme::Palette;
use rkos_app::{app_main, App, AppKey, PointerEvent, PointerKind, ProcessVfs, Vfs};
use rkos_app_gb::{
    is_rom_name, missing_roms_message, pick_rom_dir, GbApp, MAX_ROM_BYTES, ROM_DIRS,
};

#[derive(Clone)]
struct Entry {
    name: String,
    is_dir: bool,
}

struct State {
    settings: Settings,
    cwd: String,
    entries: Vec<Entry>,
    selected: usize,
    picker: bool,
    rom_path: String,
    error: Option<String>,
    gameboy: GbApp,
}

impl State {
    fn new(settings: Settings) -> Self {
        let mut state = Self {
            settings,
            cwd: String::from(ROM_DIRS[0]),
            entries: Vec::new(),
            selected: 0,
            picker: false,
            rom_path: String::new(),
            error: None,
            gameboy: GbApp::new(),
        };
        let remembered = state
            .settings
            .extra
            .iter()
            .find(|(key, _)| key == "gb_rom")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        let loaded = !remembered.is_empty() && state.load(&remembered);
        if !loaded {
            // No (usable) remembered ROM: show the picker. A stale `gb_dir`
            // (e.g. "/" from an earlier test) must not hide /disk/roms.
            state.picker = true;
            state.cwd = state.dir_setting();
            state.selected = 0;
            state.refresh();
            if state.entries.is_empty()
                && !state.has_roms(ROM_DIRS[0])
                && !state.has_roms(ROM_DIRS[1])
            {
                state.error = Some(missing_roms_message());
            }
        }
        state
    }

    /// Remembered ROM directory, but only when it still has a ROM in it.
    ///
    /// Fallback chain: remembered `gb_dir` -> `/disk/roms` -> `/roms`; the
    /// primary directory is used when no ROM exists at all (the picker then
    /// shows the empty list plus a hint).
    fn dir_setting(&self) -> String {
        let remembered = self
            .settings
            .extra
            .iter()
            .find(|(key, _)| key == "gb_dir")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        pick_rom_dir(Some(&remembered), |dir| self.has_roms(dir))
    }

    /// Whether `dir` exists and contains at least one `.gb`/`.gbc` file.
    fn has_roms(&self, dir: &str) -> bool {
        ProcessVfs
            .list(dir)
            .into_iter()
            .any(|entry| !entry.is_dir && is_rom_name(&entry.name))
    }

    fn refresh(&mut self) {
        self.entries = ProcessVfs
            .list(&self.cwd)
            .into_iter()
            .filter(|entry| entry.is_dir || is_rom_name(&entry.name))
            .map(|entry| Entry {
                name: entry.name,
                is_dir: entry.is_dir,
            })
            .collect();
        self.entries
            .sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    fn path(&self, name: &str) -> String {
        if self.cwd == "/" {
            alloc::format!("/{name}")
        } else {
            alloc::format!("{}/{}", self.cwd, name)
        }
    }

    fn load(&mut self, path: &str) -> bool {
        self.rom_path = String::from(path);
        self.error = None;
        // Reject oversized images before reading them: the app heap is a bump
        // allocator, a failed reservation must not take the process down.
        if let Some(size) = ProcessVfs.size(path) {
            if size > MAX_ROM_BYTES as u64 {
                let message = alloc::format!(
                    "{path}: ROM zu gross ({} KiB, max {} KiB)",
                    size / 1024,
                    MAX_ROM_BYTES / 1024
                );
                rkos_log::logln!("gb: {message}");
                self.error = Some(message);
                return false;
            }
        }
        rkos_log::logln!(
            "gb: lade {path} (stat {:?} B, Heap {}/{} B)",
            ProcessVfs.size(path),
            rkos_app::runtime::heap_used(),
            rkos_app::runtime::heap_capacity()
        );
        match rkos_app::vfs::read_file(path) {
            Some(rom) => {
                let len = rom.len();
                rkos_log::logln!(
                    "gb: {len} B gelesen (Heap {}/{} B)",
                    rkos_app::runtime::heap_used(),
                    rkos_app::runtime::heap_capacity()
                );
                if self.gameboy.load_rom(rom, ROM_DIRS[0]) {
                    self.picker = false;
                    self.remember(path);
                    rkos_log::logln!("gb: ROM geladen: {path}");
                    true
                } else {
                    let reason = self
                        .gameboy
                        .error()
                        .unwrap_or("ROM konnte nicht geladen werden");
                    rkos_log::logln!("gb: ROM abgelehnt: {path}: {reason} ({len} B)");
                    self.error = Some(alloc::format!("{path}: {reason} ({len} B)"));
                    false
                }
            }
            None => {
                rkos_log::logln!("gb: ROM nicht lesbar: {path}");
                self.error = Some(alloc::format!("{path}: Datei nicht lesbar"));
                false
            }
        }
    }

    fn remember(&mut self, path: &str) {
        let parent = path
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .unwrap_or(ROM_DIRS[0]);
        self.settings
            .extra
            .retain(|(key, _)| key != "gb_rom" && key != "gb_dir");
        self.settings
            .extra
            .push((String::from("gb_rom"), String::from(path)));
        // Only remember a directory that still holds a ROM; a stale value
        // (e.g. "/") would otherwise open the picker on a non-ROM listing.
        if self.has_roms(parent) {
            self.settings
                .extra
                .push((String::from("gb_dir"), String::from(parent)));
        }
        let text = rkos_app::rkos_config::to_text(&self.settings);
        let _ = rkos_app::vfs::write_file(rkos_app::rkos_config::DISK_PATH, text.as_bytes());
    }

    /// Pointer input for the ROM picker: a click selects a row, a second
    /// click on the selected row opens it (same as Enter).
    fn pointer(&mut self, event: PointerEvent) {
        if !self.picker || event.kind != PointerKind::Button || event.buttons & 1 == 0 {
            return;
        }
        if event.x < 8 || event.x > 508 {
            return;
        }
        let row = ((event.y - 34) / 18).max(0) as usize;
        if row >= self.entries.len() {
            return;
        }
        if self.selected == row {
            self.key(AppKey::Enter);
        } else {
            self.selected = row;
        }
    }

    fn key(&mut self, key: AppKey) {
        if self.picker {
            match key {
                AppKey::Up => self.selected = self.selected.saturating_sub(1),
                AppKey::Down => {
                    self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1))
                }
                AppKey::Enter => {
                    if let Some(entry) = self.entries.get(self.selected).cloned() {
                        let path = self.path(&entry.name);
                        if entry.is_dir {
                            self.cwd = path;
                            self.selected = 0;
                            self.refresh();
                        } else {
                            self.load(&path);
                        }
                    }
                }
                AppKey::Backspace => {
                    if self.cwd != "/" {
                        self.cwd = self
                            .cwd
                            .rsplit_once('/')
                            .map(|(parent, _)| {
                                if parent.is_empty() {
                                    String::from("/")
                                } else {
                                    String::from(parent)
                                }
                            })
                            .unwrap_or(String::from("/"));
                        self.selected = 0;
                        self.refresh();
                    }
                }
                AppKey::Escape => self.picker = false,
                _ => {}
            }
            return;
        }
        match key {
            AppKey::Char('o') | AppKey::Char('O') => {
                self.picker = true;
                self.cwd = self.dir_setting();
                self.refresh();
            }
            AppKey::Char('r') | AppKey::Char('R') => {
                let path = self.rom_path.clone();
                if !path.is_empty() {
                    self.load(&path);
                }
            }
            _ => {
                rkos_de::app::App::key(&mut self.gameboy, key);
            }
        }
    }
}

fn main(app: &mut App) {
    app.window("GameBoy", 520, 520);
    app.set_animated(true);
    let _ = app.load_settings();
    // `gb_audio_dump=/disk/gb.wav` in settings.conf enables the WAV capture.
    // Empty/absent key -> no dump.
    let dump_path = app
        .settings()
        .extra
        .iter()
        .find(|(key, _)| key == "gb_audio_dump")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let state = Rc::new(RefCell::new(State::new(app.settings().clone())));
    let frame = Rc::clone(&state);
    // The emulator thread only pushes into this ring; the audio worker owns
    // `/dev/snd`, the WAV dump and the 1/s fps/pcm log line.
    let ring: Arc<SpscRing<{ audio::RING_I16 }>> = Arc::new(SpscRing::new());
    let clock = Arc::new(audio::FrameClock::new());
    let dump = if dump_path.is_empty() {
        None
    } else {
        pcm::WavDump::create(&dump_path)
    };
    let audio_thread = audio::start(Arc::clone(&ring), dump, Arc::clone(&clock));
    match audio_thread.as_ref() {
        Some(handle) => rkos_log::logln!(
            "gb: emulator tid={} audio tid={}",
            rkos_app::thread::current_tid(),
            handle.tid()
        ),
        None => rkos_log::logln!("gb: audio thread spawn fehlgeschlagen, Audio stumm"),
    }
    // One second of 48 kHz stereo audio is ~96000 i16 values; one 60 Hz frame
    // produces ~804. 2048 values per drain is more than enough.
    let mut pcm_buffer = [0i16; 2048];
    app.on_frame(move |surface| {
        clock.tick();
        let Some(mut fb) = surface.framebuffer() else {
            return;
        };
        let palette = Palette::dark();
        let mut state = frame.borrow_mut();
        if state.picker {
            fb.clear(palette.window);
            fb.draw_text(12, 10, &state.cwd, palette.accent);
            let mut y = 36;
            for (index, entry) in state.entries.iter().enumerate().take(22) {
                let color = if index == state.selected {
                    palette.accent
                } else {
                    palette.text
                };
                if index == state.selected {
                    fb.fill_rect(8, y - 2, 500, 17, palette.menu);
                }
                let suffix = if entry.is_dir { "/" } else { "" };
                fb.draw_text(14, y, &alloc::format!("{}{}", entry.name, suffix), color);
                y += 18;
            }
        } else {
            rkos_de::app::App::draw(
                &mut state.gameboy,
                &mut fb,
                rkos_de::app::Rect::new(0, 0, 520, 520),
                &palette,
            );
        }
        if let Some(error) = state.error.as_deref() {
            fb.draw_text(12, 500, error, palette.warn);
        }

        // Drain the APU ring after the frame into the lock-free SPSC ring.
        // Never pull more than the SPSC ring can accept: the APU's own 8 KiB
        // ring buffers the remainder, so the startup burst (several frames
        // before the worker gets its first slice) drops nothing.
        // No syscall here: the audio thread writes /dev/snd and the data disk.
        loop {
            let free = ring.free_frames().min(pcm_buffer.len() / 2);
            if free == 0 {
                break;
            }
            let count = state.gameboy.take_pcm(&mut pcm_buffer[..free * 2]);
            if count == 0 {
                break;
            }
            ring.push(&pcm_buffer[..count]);
        }
    });
    let keys = Rc::clone(&state);
    app.on_key(move |key| keys.borrow_mut().key(key));
    let pointer = Rc::clone(&state);
    app.on_pointer(move |event| pointer.borrow_mut().pointer(event));
}

app_main!(main);
