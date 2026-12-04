//! The desktop process loop: input -> [`Desktop`] -> `render_present`.
//!
//! Everything here is platform independent. The binary (`src/sys.rs`) supplies
//! the resources through [`Io`]; host tests supply a mock. This keeps the
//! phase-C contract testable without syscalls, and leaves the kernel with no
//! desktop policy at all.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use rkos_audio::Sound;
use rkos_config::Settings;
use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::logo::{self, LOGO_MEDIUM, LOGO_MEDIUM_SIZE};
use rkos_gfx::shader::PostShader;
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::Framebuffer;
use rkos_image::Image;
use rkos_surface::wire::{Event as SurfaceEvent, Message as SurfaceMessage};
use rkos_surface::Buffer;
use rkos_terminal::Key;

use crate::clock::{format_clock, format_date};
use crate::launcher::{self, DirEntry, LauncherEntry};
use crate::surface_server::SurfaceServer;

/// Built-in defaults, used when no `launcher.conf` is present.
const DEFAULT_LAUNCHERS: &str = "\
Terminal      = /apps/terminal.elf  >_ order=10
Sysinfo       = /apps/sysinfo.elf   i  order=20
Dateien       = /apps/files.elf     /  order=30
GameBoy       = /apps/gb.elf        GB order=40
Einstellungen = /apps/settings.elf  =  order=50
Editor        = /apps/nano.elf      ~  order=60
";

pub const DEFAULTS_PATH: &str = "/etc/launcher.conf";
pub const OVERRIDE_PATH: &str = "/disk/rkos/launcher.conf";
/// Auto-discovery scans **only** `/apps` (RKPK packages). `/system` is not in
/// the start menu; `launcher.conf` can still add explicit extra paths.
pub const SCAN_DIRS: [&str; 1] = ["/apps"];
/// Shell started once when the desktop comes up.
pub const TERMINAL_PATH: &str = "/apps/terminal.elf";

/// Wall-clock time as delivered by the OS (seconds since the Unix epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallClock {
    pub unix_seconds: u64,
}

/// Events the desktop consumes, independent of the input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// A key press for the focused app / the WM.
    Key(Key),
    /// A key release for the focused app (games need held keys).
    KeyRelease(Key),
    /// Absolute pointer position in screen coordinates.
    PointerMove { x: i32, y: i32 },
    /// Pointer button press/release; `button` is 0 left, 1 right, 2 middle.
    PointerButton { button: u8, pressed: bool },
    /// Wheel delta (positive = away from the user).
    PointerWheel { delta: i32 },
    /// The console asked the desktop to stop (e.g. SIGHUP).
    Quit,
}

/// The resources the desktop process needs from the OS.
///
/// Phase C implementation: `src/sys.rs` on top of the Linux ABI syscalls;
/// host tests: a mock framebuffer plus a scripted event queue.
pub trait Io {
    /// The mmap'ed `/dev/fb0` surface.
    fn framebuffer(&mut self) -> &mut Framebuffer;

    /// Next decoded input event, `None` when the queue is empty.
    fn poll_event(&mut self) -> Option<InputEvent>;

    /// Monotonic milliseconds (`clock_gettime(CLOCK_MONOTONIC)`).
    fn now_ms(&mut self) -> u64;

    /// Wall clock for the taskbar, `None` without an RTC.
    fn wall_clock(&mut self) -> Option<WallClock>;

    /// Read the settings file; `Some` only when its content changed since the
    /// previous call (the process polls it once per second).
    fn settings(&mut self) -> Option<Settings>;

    /// Called after [`Desktop::render_present`] wrote a frame.
    fn present(&mut self);

    /// Sleep for at most `millis` (idle/frame pacing); may return early.
    fn wait(&mut self, millis: u64);

    /// Read a text file (settings/launcher config). Default: unavailable.
    fn read_text(&mut self, _path: &str) -> Option<alloc::string::String> {
        None
    }
    /// Write a text file (settings persistence). Default: read-only backend.
    fn write_settings(&mut self, _text: &str) -> bool {
        false
    }

    /// List a directory for launcher auto-discovery. Default: empty.
    fn list_dir(&mut self, _path: &str) -> Vec<launcher::DirEntry> {
        Vec::new()
    }

    /// Read a binary file (wallpaper) into memory, at most `max` bytes.
    /// Default: unavailable.
    fn read_file_bytes(&mut self, _path: &str, _max: usize) -> Option<Vec<u8>> {
        None
    }

    /// Start an app as a real process (`clone` + `execve(path)`).
    fn spawn_app(&mut self, path: &str) -> bool {
        let _ = path;
        false
    }

    /// Reap exited children (`wait4(WNOHANG)`): `(pid, raw status)`.
    fn reap_children(&mut self) -> Vec<(i32, i32)> {
        Vec::new()
    }

    /// Next surface-server message: `(client_id, message, attached fd)`.
    fn surface_event(&mut self) -> Option<(u32, SurfaceMessage, Option<i32>)> {
        None
    }

    /// Send one surface event to a client.
    fn surface_send(&mut self, id: u32, event: SurfaceEvent) -> bool {
        let _ = (id, event);
        false
    }

    /// Map a client shm buffer as borrowed pixels (no copy).
    fn map_shm(
        &mut self,
        fd: i32,
        stride_px: u32,
        height: u32,
    ) -> Option<alloc::sync::Arc<Vec<u32>>> {
        let _ = (fd, stride_px, height);
        None
    }

    /// Error from `Server::bind`, shown as a desktop hint.
    fn surface_server_error(&self) -> Option<&'static str> {
        None
    }

    /// A surface client disconnected (EOF); returns its id.
    fn surface_eof(&mut self) -> Option<u32> {
        None
    }

    /// Ask the kernel for a userland soft restart (all processes except the
    /// desktop are stopped, then `/system/start` starts again). `false` when
    /// the platform has no restart channel; the desktop then keeps running.
    fn request_restart(&mut self) -> bool {
        false
    }

    /// Close a surface-server connection (fd) after its client died.
    fn drop_surface_client(&mut self, _id: u32) {}

    /// Is a process from a surface `HELLO` still alive? Backs the crash sweep
    /// for apps that are not the desktop's own children (terminal `run`).
    fn process_alive(&mut self, _pid: u32) -> bool {
        true
    }

    /// Number of living DE children (`kill(pid, 0)` sweep), for the perf
    /// overlay's `procs` line.
    fn child_count(&mut self) -> usize {
        0
    }

    /// Whether `pid` is one of the DE's own children (dedupe for `procs`).
    fn is_child(&self, _pid: u32) -> bool {
        false
    }

    /// `(used, capacity)` of the process heap, when known.
    fn heap_used(&mut self) -> Option<(usize, usize)> {
        None
    }

    /// Play one UI sound; silent when `/dev/snd` is unavailable.
    fn play_sound(&mut self, _sound: Sound) {}

    /// Apply the master volume (0..=100).
    fn set_volume(&mut self, _volume: u8) {}

    /// Fill/write at most one 20 ms audio chunk.
    fn audio_tick(&mut self, _now_ms: u64) {}
}

/// Idle heartbeat for the visible perf overlay (panel-only redraw rate).
const OVERLAY_REPAINT_MS: u64 = 500;

/// Directory listings of all scan dirs (cheap refresh key).
fn launcher_signature<I: Io>(io: &mut I) -> Vec<String> {
    let mut signature = Vec::new();
    for dir in SCAN_DIRS {
        for entry in io.list_dir(dir) {
            signature.push(format!("{dir}/{}", entry.name));
        }
    }
    signature
}

/// Auto-discovery + meta sidecars + `launcher.conf` overrides.
fn build_launchers<I: Io>(io: &mut I) -> Vec<LauncherEntry> {
    let mut dirs: Vec<(String, Vec<DirEntry>)> = Vec::new();
    let mut sidecars: Vec<(String, String)> = Vec::new();
    for dir in SCAN_DIRS {
        let entries = io.list_dir(dir);
        for entry in &entries {
            let path = format!("{dir}/{}", entry.name);
            let stem = path.strip_suffix(".elf").unwrap_or(&path);
            if let Some(text) = io.read_text(&format!("{stem}.meta")) {
                sidecars.push((path, text));
            }
        }
        dirs.push((String::from(dir), entries));
    }
    let mut config = launcher::parse(DEFAULT_LAUNCHERS);
    if let Some(text) = io.read_text(DEFAULTS_PATH) {
        config = launcher::merge(&config, &launcher::parse(&text));
    }
    if let Some(text) = io.read_text(OVERRIDE_PATH) {
        config = launcher::merge(&config, &launcher::parse(&text));
    }
    launcher::build(&dirs, &sidecars, &config)
}

struct CrashApp {
    code: i32,
}

impl App for CrashApp {
    fn title(&self) -> &str {
        "App abgestuerzt"
    }
    fn preferred_size(&self) -> (i32, i32) {
        (380, 110)
    }
    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.text(10, 10, "App abgestuerzt", palette.error);
        canvas.text(10, 34, &format!("Code {}", self.code), palette.text);
        canvas.text(10, 58, "Enter = schliessen", palette.text_dim);
    }
}

struct NoticeApp {
    title: &'static str,
    lines: [&'static str; 2],
}

impl NoticeApp {
    fn new(title: &'static str, lines: &[&'static str; 2]) -> Self {
        Self {
            title,
            lines: *lines,
        }
    }
}

impl App for NoticeApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        (360, 90)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.text(10, 10, "Keine Shell", palette.warn);
        canvas.text(10, 32, self.lines[0], palette.text_dim);
        canvas.text(10, 52, self.lines[1], palette.text_dim);
    }
}

/// Fixed per-client row for the FPS overlay (refreshed once per second).
const PERF_CLIENT_ROWS: usize = rkos_de::overlay::MAX_CLIENTS;
const PERF_CLIENT_NAME: usize = rkos_de::overlay::CLIENT_NAME_CAP;

#[derive(Clone, Copy)]
struct PerfClientRow {
    client: u32,
    frames: u64,
    fps: f32,
    name: [u8; PERF_CLIENT_NAME],
    name_len: u8,
}

impl PerfClientRow {
    const EMPTY: Self = Self {
        client: 0,
        frames: 0,
        fps: 0.0,
        name: [0; PERF_CLIENT_NAME],
        name_len: 0,
    };

    fn new(client: u32, name: &str, frames: u64) -> Self {
        let mut row = Self {
            client,
            frames,
            ..Self::EMPTY
        };
        for &byte in name.as_bytes() {
            if row.name_len as usize + 1 >= PERF_CLIENT_NAME {
                break;
            }
            let byte = if (0x20..0x7f).contains(&byte) {
                byte
            } else {
                b'?'
            };
            if let Some(slot) = row.name.get_mut(row.name_len as usize) {
                *slot = byte;
                row.name_len += 1;
            }
        }
        if row.name_len == 0 {
            row.name[0] = b'?';
            row.name_len = 1;
        }
        row
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }
}

/// The desktop process.
pub struct DeProcess<I: Io> {
    io: I,
    /// The window manager (public for the binary and for tests).
    pub desktop: Desktop,
    launchers: Vec<LauncherEntry>,
    launcher_signature: Vec<String>,
    surfaces: SurfaceServer,
    /// Reused buffer for [`SurfaceServer::drain_events_into`]; keeps the
    /// per-frame event path allocation-free after the first growth.
    surface_events: Vec<(u32, SurfaceEvent)>,
    settings: Settings,
    /// Framebuffer size of the last frame (display mode may change live).
    screen: (i32, i32),
    last_settings_ms: u64,
    splash_until: Option<u64>,
    last_pointer_log_ms: u64,
    last_eof_hint_ms: u64,
    last_heap_log_ms: u64,
    last_key_log_ms: u64,
    /// Last per-client `FRAME_DONE` counters (overlay FPS delta), 1x/s.
    perf_client_frames: Vec<(u32, u64)>,
    /// Timestamp of the last overlay counter refresh.
    perf_clients_ms: u64,
    /// Timestamp of the last overlay-only repaint (heartbeat while idle).
    perf_repaint_ms: u64,
    /// Configured wallpaper value the desktop currently reflects
    /// (`none` or an absolute path).
    wallpaper_path: String,
    boot_at_ms: Option<u64>,
    boot_played: bool,
    /// Timestamp of the previous frame, for the wobble integration step.
    last_frame_ms: u64,
    dirty: bool,
    finished: bool,
}

/// Shader from the persisted settings (`shader=<name>`), `None` when unset.
fn settings_shader(settings: &Settings) -> PostShader {
    settings
        .extra
        .iter()
        .find(|(key, _)| key == "shader")
        .and_then(|(_, value)| PostShader::from_name(value))
        .unwrap_or(PostShader::None)
}

impl<I: Io> DeProcess<I> {
    /// Build the process: framebuffer geometry, launchers, theme and clock.
    pub fn new(mut io: I, settings: Settings) -> Self {
        let now = io.now_ms();
        io.set_volume(settings.volume);
        let (width, height) = {
            let fb = io.framebuffer();
            (fb.width() as i32, fb.height() as i32)
        };
        let launchers = build_launchers(&mut io);
        let labels: Vec<(u8, alloc::string::String)> = launchers
            .iter()
            .enumerate()
            .map(|(index, entry)| ((index + 1) as u8, entry.name.clone()))
            .collect();
        let mut desktop = Desktop::new();
        desktop.set_screen_size(width, height);
        desktop.set_launchers_owned(&labels);
        desktop.set_theme_name(settings.theme.as_str(), settings.accent);
        desktop.set_shader(settings_shader(&settings));
        desktop.set_wobble_strength(settings.wobble.scale());
        let clock = format_clock(
            io.wall_clock().map(|clock| clock.unix_seconds),
            io.now_ms(),
            &settings,
        );
        desktop.set_clock(&clock);
        desktop.set_date(format_date(
            io.wall_clock().map(|clock| clock.unix_seconds),
            &settings,
        ));
        let splash_until = splash_end(now, &settings);
        if let Some(error) = io.surface_server_error() {
            rkos_log::logln!("de: surface server unavailable ({error})");
            desktop.open(NoticeApp::new(
                "Surface-Server",
                &["/run/de.sock", "Surface-Server nicht verfuegbar"],
            ));
        }
        // Auto-start the process apps once each. The DE duplicate guard keeps a
        // launcher click from opening a second copy.
        // The terminal is the only auto-start; it launches apps via `run`.
        for path in [TERMINAL_PATH] {
            if !io.spawn_app(path) && path == TERMINAL_PATH {
                io.play_sound(Sound::Error);
                let hint =
                    NoticeApp::new("Shell", &["/apps/terminal.elf", "Shell folgt (Phase D)"]);
                desktop.open(hint);
            }
        }
        let mut process = Self {
            io,
            desktop,
            launchers,
            launcher_signature: Vec::new(),
            surfaces: SurfaceServer::new((width.max(1) as u32, height.max(1) as u32)),
            surface_events: Vec::new(),
            settings,
            screen: (width, height),
            last_settings_ms: 0,
            last_pointer_log_ms: 0,
            last_eof_hint_ms: 0,
            last_heap_log_ms: 0,
            last_key_log_ms: 0,
            perf_client_frames: Vec::new(),
            perf_clients_ms: 0,
            perf_repaint_ms: 0,
            wallpaper_path: String::from("none"),
            boot_at_ms: None,
            boot_played: false,
            splash_until,
            last_frame_ms: now,
            dirty: true,
            finished: false,
        };
        // The wallpaper is part of the persisted settings; load it before the
        // first frame unless the splash covers it anyway.
        process.reload_wallpaper();
        process
    }

    /// Handle pending input, reload the settings/clock once per second and
    /// present a frame when something changed. Returns whether a frame was
    /// presented (used for frame pacing).
    pub fn step(&mut self) -> bool {
        let now = self.io.now_ms();
        self.io.audio_tick(now);
        if self.boot_at_ms.is_none() {
            self.boot_at_ms = Some(now.saturating_add(300));
        }
        if !self.boot_played && self.boot_at_ms.is_some_and(|at| now >= at) {
            self.io.play_sound(Sound::Boot);
            self.boot_played = true;
        }
        let mut dirty = core::mem::take(&mut self.dirty);
        dirty |= self.desktop.pointer_tick(now);

        // One wobble integration step per frame. The clamped delta keeps a
        // stalled frame (or a clock jump) from exploding the springs; the
        // springs are tuned in seconds, so convert the milliseconds.
        let dt_ms = now.saturating_sub(self.last_frame_ms).clamp(1, 50) as u32;
        self.last_frame_ms = now;
        dirty |= self.desktop.update_wobble(dt_ms);

        while let Some(event) = self.io.poll_event() {
            match event {
                InputEvent::Key(key) => {
                    // F7/F8 are global shader keys: they must not reach the
                    // focused app, a dialog or the start menu.
                    if matches!(key, Key::F(7) | Key::F(8)) {
                        let shader = self.desktop.cycle_shader(matches!(key, Key::F(7)));
                        self.save_shader_setting(shader);
                        dirty = true;
                    } else {
                    dirty |= self.desktop.handle_key(key);
                    if let Some(name) = self.desktop.take_restart_request() {
                        rkos_log::logln!("de: restart requested ({name})");
                        if self.io.request_restart() {
                            self.finished = true;
                        } else {
                            rkos_log::logln!("de: restart not supported by the kernel");
                        }
                    }
                    // The WM forwarded the key to the focused app when it is
                    // a surface; send it to that client now.
                    let delivered = self.surfaces.deliver_keys(&self.desktop);
                    if now.saturating_sub(self.last_key_log_ms) >= 100 {
                        self.last_key_log_ms = now;
                        match delivered {
                            Some((id, code, mods)) => rkos_log::logln!(
                                "de: key -> surface {id} code={code:#06x} mods={mods:#04x}"
                            ),
                            None => rkos_log::logln!(
                                "de: key {:?} focus={:?}",
                                key,
                                self.desktop.focused_id()
                            ),
                        }
                    }
                    }
                }
                InputEvent::KeyRelease(key) => {
                    self.surfaces.queue_key_release(&self.desktop, key);
                    // Releases are not routed through Desktop::handle_key, so
                    // flush them to the focused surface immediately.
                    let _ = self.surfaces.deliver_keys(&self.desktop);
                }
                InputEvent::PointerMove { x, y } => {
                    dirty |= self.desktop.pointer_move_to(x, y);
                    let delivered = self.surfaces.pointer_move(&self.desktop, x, y);
                    self.log_pointer(now, delivered);
                }
                InputEvent::PointerButton { button, pressed } => {
                    if button == 0 && pressed {
                        self.io.play_sound(Sound::Click);
                    }
                    dirty |= self.desktop.pointer_button(button == 0, pressed, now);
                    let (x, y) = self.desktop.cursor_position();
                    let delivered =
                        self.surfaces
                            .pointer_button(&mut self.desktop, x, y, button, pressed);
                    self.log_pointer(now, delivered);
                }
                InputEvent::PointerWheel { delta } => {
                    let (x, y) = self.desktop.cursor_position();
                    let delivered = self.surfaces.pointer_wheel(&self.desktop, x, y, delta);
                    self.log_pointer(now, delivered);
                }
                InputEvent::Quit => self.finished = true,
            }
        }

        // A launcher selection is a process decision now (phase D spawns).
        if let Some(id) = self.desktop.take_launch() {
            let path = self
                .launchers
                .get(id.saturating_sub(1) as usize)
                .map(|entry| entry.path.clone());
            match path {
                Some(path) => {
                    // The start menu is a launcher again (the terminal `run`
                    // command remains the alternative). Already running apps
                    // are focused by the duplicate guard in `spawn_app`.
                    rkos_log::logln!("de: menu start {path}");
                    if !self.io.spawn_app(&path) {
                        self.desktop.open(NoticeApp::new(
                            "Start fehlgeschlagen",
                            &["Programm konnte nicht starten", "siehe Serilog / rklog"],
                        ));
                        dirty = true;
                    }
                }
                None => rkos_log::logln!("de: launcher id {id} not configured"),
            }
        }

        if let Some(client) = self.io.surface_eof() {
            rkos_log::logln!("de: surface client {client} disconnected");
            // `surface_eof` reports the connection id; close all windows that
            // belong to it (a raw `destroy(client)` never matched a surface).
            if self.surfaces.close_client(&mut self.desktop, client) {
                dirty = true;
            }
            self.io.drop_surface_client(client);
            if now.saturating_sub(self.last_eof_hint_ms) >= 60_000 {
                self.last_eof_hint_ms = now;
                self.desktop.open(NoticeApp::new(
                    "App beendet",
                    &["Verbindung getrennt", "Fenster geschlossen"],
                ));
            }
            dirty = true;
        }
        if now.saturating_sub(self.last_heap_log_ms) >= 5_000 {
            self.last_heap_log_ms = now;
            if let Some((used, capacity)) = self.io.heap_used() {
                rkos_log::logln!("de: heap used={used}/{capacity}");
            }
        }
        if now.saturating_sub(self.last_settings_ms) >= 1_000 {
            self.last_settings_ms = now;
            for (pid, status) in self.io.reap_children() {
                // Linux wait status: exit code in bits 8-15, terminating
                // signal (if any) in bits 0-6. A SIGSEGV death has exit
                // code 0, so both fields must be checked for a crash.
                let code = (status >> 8) & 0xff;
                let signal = status & 0x7f;
                let crashed = code != 0 || signal != 0;
                let report_code = if signal != 0 { 128 + signal } else { code };
                // A dead app cannot send DESTROY: close its windows from the
                // PID recorded in HELLO. Without this a crashed or blocked app
                // left an empty ghost window behind.
                let clients = self.surfaces.close_pid(&mut self.desktop, pid as u32);
                for client in clients {
                    rkos_log::logln!("de: closed windows of dead pid {pid} (client {client})");
                    self.io.drop_surface_client(client);
                    dirty = true;
                }
                if crashed {
                    rkos_log::logln!(
                        "de: child {pid} crashed (code {code}, signal {signal})"
                    );
                    self.desktop.open(CrashApp { code: report_code });
                    dirty = true;
                }
            }
            // Apps started by the terminal are not DE children, so `wait4`
            // never reports them. Ask the kernel (kill(pid, 0)) and close the
            // windows of every client whose PID is gone. This is the general
            // ghost-window fix for crashes and for clients that die without
            // DESTROY/EOF (fds are kernel-global and stay open on exit).
            let clients = self.surfaces.client_pids();
            let mut dead_clients = Vec::new();
            for (client, pid) in clients {
                if pid != 0 && !self.io.process_alive(pid) {
                    dead_clients.push((client, pid));
                }
            }
            for (client, pid) in dead_clients {
                rkos_log::logln!("de: pid {pid} gone, closing client {client}");
                if self.surfaces.close_client(&mut self.desktop, client) {
                    dirty = true;
                }
                self.io.drop_surface_client(client);
            }
            self.refresh_perf(now);
            dirty |= self.refresh_launchers();
            if let Some(settings) = self.io.settings() {
                self.apply_settings(settings);
                dirty = true;
            }
            dirty |= self.update_clock(now);
        }

        // A display-mode change swaps the framebuffer in `Io`; re-anchor the
        // workspace so maximized windows follow the new area.
        dirty |= self.sync_display();
        let (surfaces_dirty, surface_content) = self.service_surfaces();
        dirty |= surfaces_dirty;

        // Native animated apps paint into the backbuffer and need a full
        // repaint; surface clients only change their own pixels, which the
        // overlay-only path can present without repainting the desktop.
        let animated = self.desktop.wants_animation();
        // A visible overlay refreshes its counters twice per second even when
        // nothing else changes. This heartbeat repaint is *not* fed back into
        // the frame-time statistics: otherwise an idle desktop would report
        // the heartbeat rate as FPS and the measuring loop would perturb the
        // very workload it measures.
        let mut overlay_only = false;
        if !dirty
            && self.desktop.perf_overlay().visible()
            && now.saturating_sub(self.perf_repaint_ms) >= OVERLAY_REPAINT_MS
        {
            self.perf_repaint_ms = now;
            dirty = true;
            overlay_only = true;
        }

        if let Some(until) = self.splash_until {
            if self.io.now_ms() < until {
                self.draw_splash();
                self.io.present();
                return true;
            }
            self.splash_until = None;
            dirty = true;
        }
        if !dirty && !self.finished && !animated && !surface_content {
            return false;
        }
        let perf_t0 = self.io.now_ms();
        let fb = self.io.framebuffer();
        // Steady-state animation: only the client surface changed. Present it
        // directly without repainting the wallpaper/windows/taskbar or running
        // the full-screen diff. Falls through to a full render when the direct
        // surface is gone, moved, covered, or the compositor needs a resync.
        if !dirty && !animated && surface_content {
            if let Some(copied) = self.desktop.render_present_overlay_only(fb) {
                let perf_t1 = self.io.now_ms();
                self.desktop.perf_note_frame(perf_t0, perf_t1, copied);
                self.io.present();
                return true;
            }
        }
        let copied = self.desktop.render_present(fb, true);
        let perf_t1 = self.io.now_ms();
        if !overlay_only {
            self.desktop.perf_note_frame(perf_t0, perf_t1, copied);
        }
        self.io.present();
        true
    }

    /// Persist the current shader as `shader=<name>` in the settings file and
    /// log the change (`de: shader=crt (2/10)`).
    fn save_shader_setting(&mut self, shader: PostShader) {
        self.settings.extra.retain(|(key, _)| key != "shader");
        self.settings.extra.push((
            alloc::string::String::from("shader"),
            alloc::string::String::from(shader.name()),
        ));
        let text = rkos_config::to_text(&self.settings);
        let saved = self.io.write_settings(&text);
        rkos_log::logln!(
            "de: shader={} ({}/{})",
            shader.name(),
            shader.index(),
            PostShader::count()
        );
        if !saved {
            rkos_log::logln!("de: shader nicht gespeichert (kein beschreibbarer Pfad)");
        }
    }

    /// Rate-limited `POINTER` delivery log (at most one line per 100 ms).    /// Rate-limited `POINTER` delivery log (at most one line per 100 ms).
    fn log_pointer(&mut self, now: u64, delivery: Option<(u32, i32, i32, u8, u32)>) {
        let Some((id, x, y, kind, buttons)) = delivery else {
            return;
        };
        if now.saturating_sub(self.last_pointer_log_ms) < 100 {
            return;
        }
        self.last_pointer_log_ms = now;
        rkos_log::logln!(
            "de: pointer -> surface {id} x={x} y={y} kind={kind} buttons={buttons:#x}"
        );
    }

    /// Accept/read surface clients, feed the DE windows and send events back.
    fn service_surfaces(&mut self) -> (bool, bool) {
        let mut dirty = false;
        // Client pixel updates (DAMAGE/COMMIT) do not change the desktop
        // layout; they can be served by the overlay-only present path.
        let mut surface_content = false;
        while let Some((client, message, fd)) = self.io.surface_event() {
            match message {
                SurfaceMessage::Hello { name, pid, .. } => {
                    rkos_log::logln!("de: surface hello client={client} name={name} pid={pid}");
                    self.surfaces.set_client_name(client, &name);
                    self.surfaces.set_client_pid(client, pid);
                    let _ = self.io.surface_send(
                        client,
                        SurfaceEvent::Welcome {
                            screen_w: self.screen.0.max(1) as u32,
                            screen_h: self.screen.1.max(1) as u32,
                            format: rkos_surface::wire::FORMAT_XRGB8888,
                        },
                    );
                }
                SurfaceMessage::CreateSurface {
                    id,
                    width,
                    height,
                    format,
                } => {
                    if format == rkos_surface::wire::FORMAT_XRGB8888
                        && self.surfaces.handle(
                            &mut self.desktop,
                            SurfaceMessage::CreateSurface {
                                id,
                                width,
                                height,
                                format,
                            },
                        )
                    {
                        dirty = true;
                    }
                }
                SurfaceMessage::Attach { id, offset, stride } => {
                    if let Some(info) = self.surfaces.registry().get(id) {
                        let Some(size) = (stride as usize).checked_mul(info.height as usize) else {
                            rkos_log::logln!("de: attach rejected (overflow) id={id}");
                            continue;
                        };
                        if stride == 0 || stride > 16_384 || info.height > 4096 || size > 64 << 20 {
                            rkos_log::logln!("de: attach rejected (geometry) id={id}");
                            continue;
                        }
                        let buffer = Buffer {
                            fd: fd.unwrap_or(0),
                            offset,
                            stride,
                            size,
                        };
                        let Some(source) =
                            fd.and_then(|fd| self.io.map_shm(fd, stride / 4, info.height))
                        else {
                            rkos_log::logln!("de: attach mapping failed id={id}");
                            continue;
                        };
                        if !self.surfaces.attach_pixels(id, buffer, source) {
                            rkos_log::logln!("de: surface attach failed id={id}");
                        } else if let Some((used, capacity)) = self.io.heap_used() {
                            rkos_log::logln!("de: heap used={used}/{capacity} (attach id={id})");
                        }
                    }
                }
                SurfaceMessage::Damage { id, rect } => {
                    let _ = self.surfaces.damage(id, rect);
                    surface_content = true;
                }
                SurfaceMessage::Commit { id } => {
                    let _ = self.surfaces.commit(id);
                    surface_content = true;
                }
                other => dirty |= self.surfaces.handle(&mut self.desktop, other),
            }
        }
        dirty |= self.surfaces.sync(&mut self.desktop);
        // Reuse the event buffer: `drain_events_into` preserves both Vec
        // capacities, so a steady stream of COMMIT events allocates nothing
        // per frame.
        self.surfaces.drain_events_into(&mut self.surface_events);
        for (id, event) in self.surface_events.drain(..) {
            let _ = self.io.surface_send(id, event);
        }
        (dirty, surface_content)
    }

    /// Run until [`InputEvent::Quit`]; returns the process exit code.
    pub fn run(&mut self) -> i32 {
        // Fixed 16 ms schedule: the next frame is always one budget after the
        // previous one, not one budget after the (possibly late) step start.
        // Otherwise scheduler overshoot accumulates and a 16 ms target drifts
        // to ~20 ms (50 fps). A step that falls more than a frame behind
        // resynchronises instead of trying to catch up forever.
        let mut deadline = 0u64;
        let mut scheduled = false;
        while !self.finished {
            let now = self.io.now_ms();
            if deadline > now {
                self.io.wait(deadline - now);
                continue;
            }
            let start = now;
            let presented = self.step();
            if self.finished {
                break;
            }
            let budget = if presented { 16 } else { 4 };
            if presented && scheduled {
                deadline = deadline.saturating_add(budget);
                if deadline + budget <= start {
                    deadline = start.saturating_add(budget);
                }
            } else {
                deadline = start.saturating_add(budget);
            }
            scheduled = presented || scheduled;
        }
        0
    }

    /// The resource backend (the binary uses this to react to signals).
    pub fn io(&self) -> &I {
        &self.io
    }

    /// Mutable resource backend.
    pub fn io_mut(&mut self) -> &mut I {
        &mut self.io
    }

    /// `true` after a [`InputEvent::Quit`].
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Request a clean shutdown (e.g. from a signal handler).
    pub fn quit(&mut self) {
        self.finished = true;
    }

    /// Re-read the framebuffer size and apply it to the desktop when it
    /// changed (display mode switch, see `SysIo::set_display_mode`).
    fn sync_display(&mut self) -> bool {
        // Surface server geometry follows the current framebuffer.
        let fb = self.io.framebuffer();
        let (width, height) = (fb.width() as u32, fb.height() as u32);
        self.surfaces.set_screen(width, height);
        let (width, height) = {
            let fb = self.io.framebuffer();
            (fb.width() as i32, fb.height() as i32)
        };
        if (width, height) == self.screen {
            return false;
        }
        self.screen = (width, height);
        self.desktop.set_screen_size(width, height);
        true
    }

    /// Refresh the FPS overlay's slow counters (once per second): heap,
    /// process/surface counts and the per-client FPS derived from the surface
    /// server's `FRAME_DONE` counters.
    fn refresh_perf(&mut self, now: u64) {
        if let Some((used, capacity)) = self.io.heap_used() {
            self.desktop.perf_overlay_mut().set_heap(used, capacity);
        }

        // Living processes: the DE itself, its children (kill(pid, 0) sweep)
        // and surface clients that are not DE children (terminal `run` apps).
        let mut procs = 1u32.saturating_add(self.io.child_count().min(u32::MAX as usize) as u32);
        for (_, pid) in self.surfaces.client_pids() {
            if pid != 0 && !self.io.is_child(pid) && self.io.process_alive(pid) {
                procs = procs.saturating_add(1);
            }
        }
        let surfaces = self.surfaces.surface_count().min(u32::MAX as usize) as u32;
        self.desktop.perf_overlay_mut().set_scene(procs, surfaces);

        // Snapshot the per-client counters into a fixed array (no per-frame
        // allocation; at most `MAX_CLIENTS` rows are shown).
        let mut rows = [PerfClientRow::EMPTY; PERF_CLIENT_ROWS];
        let mut count = 0usize;
        self.surfaces.for_each_client(|client, name, frames| {
            if let Some(slot) = rows.get_mut(count) {
                *slot = PerfClientRow::new(client, name, frames);
                count += 1;
            }
        });
        let elapsed = now.saturating_sub(self.perf_clients_ms);
        let scale = if elapsed > 0 {
            1000.0 / elapsed as f32
        } else {
            0.0
        };
        for row in rows.iter_mut().take(count) {
            let previous = self
                .perf_client_frames
                .iter()
                .find(|(client, _)| *client == row.client)
                .map(|(_, frames)| *frames);
            row.fps = match previous {
                Some(previous) if row.frames >= previous && elapsed > 0 => {
                    (row.frames - previous) as f32 * scale
                }
                _ => 0.0,
            };
        }
        self.perf_client_frames.clear();
        for row in rows.iter().take(count) {
            self.perf_client_frames.push((row.client, row.frames));
        }
        self.perf_clients_ms = now;

        let perf = self.desktop.perf_overlay_mut();
        perf.clear_clients();
        for row in rows.iter().take(count) {
            perf.push_client(row.client, row.fps, row.name());
        }
    }

    /// Discover tools and re-read `launcher.conf` (1x/s); only rebuilds when
    /// a directory listing or the config changed.
    fn refresh_launchers(&mut self) -> bool {
        let signature = launcher_signature(&mut self.io);
        if signature == self.launcher_signature {
            return false;
        }
        self.launcher_signature = signature;
        self.launchers = build_launchers(&mut self.io);
        let labels: Vec<(u8, String)> = self
            .launchers
            .iter()
            .enumerate()
            .map(|(index, entry)| ((index + 1) as u8, entry.name.clone()))
            .collect();
        self.desktop.set_launchers_owned(&labels);
        true
    }

    fn draw_splash(&mut self) {
        let fb = self.io.framebuffer();
        let (width, height) = (fb.width() as i32, fb.height() as i32);
        let palette = rkos_de::theme::Palette::orchis_dark();
        fb.clear(palette.desktop);
        let size = LOGO_MEDIUM_SIZE as i32;
        logo::blit(
            fb,
            (width - size) / 2,
            (height - size) / 2 - 20,
            LOGO_MEDIUM_SIZE,
            &LOGO_MEDIUM,
        );
        let text = "rkos 0.2.0";
        let x = (width - text.len() as i32 * 8) / 2;
        fb.draw_text(x, (height + size) / 2 - 4, text, palette.text);
    }

    fn apply_settings(&mut self, settings: Settings) {
        self.io.set_volume(settings.volume);
        self.desktop
            .set_theme_name(settings.theme.as_str(), settings.accent);
        self.desktop.set_shader(settings_shader(&settings));
        self.desktop.set_wobble_strength(settings.wobble.scale());
        let wallpaper_changed = settings.wallpaper != self.wallpaper_path;
        self.settings = settings;
        self.sync_display();
        // The theme is applied first so a new wallpaper is composited/fitted
        // against the new palette (letterbox colour).
        if wallpaper_changed {
            self.reload_wallpaper();
        }
        let clock = format_clock(
            self.io.wall_clock().map(|clock| clock.unix_seconds),
            self.io.now_ms(),
            &self.settings,
        );
        self.desktop.set_clock(&clock);
        self.desktop.set_date(format_date(
            self.io.wall_clock().map(|clock| clock.unix_seconds),
            &self.settings,
        ));
    }

    /// Decode and install the wallpaper configured in [`Settings::wallpaper`].
    ///
    /// `none` removes the wallpaper (theme background). Decode errors are
    /// logged and leave the theme background active; the old wallpaper is
    /// released *before* decoding so switching between large images does not
    /// need both buffers at once.
    fn reload_wallpaper(&mut self) -> bool {
        let path = self.settings.wallpaper.clone();
        let changed = path != self.wallpaper_path;
        self.wallpaper_path = path.clone();
        if path == rkos_config::WALLPAPER_NONE || path.is_empty() {
            let cleared = self.desktop.clear_wallpaper();
            if changed {
                rkos_log::logln!("de: wallpaper none (theme background)");
            }
            return cleared;
        }
        // Release the previous decode + scale buffers first.
        self.desktop.clear_wallpaper();
        let Some(bytes) = self.io.read_file_bytes(&path, rkos_image::MAX_FILE_BYTES) else {
            rkos_log::logln!("de: wallpaper {path}: cannot read file");
            return false;
        };
        match Image::decode(&bytes) {
            Ok(image) => {
                let (width, height) = (image.width(), image.height());
                let filter = rkos_de::wm::WALLPAPER_FILTER;
                if self.desktop.set_wallpaper(image) {
                    rkos_log::logln!(
                        "de: wallpaper {path} {width}x{height} -> {}x{} {:?} ({} KiB)",
                        self.desktop.screen_size().0,
                        self.desktop.screen_size().1,
                        filter,
                        bytes.len() / 1024
                    );
                    true
                } else {
                    rkos_log::logln!("de: wallpaper {path}: scaling failed");
                    false
                }
            }
            Err(error) => {
                rkos_log::logln!("de: wallpaper {path}: {error}");
                false
            }
        }
    }

    fn update_clock(&mut self, now: u64) -> bool {
        let clock = format_clock(
            self.io.wall_clock().map(|clock| clock.unix_seconds),
            now,
            &self.settings,
        );
        let clock_changed = self.desktop.set_clock(&clock);
        let date_changed = self.desktop.set_date(format_date(
            self.io.wall_clock().map(|clock| clock.unix_seconds),
            &self.settings,
        ));
        clock_changed || date_changed
    }
}

/// Splash end time (400 ms), `None` when `splash=0` is configured.
fn splash_end(now: u64, settings: &Settings) -> Option<u64> {
    let disabled = settings
        .extra
        .iter()
        .any(|(key, value)| key == "splash" && (value == "0" || value == "off"));
    if disabled || now == 0 {
        return None;
    }
    Some(now + 400)
}
