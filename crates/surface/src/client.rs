//! Client-side surface API (used by apps such as Scribe/Daedalus).

use alloc::string::String;

use crate::wire::{decode_event, Event, Message, Rect};

/// Byte transport to the compositor. The compositor binary implements this on
/// top of the AF_UNIX socket; tests implement it in memory.
pub trait Transport {
    fn send(&mut self, bytes: &[u8]) -> bool;
    /// Send with an fd via `SCM_RIGHTS` (ATTACH).
    fn send_with_fd(&mut self, bytes: &[u8], fd: i32) -> bool {
        let _ = (bytes, fd);
        false
    }
    /// Receive one message into `buffer`; `None` when nothing is pending.
    fn recv(&mut self, buffer: &mut [u8]) -> Option<usize>;
}

/// A connected app with one surface.
///
/// ```text
/// let mut surface = Surface::connect(transport, "my-app");
/// let id = surface.create(200, 120);
/// surface.attach(fd, 0, 800);
/// surface.damage(Rect::new(0, 0, 200, 120));
/// surface.commit();
/// while let Some(event) = surface.poll_event() { /* KEY, FOCUS, ... */ }
/// ```
pub struct Surface<T: Transport> {
    transport: T,
    id: u32,
    next_id: u32,
}

impl<T: Transport> Surface<T> {
    /// Send `HELLO` and prepare the first surface id.
    pub fn connect(transport: T, app_name: &str) -> Self {
        Self::connect_with_pid(transport, app_name, 0)
    }

    /// Like [`Surface::connect`], with the client PID for crash cleanup.
    pub fn connect_with_pid(mut transport: T, app_name: &str, pid: u32) -> Self {
        let hello = Message::Hello {
            version: crate::wire::PROTOCOL_VERSION,
            name: String::from(app_name),
            pid,
        };
        let _ = transport.send(&hello.encode());
        Self {
            transport,
            id: 0,
            next_id: 1,
        }
    }

    /// Create a surface (`CREATE_SURFACE`) and make it the active one.
    pub fn create(&mut self, width: u32, height: u32) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let message = Message::CreateSurface {
            id,
            width,
            height,
            format: crate::wire::FORMAT_XRGB8888,
        };
        let _ = self.transport.send(&message.encode());
        self.id = id;
        id
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Attach the shared buffer (fd passed out of band).
    pub fn attach(&mut self, fd: i32, offset: u32, stride: u32) {
        let message = Message::Attach {
            id: self.id,
            offset,
            stride,
        };
        let _ = self.transport.send_with_fd(&message.encode(), fd);
    }

    pub fn damage(&mut self, rect: Rect) {
        let message = Message::Damage { id: self.id, rect };
        let _ = self.transport.send(&message.encode());
    }

    pub fn commit(&mut self) {
        let message = Message::Commit { id: self.id };
        let _ = self.transport.send(&message.encode());
    }

    pub fn destroy(&mut self) {
        let message = Message::Destroy { id: self.id };
        let _ = self.transport.send(&message.encode());
    }

    pub fn set_title(&mut self, title: &str) {
        let message = Message::SetTitle {
            id: self.id,
            title: String::from(title),
        };
        let _ = self.transport.send(&message.encode());
    }

    pub fn request_configure(&mut self, width: u32, height: u32) {
        let message = Message::RequestConfigure {
            id: self.id,
            width,
            height,
        };
        let _ = self.transport.send(&message.encode());
    }

    /// Next compositor event (`WELCOME`, `KEY`, `FOCUS`, `CONFIGURE`, ...).
    pub fn poll_event(&mut self) -> Option<Event> {
        let mut buffer = [0u8; crate::wire::HEADER_LEN + crate::wire::MAX_PAYLOAD];
        let len = self.transport.recv(&mut buffer)?;
        decode_event(&buffer[..len]).ok()
    }

    /// Access the transport (e.g. to watch the socket).
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

/// Re-export so apps can name the rectangle/damage type.
pub type DamageRect = Rect;
