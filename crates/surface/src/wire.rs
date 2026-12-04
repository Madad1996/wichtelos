//! Wire format: 8-byte header (`u16 type`, `u16 flags`, `u32 len`) + payload.

use alloc::string::String;
use alloc::vec::Vec;

pub const HEADER_LEN: usize = 8;
/// Upper bound for one message payload; bounds allocation and rejects garbage.
pub const MAX_PAYLOAD: usize = 4096;

pub const TYPE_HELLO: u16 = 0x01;
pub const TYPE_CREATE_SURFACE: u16 = 0x10;
pub const TYPE_ATTACH: u16 = 0x11;
pub const TYPE_DAMAGE: u16 = 0x12;
pub const TYPE_COMMIT: u16 = 0x13;
pub const TYPE_DESTROY: u16 = 0x14;
pub const TYPE_SET_TITLE: u16 = 0x15;
pub const TYPE_REQUEST_CONFIGURE: u16 = 0x16;
pub const TYPE_WELCOME: u16 = 0x80;
pub const TYPE_CONFIGURE: u16 = 0x81;
pub const TYPE_FOCUS: u16 = 0x82;
pub const TYPE_KEY: u16 = 0x83;
pub const TYPE_POINTER: u16 = 0x84;
pub const TYPE_CLOSE: u16 = 0x85;
pub const TYPE_FRAME_DONE: u16 = 0x86;

pub const PROTOCOL_VERSION: u16 = 1;
pub const FORMAT_XRGB8888: u32 = 0;
pub const MAX_NAME: usize = 64;
pub const MAX_TITLE: usize = 256;

/// `Event::Pointer.kind`: pointer moved inside the surface.
pub const POINTER_MOVE: u8 = 0;
/// `Event::Pointer.kind`: pointer entered the surface (local coordinates).
pub const POINTER_ENTER: u8 = 1;
/// `Event::Pointer.kind`: pointer left the surface.
pub const POINTER_LEAVE: u8 = 2;
/// `Event::Pointer.kind`: button transition; `buttons` is a bitmask.
pub const POINTER_BUTTON: u8 = 3;
/// `Event::Pointer.kind`: wheel; `buttons` carries the sign-extended delta.
pub const POINTER_WHEEL: u8 = 4;

/// Button bit for the left pointer button.
pub const BUTTON_LEFT: u32 = 1;
/// Button bit for the right pointer button.
pub const BUTTON_RIGHT: u32 = 2;
/// Button bit for the middle pointer button.
pub const BUTTON_MIDDLE: u32 = 4;

/// `Event::Key.mods` bits (same as `rkos_terminal::surface`).
pub const MOD_SHIFT: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_CTRL: u8 = 4;

/// A rectangle in surface/window coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub const fn right(&self) -> i32 {
        self.x.saturating_add(self.w as i32)
    }

    pub const fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h as i32)
    }

    /// Intersection with another rectangle (`None` when disjoint).
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            None
        } else {
            Some(Rect::new(x, y, (right - x) as u32, (bottom - y) as u32))
        }
    }

    /// Smallest rectangle containing both operands.
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::new(x, y, (right - x) as u32, (bottom - y) as u32)
    }

    /// Clip to a surface of `width` x `height` pixels.
    pub fn clip(&self, width: u32, height: u32) -> Option<Rect> {
        self.intersect(&Rect::new(0, 0, width, height))
    }
}

/// Client -> compositor messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Hello {
        version: u16,
        name: String,
        /// PID of the client process (0 when the client does not know it).
        /// The compositor uses it to close the windows of a crashed app.
        pid: u32,
    },
    CreateSurface {
        id: u32,
        width: u32,
        height: u32,
        format: u32,
    },
    /// The fd itself travels via `SCM_RIGHTS`, not in the payload.
    Attach {
        id: u32,
        offset: u32,
        stride: u32,
    },
    Damage {
        id: u32,
        rect: Rect,
    },
    Commit {
        id: u32,
    },
    Destroy {
        id: u32,
    },
    SetTitle {
        id: u32,
        title: String,
    },
    RequestConfigure {
        id: u32,
        width: u32,
        height: u32,
    },
}

/// Compositor -> client messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Welcome {
        screen_w: u32,
        screen_h: u32,
        format: u32,
    },
    Configure {
        id: u32,
        width: u32,
        height: u32,
    },
    Focus {
        id: u32,
        focused: bool,
    },
    Key {
        id: u32,
        code: u16,
        pressed: bool,
        mods: u8,
    },
    Pointer {
        id: u32,
        x: i32,
        y: i32,
        buttons: u32,
        kind: u8,
    },
    Close {
        id: u32,
    },
    FrameDone {
        id: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Fewer bytes than the header or the announced payload.
    Truncated,
    /// `len` exceeds [`MAX_PAYLOAD`].
    TooLarge,
    /// Unknown message type.
    UnknownType(u16),
    /// Payload does not have the exact layout for the type.
    BadPayload,
}

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        let kind = match self {
            Message::Hello { version, name, pid } => {
                put_u16(&mut payload, *version);
                put_str(&mut payload, name, MAX_NAME);
                put_u32(&mut payload, *pid);
                TYPE_HELLO
            }
            Message::CreateSurface {
                id,
                width,
                height,
                format,
            } => {
                put_u32(&mut payload, *id);
                put_u32(&mut payload, *width);
                put_u32(&mut payload, *height);
                put_u32(&mut payload, *format);
                TYPE_CREATE_SURFACE
            }
            Message::Attach { id, offset, stride } => {
                put_u32(&mut payload, *id);
                put_u32(&mut payload, *offset);
                put_u32(&mut payload, *stride);
                TYPE_ATTACH
            }
            Message::Damage { id, rect } => {
                put_u32(&mut payload, *id);
                put_i32(&mut payload, rect.x);
                put_i32(&mut payload, rect.y);
                put_u32(&mut payload, rect.w);
                put_u32(&mut payload, rect.h);
                TYPE_DAMAGE
            }
            Message::Commit { id } => {
                put_u32(&mut payload, *id);
                TYPE_COMMIT
            }
            Message::Destroy { id } => {
                put_u32(&mut payload, *id);
                TYPE_DESTROY
            }
            Message::SetTitle { id, title } => {
                put_u32(&mut payload, *id);
                put_str(&mut payload, title, MAX_TITLE);
                TYPE_SET_TITLE
            }
            Message::RequestConfigure { id, width, height } => {
                put_u32(&mut payload, *id);
                put_u32(&mut payload, *width);
                put_u32(&mut payload, *height);
                TYPE_REQUEST_CONFIGURE
            }
        };
        wrap(kind, &payload)
    }
}

impl Event {
    /// Encode into a fresh `Vec` (client-side convenience).
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.encode_into(&mut bytes);
        bytes
    }

    /// Encode into an existing buffer, clearing it first.
    ///
    /// The DE process uses this with a per-client reusable `Vec`; the bump
    /// allocator never frees, so allocating a fresh message per COMMIT/FOCUS
    /// would drain the heap.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(&[0u8; HEADER_LEN]);
        let kind = match self {
            Event::Welcome {
                screen_w,
                screen_h,
                format,
            } => {
                put_u32(out, *screen_w);
                put_u32(out, *screen_h);
                put_u32(out, *format);
                TYPE_WELCOME
            }
            Event::Configure { id, width, height } => {
                put_u32(out, *id);
                put_u32(out, *width);
                put_u32(out, *height);
                TYPE_CONFIGURE
            }
            Event::Focus { id, focused } => {
                put_u32(out, *id);
                out.push(*focused as u8);
                TYPE_FOCUS
            }
            Event::Key {
                id,
                code,
                pressed,
                mods,
            } => {
                put_u32(out, *id);
                put_u16(out, *code);
                out.push(*pressed as u8);
                out.push(*mods);
                TYPE_KEY
            }
            Event::Pointer {
                id,
                x,
                y,
                buttons,
                kind,
            } => {
                put_u32(out, *id);
                put_i32(out, *x);
                put_i32(out, *y);
                put_u32(out, *buttons);
                out.push(*kind);
                TYPE_POINTER
            }
            Event::Close { id } => {
                put_u32(out, *id);
                TYPE_CLOSE
            }
            Event::FrameDone { id } => {
                put_u32(out, *id);
                TYPE_FRAME_DONE
            }
        };
        let payload_len = out.len() - HEADER_LEN;
        out[0..2].copy_from_slice(&kind.to_le_bytes());
        out[4..8].copy_from_slice(&(payload_len as u32).to_le_bytes());
    }
}

/// Decode one client message (unknown types are an error the server ignores).
pub fn decode_message(bytes: &[u8]) -> Result<Message, ParseError> {
    let (kind, payload) = split(bytes)?;
    let mut r = Reader::new(payload);
    let message = match kind {
        TYPE_HELLO => Message::Hello {
            version: r.u16()?,
            name: r.string(MAX_NAME)?,
            // Optional: older clients end the payload after the name.
            pid: r.u32().unwrap_or(0),
        },
        TYPE_CREATE_SURFACE => Message::CreateSurface {
            id: r.u32()?,
            width: r.u32()?,
            height: r.u32()?,
            format: r.u32()?,
        },
        TYPE_ATTACH => Message::Attach {
            id: r.u32()?,
            offset: r.u32()?,
            stride: r.u32()?,
        },
        TYPE_DAMAGE => Message::Damage {
            id: r.u32()?,
            rect: Rect::new(r.i32()?, r.i32()?, r.u32()?, r.u32()?),
        },
        TYPE_COMMIT => Message::Commit { id: r.u32()? },
        TYPE_DESTROY => Message::Destroy { id: r.u32()? },
        TYPE_SET_TITLE => Message::SetTitle {
            id: r.u32()?,
            title: r.string(MAX_TITLE)?,
        },
        TYPE_REQUEST_CONFIGURE => Message::RequestConfigure {
            id: r.u32()?,
            width: r.u32()?,
            height: r.u32()?,
        },
        other => return Err(ParseError::UnknownType(other)),
    };
    Ok(message)
}

/// Decode one compositor event.
pub fn decode_event(bytes: &[u8]) -> Result<Event, ParseError> {
    let (kind, payload) = split(bytes)?;
    let mut r = Reader::new(payload);
    let event = match kind {
        TYPE_WELCOME => Event::Welcome {
            screen_w: r.u32()?,
            screen_h: r.u32()?,
            format: r.u32()?,
        },
        TYPE_CONFIGURE => Event::Configure {
            id: r.u32()?,
            width: r.u32()?,
            height: r.u32()?,
        },
        TYPE_FOCUS => Event::Focus {
            id: r.u32()?,
            focused: r.u8()? != 0,
        },
        TYPE_KEY => Event::Key {
            id: r.u32()?,
            code: r.u16()?,
            pressed: r.u8()? != 0,
            mods: r.u8()?,
        },
        TYPE_POINTER => Event::Pointer {
            id: r.u32()?,
            x: r.i32()?,
            y: r.i32()?,
            buttons: r.u32()?,
            kind: r.u8()?,
        },
        TYPE_CLOSE => Event::Close { id: r.u32()? },
        TYPE_FRAME_DONE => Event::FrameDone { id: r.u32()? },
        other => return Err(ParseError::UnknownType(other)),
    };
    Ok(event)
}

/// Header + payload, with `len` written last.
fn wrap(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_LEN + payload.len());
    put_u16(&mut bytes, kind);
    put_u16(&mut bytes, 0);
    put_u32(&mut bytes, payload.len() as u32);
    bytes.extend_from_slice(payload);
    bytes
}

fn split(bytes: &[u8]) -> Result<(u16, &[u8]), ParseError> {
    if bytes.len() < HEADER_LEN {
        return Err(ParseError::Truncated);
    }
    let kind = u16::from_le_bytes([bytes[0], bytes[1]]);
    let len = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes")) as usize;
    if len > MAX_PAYLOAD {
        return Err(ParseError::TooLarge);
    }
    let payload = bytes
        .get(HEADER_LEN..HEADER_LEN + len)
        .ok_or(ParseError::Truncated)?;
    Ok((kind, payload))
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// `u16 len` + UTF-8 bytes, truncated to `limit` on a char boundary.
fn put_str(out: &mut Vec<u8>, text: &str, limit: usize) {
    let mut end = text.len().min(limit);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    put_u16(out, end as u16);
    out.extend_from_slice(&text.as_bytes()[..end]);
}

struct Reader<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], ParseError> {
        let end = self
            .cursor
            .checked_add(count)
            .ok_or(ParseError::Truncated)?;
        let slice = self
            .bytes
            .get(self.cursor..end)
            .ok_or(ParseError::Truncated)?;
        self.cursor = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ParseError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ParseError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect("2")))
    }

    fn u32(&mut self) -> Result<u32, ParseError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4")))
    }

    fn i32(&mut self) -> Result<i32, ParseError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().expect("4")))
    }

    /// `u16 len` + UTF-8 bytes.
    fn string(&mut self, limit: usize) -> Result<String, ParseError> {
        let len = self.u16()? as usize;
        if len > limit {
            return Err(ParseError::BadPayload);
        }
        let bytes = self.take(len)?;
        let text = core::str::from_utf8(bytes).map_err(|_| ParseError::BadPayload)?;
        Ok(String::from(text))
    }
}
