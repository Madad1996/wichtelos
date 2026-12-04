//! Surface protocol tests: wire format, registry, damage, routing, client API.

use std::collections::VecDeque;

use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_surface::client::{Surface, Transport};
use rkos_surface::registry::{Buffer, Registry, RegistryError};
use rkos_surface::route::{key_target, surface_at};
use rkos_surface::wire::{
    decode_event, decode_message, Event, Message, ParseError, Rect, MAX_NAME, MAX_PAYLOAD,
    TYPE_HELLO,
};
use rkos_surface::{blit_damage, wire};

// ---------------------------------------------------------------------------
// Wire format
// ---------------------------------------------------------------------------

fn client_messages() -> Vec<Message> {
    vec![
        Message::Hello {
            version: 1,
            name: String::from("surface-test"),
            pid: 42,
        },
        Message::CreateSurface {
            id: 7,
            width: 200,
            height: 120,
            format: 0,
        },
        Message::Attach {
            id: 7,
            offset: 0,
            stride: 800,
        },
        Message::Damage {
            id: 7,
            rect: Rect::new(-5, 10, 40, 20),
        },
        Message::Commit { id: 7 },
        Message::Destroy { id: 7 },
        Message::SetTitle {
            id: 7,
            title: String::from("surface-test"),
        },
        Message::RequestConfigure {
            id: 7,
            width: 320,
            height: 200,
        },
    ]
}

fn server_events() -> Vec<Event> {
    vec![
        Event::Welcome {
            screen_w: 1024,
            screen_h: 768,
            format: 0,
        },
        Event::Configure {
            id: 7,
            width: 320,
            height: 200,
        },
        Event::Focus {
            id: 7,
            focused: true,
        },
        Event::Key {
            id: 7,
            code: 88,
            pressed: true,
            mods: 0,
        },
        Event::Pointer {
            id: 7,
            x: 12,
            y: -3,
            buttons: 1,
            kind: 2,
        },
        Event::Close { id: 7 },
        Event::FrameDone { id: 7 },
    ]
}

#[test]
fn all_client_messages_roundtrip() {
    for message in client_messages() {
        let bytes = message.encode();
        assert!(bytes.len() >= wire::HEADER_LEN);
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len() - 8
        );
        assert_eq!(decode_message(&bytes).unwrap(), message);
    }
}

#[test]
fn all_server_events_roundtrip() {
    for event in server_events() {
        let bytes = event.encode();
        assert_eq!(decode_event(&bytes).unwrap(), event);
    }
}

#[test]
fn event_encode_into_reuses_a_buffer_and_matches_encode() {
    let mut buffer = Vec::new();
    for event in server_events() {
        event.encode_into(&mut buffer);
        assert_eq!(buffer, event.encode());
        // A dirty, larger buffer must be cleared completely by encode_into.
        buffer.extend_from_slice(&[0xaa; 32]);
        event.encode_into(&mut buffer);
        assert_eq!(buffer, event.encode());
    }
}

#[test]
fn truncated_and_oversized_messages_are_rejected() {
    assert_eq!(decode_message(&[]), Err(ParseError::Truncated));
    assert_eq!(decode_message(&[0u8; 4]), Err(ParseError::Truncated));

    // Header announces a payload that is not there.
    let mut bytes = vec![TYPE_HELLO as u8, 0, 0, 0, 10, 0, 0];
    bytes.extend_from_slice(&[0u8; 2]);
    assert_eq!(decode_message(&bytes), Err(ParseError::Truncated));

    // Payload length above the hard limit.
    let mut huge = vec![TYPE_HELLO as u8, 0, 0, 0];
    huge.extend_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
    assert_eq!(decode_message(&huge), Err(ParseError::TooLarge));

    // Unknown type, bad UTF-8, and an overlong name.
    let unknown = vec![0xEE, 0x00, 0, 0, 0, 0, 0, 0];
    assert_eq!(decode_message(&unknown), Err(ParseError::UnknownType(0xEE)));

    // HELLO with a 1-byte name that is not UTF-8.
    let mut bad_utf8 = vec![TYPE_HELLO as u8, 0, 0, 0, 5, 0, 0, 0];
    bad_utf8.extend_from_slice(&1u16.to_le_bytes());
    bad_utf8.extend_from_slice(&1u16.to_le_bytes());
    bad_utf8.push(0xFF);
    assert_eq!(decode_message(&bad_utf8), Err(ParseError::BadPayload));

    // HELLO whose name exceeds MAX_NAME.
    let mut too_long = vec![TYPE_HELLO as u8, 0, 0, 0, 0, 0, 0, 0];
    too_long.extend_from_slice(&1u16.to_le_bytes());
    too_long.extend_from_slice(&((MAX_NAME as u16 + 1).to_le_bytes()));
    too_long.extend_from_slice(&vec![b'a'; MAX_NAME + 1]);
    too_long[4..8].copy_from_slice(&((2 + 2 + MAX_NAME + 1) as u32).to_le_bytes());
    assert_eq!(decode_message(&too_long), Err(ParseError::BadPayload));
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

#[test]
fn registry_rejects_duplicates_and_invalid_input() {
    let mut registry = Registry::new();
    registry.create(1, 200, 120, 0).unwrap();
    assert_eq!(
        registry.create(1, 200, 120, 0),
        Err(RegistryError::DuplicateId)
    );
    assert_eq!(
        registry.create(2, 0, 120, 0),
        Err(RegistryError::InvalidSize)
    );
    assert_eq!(
        registry.create(3, 5000, 120, 0),
        Err(RegistryError::InvalidSize)
    );
    assert_eq!(
        registry.create(4, 200, 120, 9),
        Err(RegistryError::InvalidFormat)
    );
    assert_eq!(
        registry.attach(
            1,
            Buffer {
                fd: 5,
                offset: 0,
                stride: 799,
                size: 100_000
            }
        ),
        Err(RegistryError::InvalidStride)
    );
    assert_eq!(
        registry.attach(
            1,
            Buffer {
                fd: 5,
                offset: 0,
                stride: 800,
                size: 100
            }
        ),
        Err(RegistryError::BufferTooSmall)
    );
    assert_eq!(
        registry.attach(
            9,
            Buffer {
                fd: 5,
                offset: 0,
                stride: 800,
                size: 100_000
            }
        ),
        Err(RegistryError::UnknownId)
    );
    registry
        .attach(
            1,
            Buffer {
                fd: 5,
                offset: 0,
                stride: 800,
                size: 96_000,
            },
        )
        .unwrap();
    assert!(registry.get(1).unwrap().buffer.is_some());
}

#[test]
fn damage_is_clipped_and_united() {
    let mut registry = Registry::new();
    registry.create(1, 200, 100, 0).unwrap();
    registry
        .attach(
            1,
            Buffer {
                fd: 3,
                offset: 0,
                stride: 800,
                size: 80_000,
            },
        )
        .unwrap();

    registry.damage(1, Rect::new(-10, -10, 100, 100)).unwrap();
    assert_eq!(registry.get(1).unwrap().damage, Rect::new(0, 0, 90, 90));
    registry.damage(1, Rect::new(150, 50, 100, 100)).unwrap();
    assert_eq!(registry.get(1).unwrap().damage, Rect::new(0, 0, 200, 100));
    let damage = registry.commit(1).unwrap();
    assert_eq!(damage, Rect::new(0, 0, 200, 100));
    assert_eq!(registry.get(1).unwrap().damage, Rect::default());
    // Nothing damaged since the last commit -> empty commit.
    assert_eq!(registry.commit(1).unwrap(), Rect::default());
}

#[test]
fn commit_requires_a_buffer_and_destroy_removes() {
    let mut registry = Registry::new();
    registry.create(1, 10, 10, 0).unwrap();
    assert_eq!(registry.commit(1), Err(RegistryError::BufferMissing));
    registry.destroy(1).unwrap();
    assert_eq!(registry.destroy(1), Err(RegistryError::UnknownId));
    assert_eq!(registry.commit(1), Err(RegistryError::UnknownId));
    assert!(registry.is_empty());
}

#[test]
fn titles_are_truncated_safely() {
    let mut registry = Registry::new();
    registry.create(1, 10, 10, 0).unwrap();
    let long = "ö".repeat(400);
    registry.set_title(1, &long).unwrap();
    let title = &registry.get(1).unwrap().title;
    assert!(title.len() <= wire::MAX_TITLE);
    assert!(title.is_char_boundary(title.len()));
}

// ---------------------------------------------------------------------------
// Damage compositing
// ---------------------------------------------------------------------------

struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize, fill: Color) -> Self {
        let mut backing = vec![fill.to_rgb32(); width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns width*height u32 and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid geometry");
        Self { backing, fb }
    }

    fn pixel(&self, x: i32, y: i32) -> Color {
        self.fb.get_pixel(x, y).expect("inside")
    }
}

#[test]
fn blit_copies_only_the_damage_region() {
    let mut off = Offscreen::new(320, 200, Color::hex(0x101010));
    let red = Color::hex(0xff0000).to_rgb32();
    let pixels = vec![red; 100 * 60];
    let copied = blit_damage(
        &mut off.fb,
        (50, 40),
        100,
        60,
        100,
        &pixels,
        Rect::new(10, 20, 30, 10),
    );
    assert_eq!(copied, 30 * 10);
    assert_eq!(off.pixel(50 + 10, 40 + 20), Color::hex(0xff0000));
    assert_eq!(off.pixel(50 + 39, 40 + 29), Color::hex(0xff0000));
    // Outside the damage nothing changed.
    assert_eq!(off.pixel(50 + 9, 40 + 20), Color::hex(0x101010));
    assert_eq!(off.pixel(50 + 40, 40 + 20), Color::hex(0x101010));
    assert_eq!(off.pixel(50 + 10, 40 + 19), Color::hex(0x101010));
}

#[test]
fn blit_clips_to_the_surface_and_handles_negative_origins() {
    let mut off = Offscreen::new(64, 64, Color::BLACK);
    let white = Color::WHITE.to_rgb32();
    let pixels = vec![white; 20 * 20];
    // Damage larger than the surface, destination partially off-screen.
    let copied = blit_damage(
        &mut off.fb,
        (-5, -5),
        20,
        20,
        20,
        &pixels,
        Rect::new(-100, -100, 500, 500),
    );
    assert_eq!(copied, 15 * 15);
    assert_eq!(off.pixel(0, 0), Color::WHITE);
    assert_eq!(off.pixel(14, 14), Color::WHITE);
    assert_eq!(off.pixel(15, 15), Color::BLACK);
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

#[test]
fn pointer_route_picks_the_topmost_surface() {
    let placements = [
        (1u32, Rect::new(0, 0, 100, 100)),
        (2u32, Rect::new(50, 50, 100, 100)),
    ];
    let z_order = [1u32, 2u32];
    assert_eq!(surface_at(&placements, &z_order, 10, 10), Some(1));
    assert_eq!(surface_at(&placements, &z_order, 60, 60), Some(2));
    assert_eq!(surface_at(&placements, &z_order, 149, 149), Some(2));
    assert_eq!(surface_at(&placements, &z_order, 150, 150), None);
    assert_eq!(surface_at(&placements, &z_order, -1, 10), None);
}

#[test]
fn key_target_follows_focus_and_existence() {
    assert_eq!(key_target(Some(4), |id| id == 4), Some(4));
    assert_eq!(key_target(Some(4), |id| id == 5), None);
    assert_eq!(key_target(None, |_| true), None);
}

// ---------------------------------------------------------------------------
// Client API
// ---------------------------------------------------------------------------

struct MockTransport {
    sent: Vec<Vec<u8>>,
    fds: Vec<i32>,
    inbox: VecDeque<Vec<u8>>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            sent: Vec::new(),
            fds: Vec::new(),
            inbox: VecDeque::new(),
        }
    }
}

impl Transport for MockTransport {
    fn send(&mut self, bytes: &[u8]) -> bool {
        self.sent.push(bytes.to_vec());
        true
    }

    fn send_with_fd(&mut self, bytes: &[u8], fd: i32) -> bool {
        self.fds.push(fd);
        self.send(bytes)
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Option<usize> {
        let message = self.inbox.pop_front()?;
        buffer[..message.len()].copy_from_slice(&message);
        Some(message.len())
    }
}

#[test]
fn client_and_server_wire_roundtrip() {
    let transport = MockTransport::new();
    let mut surface = Surface::connect_with_pid(transport, "surface-test", 42);
    let id = surface.create(200, 120);
    assert_eq!(id, 1);
    surface.attach(9, 0, 800);
    surface.damage(Rect::new(0, 0, 200, 120));
    surface.commit();
    surface.set_title("surface-test");

    // The server side decodes exactly what the client sent.
    let transport = surface.transport_mut();
    let decoded: Vec<Message> = transport
        .sent
        .iter()
        .map(|bytes| decode_message(bytes).unwrap())
        .collect();
    assert_eq!(
        decoded[0].clone(),
        Message::Hello {
            version: wire::PROTOCOL_VERSION,
            name: String::from("surface-test"),
            pid: 42,
        }
    );
    assert_eq!(
        decoded[1],
        Message::CreateSurface {
            id: 1,
            width: 200,
            height: 120,
            format: 0
        }
    );
    assert_eq!(
        decoded[2],
        Message::Attach {
            id: 1,
            offset: 0,
            stride: 800
        }
    );
    assert_eq!(
        decoded[3],
        Message::Damage {
            id: 1,
            rect: Rect::new(0, 0, 200, 120)
        }
    );
    assert_eq!(decoded[4], Message::Commit { id: 1 });
    assert_eq!(
        decoded[5],
        Message::SetTitle {
            id: 1,
            title: String::from("surface-test")
        }
    );
    assert_eq!(transport.fds, vec![9]);
}

#[test]
fn client_decodes_events_and_ignores_garbage() {
    let mut transport = MockTransport::new();
    transport.inbox.push_back(
        Event::Welcome {
            screen_w: 1024,
            screen_h: 768,
            format: 0,
        }
        .encode(),
    );
    transport.inbox.push_back(
        Event::Key {
            id: 1,
            code: 88,
            pressed: true,
            mods: 0,
        }
        .encode(),
    );
    transport.inbox.push_back(vec![0xFF, 0xFF, 0xFF, 0xFF]);
    let mut surface = Surface::connect(transport, "app");
    assert_eq!(
        surface.poll_event(),
        Some(Event::Welcome {
            screen_w: 1024,
            screen_h: 768,
            format: 0
        })
    );
    assert_eq!(
        surface.poll_event(),
        Some(Event::Key {
            id: 1,
            code: 88,
            pressed: true,
            mods: 0
        })
    );
    assert_eq!(surface.poll_event(), None, "bad message is ignored");
}
