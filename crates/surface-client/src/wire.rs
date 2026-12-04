//! Message encoding/decoding for the mini surface protocol.

use alloc::string::String;
use alloc::vec::Vec;

/// Header size in bytes.
pub const HEADER_LEN: usize = 8;
/// Protocol version sent in `HELLO`.
pub const PROTO_VERSION: u16 = 1;
/// Pixel format code for XRGB8888.
pub const FORMAT_XRGB8888: u32 = 0;

// Client -> compositor
pub const HELLO: u16 = 0x01;
pub const CREATE_SURFACE: u16 = 0x10;
pub const ATTACH: u16 = 0x11;
pub const DAMAGE: u16 = 0x12;
pub const COMMIT: u16 = 0x13;
pub const DESTROY: u16 = 0x14;
pub const SET_TITLE: u16 = 0x15;
pub const REQUEST_CONFIGURE: u16 = 0x16;

// Compositor -> client
pub const WELCOME: u16 = 0x80;
pub const CONFIGURE: u16 = 0x81;
pub const FOCUS: u16 = 0x82;
pub const KEY: u16 = 0x83;
pub const POINTER: u16 = 0x84;
pub const CLOSE: u16 = 0x85;
pub const FRAME_DONE: u16 = 0x86;

/// Pointer event kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Move,
    Enter,
    Leave,
    Button,
    Wheel,
}

/// One decoded compositor event.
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
        kind: PointerKind,
    },
    Close {
        id: u32,
    },
    FrameDone {
        id: u32,
    },
    Unknown(u16),
    Empty,
}

/// Append an 8-byte header and payload.
pub fn message(ty: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&ty.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// `HELLO { version, name, pid }`.
///
/// `pid` lets the compositor close this app's windows when its process dies
/// (a crashed app leaves no clean `DESTROY` behind). Pass 0 when unknown.
pub fn hello(name: &str, pid: u32) -> Vec<u8> {
    let name = &name.as_bytes()[..name.len().min(255)];
    let mut payload = Vec::with_capacity(8 + name.len());
    payload.extend_from_slice(&PROTO_VERSION.to_le_bytes());
    payload.extend_from_slice(&(name.len() as u16).to_le_bytes());
    payload.extend_from_slice(name);
    payload.extend_from_slice(&pid.to_le_bytes());
    message(HELLO, &payload)
}

/// `CREATE_SURFACE { id, w, h, format }`.
pub fn create_surface(id: u32, width: u32, height: u32, format: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    for value in [id, width, height, format] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    message(CREATE_SURFACE, &payload)
}

/// `ATTACH { id, offset, stride }`.
///
/// The fd travels only through `SCM_RIGHTS`, matching the compositor's
/// `rkos-surface` wire implementation (the spec text mentions an fd field, but
/// the running server expects it out of band).
pub fn attach(id: u32, offset: u32, stride: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(12);
    payload.extend_from_slice(&id.to_le_bytes());
    payload.extend_from_slice(&offset.to_le_bytes());
    payload.extend_from_slice(&stride.to_le_bytes());
    message(ATTACH, &payload)
}

/// `DAMAGE { id, x, y, w, h }`.
pub fn damage(id: u32, x: i32, y: i32, width: i32, height: i32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(20);
    payload.extend_from_slice(&id.to_le_bytes());
    for value in [x, y, width, height] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    message(DAMAGE, &payload)
}

/// `COMMIT { id }`.
pub fn commit(id: u32) -> Vec<u8> {
    message(COMMIT, &id.to_le_bytes())
}

/// `DESTROY { id }`.
pub fn destroy(id: u32) -> Vec<u8> {
    message(DESTROY, &id.to_le_bytes())
}

/// `SET_TITLE { id, title }`.
pub fn set_title(id: u32, title: &str) -> Vec<u8> {
    let title = &title.as_bytes()[..title.len().min(255)];
    let mut payload = Vec::with_capacity(6 + title.len());
    payload.extend_from_slice(&id.to_le_bytes());
    payload.extend_from_slice(&(title.len() as u16).to_le_bytes());
    payload.extend_from_slice(title);
    message(SET_TITLE, &payload)
}

/// `REQUEST_CONFIGURE { id, w, h }`.
pub fn request_configure(id: u32, width: u32, height: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(12);
    payload.extend_from_slice(&id.to_le_bytes());
    payload.extend_from_slice(&width.to_le_bytes());
    payload.extend_from_slice(&height.to_le_bytes());
    message(REQUEST_CONFIGURE, &payload)
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?))
}

fn short(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?))
}

fn signed(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?))
}

/// Decode one compositor message (header + payload).
pub fn decode_event(bytes: &[u8]) -> Option<Event> {
    if bytes.len() < HEADER_LEN {
        return None;
    }
    let ty = u16::from_le_bytes(bytes[0..2].try_into().ok()?);
    let len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let payload = bytes.get(HEADER_LEN..HEADER_LEN + len)?;
    Some(match ty {
        WELCOME if payload.len() >= 12 => Event::Welcome {
            screen_w: word(payload, 0)?,
            screen_h: word(payload, 4)?,
            format: word(payload, 8)?,
        },
        CONFIGURE if payload.len() >= 12 => Event::Configure {
            id: word(payload, 0)?,
            width: word(payload, 4)?,
            height: word(payload, 8)?,
        },
        FOCUS if payload.len() >= 5 => Event::Focus {
            id: word(payload, 0)?,
            focused: payload[4] != 0,
        },
        KEY if payload.len() >= 8 => Event::Key {
            id: word(payload, 0)?,
            code: short(payload, 4)?,
            pressed: payload[6] != 0,
            mods: payload[7],
        },
        // Payload: id u32 | x i32 | y i32 | buttons u32 | kind u8 = 17 B.
        POINTER if payload.len() >= 17 => Event::Pointer {
            id: word(payload, 0)?,
            x: signed(payload, 4)?,
            y: signed(payload, 8)?,
            buttons: word(payload, 12)?,
            kind: match payload[16] {
                0 => PointerKind::Move,
                1 => PointerKind::Enter,
                2 => PointerKind::Leave,
                3 => PointerKind::Button,
                4 => PointerKind::Wheel,
                _ => PointerKind::Move,
            },
        },
        CLOSE if payload.len() >= 4 => Event::Close {
            id: word(payload, 0)?,
        },
        FRAME_DONE if payload.len() >= 4 => Event::FrameDone {
            id: word(payload, 0)?,
        },
        other => Event::Unknown(other),
    })
}

/// Parse a client message header/payload for mock servers/tests.
pub fn client_message(bytes: &[u8]) -> Option<(u16, &[u8])> {
    if bytes.len() < HEADER_LEN {
        return None;
    }
    let ty = u16::from_le_bytes(bytes[0..2].try_into().ok()?);
    let len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    Some((ty, bytes.get(HEADER_LEN..HEADER_LEN + len)?))
}

/// Read helpers for tests/servers.
pub fn payload_u32(payload: &[u8], offset: usize) -> Option<u32> {
    word(payload, offset)
}

pub fn payload_i32(payload: &[u8], offset: usize) -> Option<i32> {
    signed(payload, offset)
}

pub fn payload_u16(payload: &[u8], offset: usize) -> Option<u16> {
    short(payload, offset)
}

pub fn payload_str(payload: &[u8], offset: usize, len: usize) -> Option<String> {
    core::str::from_utf8(payload.get(offset..offset + len)?)
        .ok()
        .map(String::from)
}
