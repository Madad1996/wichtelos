//! Surface client state machine: HELLO/WELCOME, double buffering, damage and
//! event polling.

use alloc::string::String;
use alloc::vec::Vec;

use crate::buffer::SurfaceBuffer;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
fn debug(step: &str, value: i64) {
    crate::unix::log(step, value);
}
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
fn debug(_step: &str, _value: i64) {}
use crate::transport::{Error, Fd, Shm, Transport};
use crate::wire::{self, Event};

/// Surface geometry and format negotiated with the compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceConfig {
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

struct Damage {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Connected surface client.
pub struct Client<T: Transport> {
    transport: T,
    id: u32,
    config: Option<SurfaceConfig>,
    buffers: [Option<Shm>; 2],
    active: usize,
    damage: Option<Damage>,
    /// Whether each double-buffer slot has already been attached to the DE.
    /// The DE keeps the mapping; re-sending ATTACH every frame made it map a
    /// new fd per frame and eventually exhaust its address space.
    attached: [bool; 2],
    awaiting_frame: bool,
    welcome: (u32, u32, u32),
    closed: bool,
}

impl<T: Transport> Client<T> {
    /// Send `HELLO` and wait for `WELCOME`.
    pub fn connect(transport: T, app_name: &str) -> Result<Self, Error> {
        Self::connect_with_pid(transport, app_name, 0)
    }

    /// Like [`Client::connect`], with the client PID for crash cleanup.
    pub fn connect_with_pid(
        mut transport: T,
        app_name: &str,
        pid: u32,
    ) -> Result<Self, Error> {
        debug("hello_send", 0);
        transport.send(&wire::hello(app_name, pid), None)?;
        let mut buffer = [0u8; 512];
        loop {
            let Some((len, _fd)) = transport.recv(&mut buffer)? else {
                continue;
            };
            match wire::decode_event(&buffer[..len]) {
                Some(Event::Welcome {
                    screen_w,
                    screen_h,
                    format,
                }) => {
                    debug("welcome", 0);
                    return Ok(Self {
                        transport,
                        id: 0,
                        config: None,
                        buffers: [None, None],
                        active: 0,
                        damage: None,
                        attached: [false, false],
                        awaiting_frame: false,
                        welcome: (screen_w, screen_h, format),
            closed: false,
                    });
                }
                Some(_) => continue,
                None => return Err(Error::Protocol),
            }
        }
    }

    /// Negotiated screen geometry from `WELCOME`.
    pub const fn screen(&self) -> (u32, u32, u32) {
        self.welcome
    }

    pub const fn surface_id(&self) -> u32 {
        self.id
    }

    /// True once the peer closed the connection or a transport error occurred.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Non-blocking event polling for animated apps.
    pub fn set_nonblocking(&mut self) -> Result<(), Error> {
        self.transport.set_nonblocking()
    }
    /// Blocking event polling (the default after `connect`).
    ///
    /// Animated apps use this so `poll_event` waits for the compositor's
    /// `FRAME_DONE` instead of spinning on a non-blocking socket.
    pub fn set_blocking(&mut self) -> Result<(), Error> {
        self.transport.set_blocking()
    }

    pub fn config(&self) -> Option<SurfaceConfig> {
        self.config
    }

    /// Create a surface and allocate both double buffers.
    pub fn create(&mut self, width: u32, height: u32) -> Result<(), Error> {
        self.id = 1;
        debug("create_buffers", 0);
        self.install_buffers(width, height)?;
        debug("create_send", 0);
        self.transport
            .send(&wire::create_surface(self.id, width, height, wire::FORMAT_XRGB8888), None)?;
        debug("create_ok", 0);
        Ok(())
    }

    fn install_buffers(&mut self, width: u32, height: u32) -> Result<(), Error> {
        if width == 0 || height == 0 {
            return Err(Error::Protocol);
        }
        let stride = width.saturating_mul(4);
        let len = stride as usize * height as usize;
        let mut new_buffers = [None, None];
        for slot in new_buffers.iter_mut() {
            *slot = Some(self.transport.create_shm(len)?);
        }
        for old in self.buffers.iter_mut() {
            if let Some(shm) = old.take() {
                self.transport.release_shm(shm);
            }
        }
        self.buffers = new_buffers;
        self.active = 0;
        self.attached = [false, false];
        self.config = Some(SurfaceConfig {
            width,
            height,
            format: wire::FORMAT_XRGB8888,
        });
        Ok(())
    }

    /// Writable view of the back buffer.
    pub fn buffer(&mut self) -> Result<SurfaceBuffer<'_>, Error> {
        let config = self.config.ok_or(Error::NoSurface)?;
        let shm = self.buffers[self.active].as_mut().ok_or(Error::NoSurface)?;
        let stride = config.width.saturating_mul(4);
        if shm.len < stride as usize * config.height as usize {
            return Err(Error::Io);
        }
        // SAFETY: the transport allocated `shm.len` writable bytes and the
        // geometry was validated above.
        let data = unsafe { core::slice::from_raw_parts_mut(shm.ptr, shm.len) };
        SurfaceBuffer::new(data, config.width, config.height, stride).ok_or(Error::Protocol)
    }

    /// Mark a region as changed (clipped to the surface).
    pub fn damage(&mut self, x: i32, y: i32, width: i32, height: i32) {
        let Some(config) = self.config else {
            return;
        };
        let x0 = x.max(0).min(config.width as i32);
        let y0 = y.max(0).min(config.height as i32);
        let x1 = (x + width.max(0)).max(0).min(config.width as i32);
        let y1 = (y + height.max(0)).max(0).min(config.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.damage = match self.damage.take() {
            Some(old) => {
                let x0 = old.x.min(x0);
                let y0 = old.y.min(y0);
                let x1 = (old.x + old.w).max(x1);
                let y1 = (old.y + old.h).max(y1);
                Some(Damage {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                })
            }
            None => Some(Damage {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            }),
        };
    }

    fn damage_full(&mut self) {
        self.damage = self.config.map(|config| Damage {
            x: 0,
            y: 0,
            w: config.width as i32,
            h: config.height as i32,
        });
    }

    /// Attach the current buffer, send damage and commit, then flip buffers.
    pub fn commit(&mut self) -> Result<(), Error> {
        let Some(config) = self.config else {
            return Err(Error::NoSurface);
        };
        let shm = *self.buffers[self.active].as_ref().ok_or(Error::NoSurface)?;
        let damage = self.damage.take().unwrap_or(Damage {
            x: 0,
            y: 0,
            w: config.width as i32,
            h: config.height as i32,
        });
        let stride = config.width.saturating_mul(4);
        if !self.attached[self.active] {
            debug("attach_send", shm.fd as i64);
            self.transport
                .send(&wire::attach(self.id, 0, stride), Some(shm.fd))?;
            self.attached[self.active] = true;
            debug("attach_ok", 0);
        }
        self.transport.send(
            &wire::damage(self.id, damage.x, damage.y, damage.w, damage.h),
            None,
        )?;
        self.transport.send(&wire::commit(self.id), None)?;
        self.active ^= 1;
        self.awaiting_frame = true;
        Ok(())
    }

    pub const fn frame_pending(&self) -> bool {
        self.awaiting_frame
    }

    /// Poll one event. `CONFIGURE` for our id resizes the buffers first.
    pub fn poll_event(&mut self) -> Result<Option<Event>, Error> {
        debug("poll_wait", 0);
        let mut buffer = [0u8; 512];
        let received = match self.transport.recv(&mut buffer) {
            Ok(value) => value,
            Err(error) => {
                self.closed = true;
                return Err(error);
            }
        };
        let Some((len, _fd)) = received else {
            return Ok(None);
        };
        debug("poll_data", len as i64);
        let Some(event) = wire::decode_event(&buffer[..len]) else {
            // Unknown/short message: ignore instead of killing the app.
            return Ok(None);
        };
        match &event {
            Event::FrameDone { id } if *id == self.id => self.awaiting_frame = false,
            Event::Configure { id, width, height } if *id == self.id => {
                // Only reallocate for a real size change; a duplicate
                // CONFIGURE with the current geometry would leak the previous
                // shm pair while the compositor still holds its attach.
                let current = self.config.map(|config| (config.width, config.height));
                if current != Some((*width, *height)) {
                    self.install_buffers(*width, *height)?;
                    self.damage_full();
                }
            }
            _ => {}
        }
        Ok(Some(event))
    }

    /// Ask for a new size (the compositor decides via `CONFIGURE`).
    pub fn request_configure(&mut self, width: u32, height: u32) -> Result<(), Error> {
        self.transport
            .send(&wire::request_configure(self.id, width, height), None)
    }

    pub fn set_title(&mut self, title: &str) -> Result<(), Error> {
        self.transport.send(&wire::set_title(self.id, title), None)
    }

    pub fn destroy(&mut self) -> Result<(), Error> {
        let result = if self.id != 0 {
            self.transport.send(&wire::destroy(self.id), None)
        } else {
            Ok(())
        };
        for shm in self.buffers.iter_mut().flatten() {
            self.transport.release_shm(*shm);
        }
        self.buffers = [None, None];
        self.attached = [false, false];
        self.config = None;
        result
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }
}

impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.destroy();
    }
}

/// Convenience constructor for byte-oriented mock transports.
pub fn connect_mock<T: Transport>(transport: T, app_name: &str) -> Result<Client<T>, Error> {
    Client::connect(transport, app_name)
}

/// Keep this module's `String`/`Vec` imports used in no-alloc builds.
#[allow(dead_code)]
fn _keep_alloc(_: String, _: Vec<u8>, _: Fd) {}
