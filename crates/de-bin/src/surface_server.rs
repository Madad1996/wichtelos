//! Surface server: foreign app buffers as DE windows.
//!
//! The socket/`SCM_RIGHTS`/`poll` glue lives in `src/socket.rs`; this module is
//! the platform-independent server core so it can be tested on the host:
//!
//! * CREATE_SURFACE opens a DE window with a [`SurfaceApp`] that blits the
//!   client's shared buffer,
//! * ATTACH/DAMAGE/COMMIT update the registry and the visible pixels,
//! * DESTROY or closing the window sends `Close` and tears the surface down,
//! * [`SurfaceServer::sync`] turns DE focus/resize/close changes into
//!   `FOCUS`/`CONFIGURE`/`CLOSE` events and updates the pointer routing table.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_de::app::{App, Canvas, DirectSurface, KeyOutcome, Rect};
use rkos_de::theme::{Palette, METRICS};
use rkos_de::wm::{Desktop, WindowId};
use rkos_gfx::{Color, Framebuffer};
use rkos_surface::wire::{Event, Message, Rect as SurfaceRect};
use rkos_surface::{Buffer, Registry, SurfaceId};
use rkos_terminal::Key;

/// Pixels shared between the client and the compositor.
#[derive(Default)]
pub struct SurfaceState {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub source: Option<Arc<Vec<u32>>>,
}

/// One DE window showing a foreign surface.
pub struct SurfaceApp {
    title: String,
    state: Rc<RefCell<SurfaceState>>,
    /// Last client size the DE asked for (`CONFIGURE`).
    pub configure: Rc<RefCell<Option<(u32, u32)>>>,
    /// Keys the focused surface received (drained by the server).
    pub keys: Rc<RefCell<Vec<(Key, bool)>>>,
}

impl App for SurfaceApp {
    fn title(&self) -> &str {
        &self.title
    }

    /// Surface clients draw with their own (Material) palette; the System 7
    /// look thresholds their pixels to 1 bit.
    fn paints_own_palette(&self) -> bool {
        true
    }

    fn preferred_size(&self) -> (i32, i32) {
        let state = self.state.borrow();
        (state.width as i32, state.height as i32)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        // The System 7 DE thresholds this client to 1 bit (dark -> white).
        // Clearing with black keeps uncovered areas paper white after the
        // threshold instead of turning the white DE background into ink.
        let background = if palette.system7 {
            Color::BLACK
        } else {
            palette.window
        };
        let state = self.state.borrow();
        let Some(source) = state.source.as_ref() else {
            Canvas::new(fb, rect).clear(background);
            return;
        };
        let pixels = source.as_slice();
        if pixels.is_empty() || state.width == 0 || state.height == 0 {
            Canvas::new(fb, rect).clear(background);
            return;
        }
        // Clip to the window's client rect: a surface that is larger than its
        // window must never paint over the neighbouring windows (the WM's hit
        // test uses the window rect, so overdraw made clicks look misplaced).
        let width = state.width.min(rect.w.max(0) as u32);
        let height = state.height.min(rect.h.max(0) as u32);
        if width == 0 || height == 0 {
            Canvas::new(fb, rect).clear(background);
            return;
        }
        // An XRGB8888 surface is opaque and the blit below covers every pixel
        // of the client rect when the surface fills it. Only clear the
        // uncovered border in that case: a full-window clear would write the
        // same 270k pixels twice, which is a measurable part of a frame under
        // emulation.
        if width as i32 != rect.w || height as i32 != rect.h {
            Canvas::new(fb, rect).clear(background);
        }
        // The whole visible area is repainted: copy the shared-memory rows
        // directly (`copy_from_slice` per row into the RAM backbuffer) instead
        // of walking all 270k pixels through `set_pixel`.
        let _ = fb.blit_rgb32_strided(
            rect.x,
            rect.y,
            width as usize,
            height as usize,
            state.stride as usize,
            pixels,
        );
    }

    fn direct_surface(&mut self, rect: Rect, palette: &Palette) -> Option<DirectSurface> {
        // The System 7 look thresholds the client to 1 bit in the WM, which
        // the direct path cannot reproduce; fall back to `draw` there.
        if palette.system7 || rect.w <= 0 || rect.h <= 0 {
            return None;
        }
        let state = self.state.borrow();
        let source = state.source.as_ref()?;
        let width = state.width as usize;
        let height = state.height as usize;
        let stride = state.stride as usize;
        // A surface larger than its client rect is clipped by `draw`; only the
        // exact-fit case can bypass the backbuffer.
        if width == 0
            || height == 0
            || width != rect.w as usize
            || height != rect.h as usize
            || stride < width
            || source.len() < stride.saturating_mul(height)
        {
            return None;
        }
        Some(DirectSurface {
            rect,
            width,
            height,
            stride,
            pixels: Arc::clone(source),
        })
    }

    fn set_title(&mut self, title: &str) {
        self.title.clear();
        self.title.push_str(title);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        // WM shortcuts stay with the desktop; everything else belongs to the
        // surface client (terminal/app).
        match key {
            Key::F(_) | Key::CtrlD => KeyOutcome::Ignored,
            _ => {
                self.keys.borrow_mut().push((key, true));
                KeyOutcome::Handled
            }
        }
    }

    fn resize(&mut self, width: i32, height: i32) {
        *self.configure.borrow_mut() = Some((width.max(0) as u32, height.max(0) as u32));
    }
}

struct Mapped {
    id: SurfaceId,
    window: WindowId,
    /// App name from HELLO (used by the start menu to focus windows).
    app_name: String,
    app_state: Rc<RefCell<SurfaceState>>,
    keys: Rc<RefCell<Vec<(Key, bool)>>>,
    /// Placement used for pointer routing (client area).
    placement: Rect,
}

/// Server core: registry + windows + events.
pub struct SurfaceServer {
    registry: Registry,
    mapped: Vec<Mapped>,
    client_names: Vec<(u32, String)>,
    /// Client id -> process id from `HELLO` (0 = unknown).
    client_pids: Vec<(u32, u32)>,
    /// Client id -> `FRAME_DONE` count (perf overlay).
    client_frames: Vec<(u32, u64)>,
    focus: Option<SurfaceId>,
    events: Vec<(SurfaceId, Event)>,
    screen: (u32, u32),
    /// Surface currently under the pointer (`None` = desktop).
    hover: Option<SurfaceId>,
    /// Pressed pointer buttons as a mask (left 1, right 2, middle 4).
    buttons: u32,
}

impl SurfaceServer {
    pub fn new(screen: (u32, u32)) -> Self {
        Self {
            registry: Registry::new(),
            mapped: Vec::new(),
            client_names: Vec::new(),
            client_pids: Vec::new(),
            client_frames: Vec::new(),
            focus: None,
            events: Vec::new(),
            screen,
            hover: None,
            buttons: 0,
        }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Remember the HELLO app name for a client.
    pub fn set_client_name(&mut self, client: u32, name: &str) {
        if let Some(slot) = self.client_names.iter_mut().find(|(id, _)| *id == client) {
            slot.1 = String::from(name);
        } else {
            self.client_names.push((client, String::from(name)));
        }
    }

    /// Remember the PID a client reported in `HELLO`.
    pub fn set_client_pid(&mut self, client: u32, pid: u32) {
        if pid == 0 {
            return;
        }
        if let Some(slot) = self.client_pids.iter_mut().find(|(id, _)| *id == client) {
            slot.1 = pid;
        } else {
            self.client_pids.push((client, pid));
        }
    }

    /// All `(client, pid)` pairs reported in `HELLO` (pid 0 = unknown).
    pub fn client_pids(&self) -> Vec<(u32, u32)> {
        self.client_pids.clone()
    }

    /// PID a client reported in `HELLO` (0 when unknown).
    pub fn client_pid(&self, client: u32) -> u32 {
        self.client_pids
            .iter()
            .find(|(id, _)| *id == client)
            .map(|(_, pid)| *pid)
            .unwrap_or(0)
    }

    /// Number of currently mapped surfaces (perf overlay `surfaces` line).
    pub fn surface_count(&self) -> usize {
        self.mapped.len()
    }

    /// Total `FRAME_DONE` messages a client committed (perf overlay).
    pub fn frames_for(&self, client: u32) -> u64 {
        self.client_frames
            .iter()
            .find(|(id, _)| *id == client)
            .map(|(_, frames)| *frames)
            .unwrap_or(0)
    }

    /// One entry per client that currently owns a mapped surface:
    /// `(client, HELLO name, total FRAME_DONE count)`, in map order.
    ///
    /// Allocation-free, so the process can refresh the overlay counters once
    /// per second without growing the heap; duplicate client ids (several
    /// surfaces of one app) are reported once.
    pub fn for_each_client(&self, mut f: impl FnMut(u32, &str, u64)) {
        for (index, mapped) in self.mapped.iter().enumerate() {
            let client = mapped.id / 1000;
            if self.mapped[..index]
                .iter()
                .any(|earlier| earlier.id / 1000 == client)
            {
                continue;
            }
            f(client, self.client_name_raw(client), self.frames_for(client));
        }
    }

    fn client_name_raw(&self, client: u32) -> &str {
        self.client_names
            .iter()
            .find(|(id, _)| *id == client)
            .map(|(_, name)| name.as_str())
            .unwrap_or("")
    }

    /// Count one `COMMIT` for the overlay's per-client frame counter.
    fn add_client_frame(&mut self, client: u32) {
        if let Some(slot) = self.client_frames.iter_mut().find(|(id, _)| *id == client) {
            slot.1 = slot.1.saturating_add(1);
        } else {
            self.client_frames.push((client, 1));
        }
    }

    /// Drop the frame counter once a client has no mapped surface left.
    fn forget_client_frames(&mut self, client: u32) {
        if !self.mapped.iter().any(|mapped| mapped.id / 1000 == client) {
            self.client_frames.retain(|(id, _)| *id != client);
        }
    }

    fn client_name(&self, client: u32) -> String {
        let raw = self
            .client_names
            .iter()
            .find(|(id, _)| *id == client)
            .map(|(_, name)| name.as_str())
            .unwrap_or("");
        display_name(raw)
    }

    /// Close every window of one connected client (EOF/teardown).
    ///
    /// Returns `true` when at least one window disappeared.
    pub fn close_client(&mut self, desktop: &mut Desktop, client: u32) -> bool {
        let ids: Vec<SurfaceId> = self
            .mapped
            .iter()
            .filter(|mapped| mapped.id / 1000 == client)
            .map(|mapped| mapped.id)
            .collect();
        let mut closed = false;
        for id in ids {
            closed |= self.destroy(desktop, id);
        }
        self.client_names.retain(|(id, _)| *id != client);
        self.client_pids.retain(|(id, _)| *id != client);
        closed
    }

    /// Close every window whose `HELLO` PID is `pid` (dead child process).
    ///
    /// Returns the closed client ids so the caller can drop their sockets.
    pub fn close_pid(&mut self, desktop: &mut Desktop, pid: u32) -> Vec<u32> {
        if pid == 0 {
            return Vec::new();
        }
        let clients: Vec<u32> = self
            .client_pids
            .iter()
            .filter(|(_, client_pid)| *client_pid == pid)
            .map(|(client, _)| *client)
            .collect();
        for client in &clients {
            self.close_client(desktop, *client);
        }
        clients
    }

    /// Focus an already running app window whose name matches (case-insensitive).
    pub fn focus_app(&mut self, desktop: &mut Desktop, name: &str) -> bool {
        let wanted = name.to_ascii_lowercase();
        let Some(mapped) = self.mapped.iter().find(|mapped| {
            let app = mapped.app_name.to_ascii_lowercase();
            !app.is_empty() && (app.contains(&wanted) || wanted.contains(&app))
        }) else {
            return false;
        };
        desktop.focus(mapped.window)
    }

    pub fn screen(&self) -> (u32, u32) {
        self.screen
    }

    /// Client-area placement of a mapped surface (for pointer routing).
    pub fn placement_of(&self, id: SurfaceId) -> Option<SurfaceRect> {
        self.mapped
            .iter()
            .find(|mapped| mapped.id == id)
            .map(|mapped| {
                SurfaceRect::new(
                    mapped.placement.x,
                    mapped.placement.y,
                    mapped.placement.w.max(0) as u32,
                    mapped.placement.h.max(0) as u32,
                )
            })
    }

    /// Re-read the client rects after a WM move/resize/drag.
    ///
    /// Pointer routing must see the current placement even before the next
    /// `COMMIT`/`sync`; a window drag therefore updates this cache on every
    /// pointer move.
    fn refresh_placements(&mut self, desktop: &Desktop) {
        for mapped in &mut self.mapped {
            if let Some(window) = desktop.window(mapped.window) {
                mapped.placement = window.client_rect();
            }
        }
    }

    /// Local `(x, y)` inside a surface's client area.
    fn local(&self, id: SurfaceId, x: i32, y: i32) -> Option<(i32, i32)> {
        let mapped = self.mapped.iter().find(|mapped| mapped.id == id)?;
        Some((x - mapped.placement.x, y - mapped.placement.y))
    }

    /// Topmost surface containing `(x, y)`, using the WM's z-order.
    ///
    /// Allocation-free: this runs on every absolute pointer input.
    pub fn surface_at_on(&self, desktop: &Desktop, x: i32, y: i32) -> Option<SurfaceId> {
        // The WM owns stacking and the complete window rectangle (title bar,
        // border, resize grips). Ask it for the topmost window first: a point
        // on the front window's title bar must never fall through to a client
        // surface of a window behind it.
        let topmost = desktop.window_at(x, y)?;
        let mapped = self
            .mapped
            .iter()
            .find(|mapped| mapped.window == topmost)?;
        let client = mapped.placement;
        // The title bar/border stay with the DE; only the client area belongs
        // to the surface client.
        (x >= client.x && y >= client.y && x < client.right() && y < client.bottom())
            .then_some(mapped.id)
    }

    /// Send `Leave` for the old and `Enter` for the new hover surface.
    fn update_hover(&mut self, x: i32, y: i32, target: Option<SurfaceId>) {
        if target == self.hover {
            return;
        }
        if let Some(old) = self.hover {
            if let Some((lx, ly)) = self.local(old, x, y) {
                self.events.push((
                    old,
                    Event::Pointer {
                        id: old,
                        x: lx,
                        y: ly,
                        buttons: self.buttons,
                        kind: rkos_surface::wire::POINTER_LEAVE,
                    },
                ));
            }
        }
        if let Some(new) = target {
            if let Some((lx, ly)) = self.local(new, x, y) {
                self.events.push((
                    new,
                    Event::Pointer {
                        id: new,
                        x: lx,
                        y: ly,
                        buttons: self.buttons,
                        kind: rkos_surface::wire::POINTER_ENTER,
                    },
                ));
            }
        }
        self.hover = target;
    }

    /// Route one absolute pointer move; returns the last delivery for logging.
    pub fn pointer_move(
        &mut self,
        desktop: &Desktop,
        x: i32,
        y: i32,
    ) -> Option<(SurfaceId, i32, i32, u8, u32)> {
        self.refresh_placements(desktop);
        let target = self.surface_at_on(desktop, x, y);
        self.update_hover(x, y, target);
        let id = target?;
        let (lx, ly) = self.local(id, x, y)?;
        self.events.push((
            id,
            Event::Pointer {
                id,
                x: lx,
                y: ly,
                buttons: self.buttons,
                kind: rkos_surface::wire::POINTER_MOVE,
            },
        ));
        Some((id, lx, ly, rkos_surface::wire::POINTER_MOVE, self.buttons))
    }

    /// Route one button transition; a press also focuses the surface window.
    ///
    /// `button` follows the input wire ids: 0 left, 1 right, 2 middle.
    pub fn pointer_button(
        &mut self,
        desktop: &mut Desktop,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    ) -> Option<(SurfaceId, i32, i32, u8, u32)> {
        self.refresh_placements(desktop);
        let target = self.surface_at_on(desktop, x, y);
        self.update_hover(x, y, target);
        let bit = 1u32 << button.min(2);
        if pressed {
            self.buttons |= bit;
            if let Some(id) = target {
                if let Some(window) = self.window_for(id) {
                    desktop.focus(window);
                }
            }
        } else {
            self.buttons &= !bit;
        }
        let id = target?;
        let (lx, ly) = self.local(id, x, y)?;
        self.events.push((
            id,
            Event::Pointer {
                id,
                x: lx,
                y: ly,
                buttons: self.buttons,
                kind: rkos_surface::wire::POINTER_BUTTON,
            },
        ));
        Some((id, lx, ly, rkos_surface::wire::POINTER_BUTTON, self.buttons))
    }

    /// Route one wheel step; the sign-extended delta travels in `buttons`.
    pub fn pointer_wheel(
        &mut self,
        desktop: &Desktop,
        x: i32,
        y: i32,
        delta: i32,
    ) -> Option<(SurfaceId, i32, i32, u8, u32)> {
        self.refresh_placements(desktop);
        let target = self.surface_at_on(desktop, x, y);
        self.update_hover(x, y, target);
        let id = target?;
        let (lx, ly) = self.local(id, x, y)?;
        self.events.push((
            id,
            Event::Pointer {
                id,
                x: lx,
                y: ly,
                buttons: delta as u32,
                kind: rkos_surface::wire::POINTER_WHEEL,
            },
        ));
        Some((id, lx, ly, rkos_surface::wire::POINTER_WHEEL, delta as u32))
    }

    /// Send the queued keys of the focused surface; returns `(id, code, mods)`
    /// of the last delivered key for rate-limited logging.
    pub fn deliver_keys(&mut self, desktop: &Desktop) -> Option<(SurfaceId, u16, u8)> {
        let focused = desktop.focused_id()?;
        let index = self
            .mapped
            .iter()
            .position(|mapped| mapped.window == focused)?;
        let id = self.mapped[index].id;
        let keys = Rc::clone(&self.mapped[index].keys);
        let mut queue = core::mem::take(&mut *keys.borrow_mut());
        let mut last = None;
        for (key, pressed) in queue.drain(..) {
            let Some(code) = key_code(key) else {
                continue;
            };
            let mods = key_mods(key);
            self.events.push((
                id,
                Event::Key {
                    id,
                    code,
                    pressed,
                    mods,
                },
            ));
            last = Some((id, code, mods));
        }
        *keys.borrow_mut() = queue;
        last
    }

    /// Queue a key release for the focused surface (presses travel through
    /// `Desktop::handle_key` -> `SurfaceApp::key`).
    pub fn queue_key_release(&mut self, desktop: &Desktop, key: Key) {
        let Some(focused) = desktop.focused_id() else {
            return;
        };
        let Some(index) = self
            .mapped
            .iter()
            .position(|mapped| mapped.window == focused)
        else {
            return;
        };
        self.mapped[index].keys.borrow_mut().push((key, false));
    }

    /// CREATE_SURFACE: validate and open a DE window.
    pub fn create(
        &mut self,
        desktop: &mut Desktop,
        id: SurfaceId,
        width: u32,
        height: u32,
    ) -> bool {
        if self
            .registry
            .create(id, width, height, rkos_surface::wire::FORMAT_XRGB8888)
            .is_err()
        {
            return false;
        }
        let state = Rc::new(RefCell::new(SurfaceState {
            width,
            height,
            stride: width,
            source: None,
        }));
        let configure = Rc::new(RefCell::new(None));
        let keys = Rc::new(RefCell::new(Vec::new()));
        let app = SurfaceApp {
            title: self.client_name(id / 1000),
            state: Rc::clone(&state),
            configure: Rc::clone(&configure),
            keys: Rc::clone(&keys),
        };
        let window = desktop.open(app);
        // Tile to the right of all existing windows; wrap to a new row.
        let screen_w = self.screen.0 as i32;
        let screen_h = self.screen.1 as i32;
        let outer_w = (width as i32 + 2 * METRICS.border).min((screen_w - 32).max(64));
        let outer_h = (height as i32 + 2 * METRICS.border + METRICS.titlebar_h)
            .min((screen_h - 40 - 32).max(64));
        let gap = 8;
        let (mut tile_x, mut max_bottom) = (32, 0);
        for mapped in &self.mapped {
            if let Some(window) = desktop.window(mapped.window) {
                tile_x = tile_x.max(window.rect.right() + gap);
                max_bottom = max_bottom.max(window.rect.bottom());
            }
        }
        let mut tile_y = 80;
        if tile_x + outer_w + 32 > screen_w {
            tile_x = 32;
            tile_y = if max_bottom > 0 { max_bottom + gap } else { 80 };
        }
        let offset_x = tile_x.clamp(0, (screen_w - outer_w).max(0));
        let offset_y = tile_y.clamp(0, (screen_h - 40 - outer_h).max(0));
        desktop.set_window_rect(
            window,
            Rect::new(
                offset_x.min((self.screen.0 as i32 - outer_w - 8).max(0)),
                offset_y.min((self.screen.1 as i32 - 40 - outer_h).max(0)),
                outer_w,
                outer_h,
            ),
        );
        let placement = desktop
            .window(window)
            .map(|w| w.client_rect())
            .unwrap_or(Rect::new(0, 0, width as i32, height as i32));
        self.mapped.push(Mapped {
            id,
            window,
            app_name: self.client_name(id / 1000),
            app_state: state,
            keys,
            placement,
        });
        // No initial CONFIGURE: the client already allocated buffers for the
        // size it requested. Sending it anyway made every app discard its
        // first buffer pair (and the DE kept the old shm alive), which
        // exhausted the kernel heap with several apps.
        true
    }

    /// ATTACH with an owned copy (tests/tools).
    pub fn attach_owned(&mut self, id: SurfaceId, buffer: Buffer, pixels: Vec<u32>) -> bool {
        self.attach_pixels(id, buffer, Arc::new(pixels))
    }

    /// ATTACH: bind the (borrowed) shm pixels without copying.
    pub fn attach_pixels(
        &mut self,
        id: SurfaceId,
        buffer: Buffer,
        pixels: Arc<Vec<u32>>,
    ) -> bool {
        if let Err(error) = self.registry.attach(id, buffer) {
            let expected = self
                .registry
                .get(id)
                .map(|info| info.width.saturating_mul(4))
                .unwrap_or(0);
            rkos_log::logln!(
                "de: attach registry rejected id={id} client={} {error:?} stride={} expected={expected} size={}",
                id / 1000,
                buffer.stride,
                buffer.size
            );
            return false;
        }
        let Some(mapped) = self.mapped.iter().find(|mapped| mapped.id == id) else {
            rkos_log::logln!("de: attach unknown surface id={id}");
            return false;
        };
        let mut state = mapped.app_state.borrow_mut();
        state.stride = buffer.stride / 4;
        state.source = Some(pixels);
        rkos_log::logln!("de: attach ok id={id} client={}", id / 1000);
        true
    }

    /// Update the compositor geometry after a display-mode change.
    pub fn set_screen(&mut self, width: u32, height: u32) {
        self.screen = (width, height);
    }

    /// DAMAGE: accumulate a clipped rectangle.
    pub fn damage(&mut self, id: SurfaceId, rect: SurfaceRect) -> bool {
        self.registry.damage(id, rect).is_ok()
    }

    /// COMMIT: the client finished a frame; queue FRAME_DONE.
    pub fn commit(&mut self, id: SurfaceId) -> bool {
        if self.registry.commit(id).is_err() {
            return false;
        }
        // Per-client frame counter for the FPS overlay (one bump per frame).
        self.add_client_frame(id / 1000);
        self.events.push((id, Event::FrameDone { id }));
        true
    }

    pub fn set_title(&mut self, desktop: &mut Desktop, id: SurfaceId, title: &str) -> bool {
        if self.registry.set_title(id, title).is_err() {
            return false;
        }
        if let Some(window) = self.window_for(id) {
            if let Some(window) = desktop.window_mut(window) {
                window.app.set_title(title);
            }
        }
        true
    }

    /// DESTROY: close the window and forget the surface.
    pub fn destroy(&mut self, desktop: &mut Desktop, id: SurfaceId) -> bool {
        let Some(index) = self.mapped.iter().position(|mapped| mapped.id == id) else {
            return false;
        };
        let mapped = self.mapped.remove(index);
        desktop.close_window(mapped.window);
        if self.focus == Some(id) {
            self.focus = None;
        }
        if self.hover == Some(id) {
            self.hover = None;
        }
        let _ = self.registry.destroy(id);
        self.forget_client_frames(mapped.id / 1000);
        true
    }

    /// Apply one wire message; returns whether the DE must redraw.
    pub fn handle(&mut self, desktop: &mut Desktop, message: Message) -> bool {
        match message {
            Message::CreateSurface {
                id,
                width,
                height,
                format,
            } => {
                format == rkos_surface::wire::FORMAT_XRGB8888
                    && self.create(desktop, id, width, height)
            }
            Message::Attach { id, offset, stride } => {
                let Some(info) = self.registry.get(id) else {
                    return false;
                };
                let size = stride as usize * info.height as usize;
                let buffer = Buffer {
                    fd: 0,
                    offset,
                    stride,
                    size,
                };
                let _ = info;
                let _ = buffer;
                false
            }
            Message::Damage { id, rect } => self.damage(id, rect),
            Message::Commit { id } => self.commit(id),
            Message::Destroy { id } => self.destroy(desktop, id),
            Message::SetTitle { id, title } => self.set_title(desktop, id, &title),
            Message::RequestConfigure { id, width, height } => self
                .window_for(id)
                .map(|window| desktop.resize_window(window, width as i32, height as i32))
                .unwrap_or(false),
            Message::Hello { .. } => false,
        }
    }

    /// Turn DE focus/resize/close changes into surface events.
    pub fn sync(&mut self, desktop: &mut Desktop) -> bool {
        let mut dirty = false;
        let focused_window = desktop.focused_id();
        let mut new_focus = None;
        for mapped in &mut self.mapped {
            let Some(window) = desktop.window(mapped.window) else {
                self.events
                    .push((mapped.id, Event::Close { id: mapped.id }));
                continue;
            };
            if Some(mapped.window) == focused_window {
                new_focus = Some(mapped.id);
            }
            let client = window.client_rect();
            if client != mapped.placement {
                mapped.placement = client;
                self.events.push((
                    mapped.id,
                    Event::Configure {
                        id: mapped.id,
                        width: client.w.max(0) as u32,
                        height: client.h.max(0) as u32,
                    },
                ));
                dirty = true;
            }
        }
        if new_focus != self.focus {
            if let Some(old) = self.focus {
                self.events.push((
                    old,
                    Event::Focus {
                        id: old,
                        focused: false,
                    },
                ));
            }
            if let Some(new) = new_focus {
                self.events.push((
                    new,
                    Event::Focus {
                        id: new,
                        focused: true,
                    },
                ));
            }
            self.focus = new_focus;
            dirty = true;
        }
        dirty
    }

    /// Surface under the pointer (for `POINTER` routing).
    ///
    /// Uses the map order as a fallback z-order; the live path uses
    /// [`Self::surface_at_on`] with the WM's actual stacking order. Both are
    /// allocation-free because this runs for every pointer record.
    pub fn surface_at(&self, x: i32, y: i32) -> Option<SurfaceId> {
        self.mapped.iter().rev().find_map(|mapped| {
            let rect = mapped.placement;
            (x >= rect.x && y >= rect.y && x < rect.right() && y < rect.bottom())
                .then_some(mapped.id)
        })
    }

    pub fn focus(&self) -> Option<SurfaceId> {
        self.focus
    }

    pub fn window_for(&self, id: SurfaceId) -> Option<WindowId> {
        self.mapped
            .iter()
            .find(|mapped| mapped.id == id)
            .map(|mapped| mapped.window)
    }

    pub fn take_events(&mut self) -> Vec<(SurfaceId, Event)> {
        core::mem::take(&mut self.events)
    }

    /// Move queued events into a caller-owned buffer, reusing both `Vec`
    /// capacities. This is the per-frame path: unlike [`Self::take_events`] it
    /// does not allocate a fresh event list every frame.
    pub fn drain_events_into(&mut self, out: &mut Vec<(SurfaceId, Event)>) {
        out.clear();
        out.extend(self.events.drain(..));
    }
}

/// Rewrite the surface id inside an event to the client's local wire id.
///
/// The server stores global ids (`client * 1000 + wire`); apps only know the
/// wire id they chose in `CREATE_SURFACE`.
pub fn localize_event(wire: u32, event: Event) -> Event {
    match event {
        Event::Configure { width, height, .. } => Event::Configure {
            id: wire,
            width,
            height,
        },
        Event::Focus { focused, .. } => Event::Focus { id: wire, focused },
        Event::Key {
            code,
            pressed,
            mods,
            ..
        } => Event::Key {
            id: wire,
            code,
            pressed,
            mods,
        },
        Event::Pointer {
            x,
            y,
            buttons,
            kind,
            ..
        } => Event::Pointer {
            id: wire,
            x,
            y,
            buttons,
            kind,
        },
        Event::Close { .. } => Event::Close { id: wire },
        Event::FrameDone { .. } => Event::FrameDone { id: wire },
        other => other,
    }
}

/// Window title for a client name. Missing or uninformative names (the
/// app-framework connects as `app` before it knows its title) must not leave a
/// permanently generic title behind.
fn display_name(raw: &str) -> String {
    let unknown = raw.is_empty()
        || raw.eq_ignore_ascii_case("app")
        || raw.eq_ignore_ascii_case("rkos-app")
        || raw.eq_ignore_ascii_case("surface");
    if unknown {
        String::from("unbenannt")
    } else {
        String::from(raw)
    }
}

/// Split a global surface id into `(client, wire)`.
pub fn client_and_wire(global: u32) -> (u32, u32) {
    (global / 1000, global % 1000)
}

/// Subset of the terminal key type as a Linux key code (for `KEY` events).
///
/// Printable characters use the `0x8000 | ASCII` direct-character extension;
/// control combinations keep their historical `0x8003`/`0x800c`/`0x800d`
/// codes (see `rkos_terminal::surface::key_from_linux`).
pub fn key_code(key: Key) -> Option<u16> {
    Some(match key {
        // Printable keys use a high-bit direct-character extension; the
        // Linux keycodes below are only for non-text keys.
        Key::Char(ch) if ch.is_ascii() && !ch.is_control() => 0x8000 | ch as u16,
        Key::Interrupt => 0x8003,
        Key::CtrlL => 0x800c,
        Key::CtrlD => 0x800d,
        Key::Escape => 1,
        Key::Enter => 28,
        Key::Tab => 15,
        Key::Backspace => 14,
        Key::Up => 103,
        Key::Down => 108,
        Key::Left => 105,
        Key::Right => 106,
        Key::Delete => 111,
        Key::Home => 102,
        Key::End => 107,
        Key::PageUp => 104,
        Key::PageDown => 109,
        Key::F(n) if (1..=12).contains(&n) => match n {
            1..=10 => 59 + (n - 1) as u16,
            11 => 87,
            _ => 88,
        },
        _ => return None,
    })
}

/// Modifier bits that belong to a [`Key`] value.
///
/// The kernel already folds Shift/Ctrl into the key itself (e.g. Ctrl+C
/// arrives as [`Key::Interrupt`]); this reconstructs the bits the surface
/// clients expect. Alt is not represented by the terminal key type.
pub fn key_mods(key: Key) -> u8 {
    use rkos_surface::wire::{MOD_CTRL, MOD_SHIFT};
    match key {
        Key::Char(ch) if ch.is_ascii_uppercase() => MOD_SHIFT,
        Key::Char(ch) if is_shifted_symbol(ch) => MOD_SHIFT,
        Key::Interrupt | Key::CtrlL | Key::CtrlD => MOD_CTRL,
        _ => 0,
    }
}

/// US-layout characters that need Shift (the kernel already applies it).
fn is_shifted_symbol(ch: char) -> bool {
    matches!(
        ch,
        '!' | '@'
            | '#'
            | '$'
            | '%'
            | '^'
            | '&'
            | '*'
            | '('
            | ')'
            | '_'
            | '+'
            | '{'
            | '}'
            | '|'
            | ':'
            | '"'
            | '<'
            | '>'
            | '?'
            | '~'
    )
}
