//! Mock-server tests for the surface protocol client: wire format, double
//! buffering, damage, commit/attach and configure/resize.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rkos_surface_client::buffer::SurfaceBuffer;
use rkos_surface_client::client::Client;
use rkos_surface_client::transport::{Error, Fd, Shm, Transport};
use rkos_surface_client::wire::{self, Event, PointerKind};

#[derive(Default)]
struct Shared {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<Sent>,
    buffers: Vec<(Vec<u32>, Fd)>,
    next_fd: Fd,
    closed: bool,
}

struct Sent {
    ty: u16,
    payload: Vec<u8>,
    fd: Option<Fd>,
}

#[derive(Clone)]
struct MockTransport {
    shared: Rc<RefCell<Shared>>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            shared: Rc::new(RefCell::new(Shared {
                next_fd: 10,
                ..Shared::default()
            })),
        }
    }
}

impl Transport for MockTransport {
    fn send(&mut self, bytes: &[u8], fd: Option<Fd>) -> Result<(), Error> {
        let (ty, payload) = wire::client_message(bytes).ok_or(Error::Protocol)?;
        self.shared.borrow_mut().sent.push(Sent {
            ty,
            payload: payload.to_vec(),
            fd,
        });
        Ok(())
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error> {
        let mut shared = self.shared.borrow_mut();
        let Some(message) = shared.incoming.pop_front() else {
            return Ok(None);
        };
        if message.len() > buffer.len() {
            return Err(Error::Protocol);
        }
        buffer[..message.len()].copy_from_slice(&message);
        Ok(Some((message.len(), None)))
    }

    fn create_shm(&mut self, len: usize) -> Result<Shm, Error> {
        let mut shared = self.shared.borrow_mut();
        let fd = shared.next_fd;
        shared.next_fd += 1;
        let pixels = len / 4;
        shared.buffers.push((vec![0u32; pixels], fd));
        let buffer = shared.buffers.last_mut().expect("just pushed");
        Ok(Shm::new(
            buffer.0.as_mut_ptr() as *mut u8,
            len,
            fd,
        ))
    }
}

fn server(mock: &MockTransport) -> Rc<RefCell<Shared>> {
    Rc::clone(&mock.shared)
}

fn message(ty: u16, payload: &[u8]) -> Vec<u8> {
    wire::message(ty, payload)
}

fn welcome(mock: &MockTransport, w: u32, h: u32) {
    let mut payload = Vec::new();
    payload.extend_from_slice(&w.to_le_bytes());
    payload.extend_from_slice(&h.to_le_bytes());
    payload.extend_from_slice(&wire::FORMAT_XRGB8888.to_le_bytes());
    server(mock).borrow_mut().incoming.push_back(message(wire::WELCOME, &payload));
}

#[test]
fn connect_sends_hello_and_accepts_welcome() {
    let mock = MockTransport::new();
    welcome(&mock, 1024, 768);
    let client = Client::connect(mock.clone(), "settings").expect("welcome");
    assert_eq!(client.screen(), (1024, 768, wire::FORMAT_XRGB8888));
    let shared = server(&mock);
    let shared = shared.borrow();
    assert_eq!(shared.sent[0].ty, wire::HELLO);
    let (version, name_len) = (
        wire::payload_u16(&shared.sent[0].payload, 0).unwrap(),
        wire::payload_u16(&shared.sent[0].payload, 2).unwrap(),
    );
    assert_eq!(version, wire::PROTO_VERSION);
    assert_eq!(
        wire::payload_str(&shared.sent[0].payload, 4, name_len as usize).as_deref(),
        Some("settings")
    );
}

#[test]
fn create_buffer_damage_and_commit_double_buffers() {
    let mock = MockTransport::new();
    welcome(&mock, 1024, 768);
    let mut client = Client::connect(mock.clone(), "settings").unwrap();
    client.create(200, 120).unwrap();

    let config = client.config().unwrap();
    assert_eq!((config.width, config.height, config.format), (200, 120, 0));

    {
        let mut buffer = client.buffer().unwrap();
        assert_eq!((buffer.width(), buffer.height(), buffer.stride()), (200, 120, 800));
        buffer.clear(0x11_22_33);
        buffer.set_pixel(5, 6, 0xab_cdef);
        assert_eq!(buffer.pixels()[6 * 200 + 5], 0xab_cdef);
        assert!(!buffer.set_pixel(200, 0, 0xffffff));
    }
    client.damage(10, 20, 30, 40);
    client.commit().unwrap();

    {
        let shared_rc = server(&mock);
        let shared = shared_rc.borrow();
        let sent = &shared.sent;
        let create = sent
            .iter()
            .find(|sent| sent.ty == wire::CREATE_SURFACE)
            .expect("create");
        assert_eq!(wire::payload_u32(&create.payload, 0), Some(1));
        assert_eq!(wire::payload_u32(&create.payload, 4), Some(200));
        assert_eq!(wire::payload_u32(&create.payload, 8), Some(120));

        let attach = sent
            .iter()
            .find(|sent| sent.ty == wire::ATTACH)
            .expect("attach");
        assert_eq!(attach.fd, Some(10));
        assert_eq!(wire::payload_u32(&attach.payload, 0), Some(1));
        assert_eq!(wire::payload_u32(&attach.payload, 4), Some(0));
        assert_eq!(wire::payload_u32(&attach.payload, 8), Some(800));

        let damage = sent
            .iter()
            .find(|sent| sent.ty == wire::DAMAGE)
            .expect("damage");
        assert_eq!(wire::payload_i32(&damage.payload, 4), Some(10));
        assert_eq!(wire::payload_i32(&damage.payload, 8), Some(20));
        assert_eq!(wire::payload_i32(&damage.payload, 12), Some(30));
        assert_eq!(wire::payload_i32(&damage.payload, 16), Some(40));
        assert!(sent.iter().any(|sent| sent.ty == wire::COMMIT));
        assert!(client.frame_pending());
    }

    // The second commit must use the other buffer fd.
    client.buffer().unwrap().clear(0);
    client.damage(0, 0, 1, 1);
    client.commit().unwrap();
    {
        let shared_rc = server(&mock);
        let shared = shared_rc.borrow();
        let attach = shared
            .sent
            .iter()
            .filter(|sent| sent.ty == wire::ATTACH)
            .nth(1)
            .expect("second attach");
        assert_ne!(attach.fd, Some(10));
        assert_eq!(attach.fd, Some(11));
    }
}

#[test]
fn frame_done_clears_backpressure() {
    let mock = MockTransport::new();
    welcome(&mock, 800, 600);
    let mut client = Client::connect(mock.clone(), "settings").unwrap();
    client.create(100, 50).unwrap();
    client.commit().unwrap();
    assert!(client.frame_pending());

    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    server(&mock)
        .borrow_mut()
        .incoming
        .push_back(message(wire::FRAME_DONE, &payload));
    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::FrameDone { id: 1 })
    );
    assert!(!client.frame_pending());
}

#[test]
fn configure_replaces_buffers_and_updates_geometry() {
    let mock = MockTransport::new();
    welcome(&mock, 1024, 768);
    let mut client = Client::connect(mock.clone(), "settings").unwrap();
    client.create(200, 120).unwrap();
    let old_count = server(&mock).borrow().buffers.len();

    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(&300u32.to_le_bytes());
    payload.extend_from_slice(&150u32.to_le_bytes());
    server(&mock)
        .borrow_mut()
        .incoming
        .push_back(message(wire::CONFIGURE, &payload));

    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::Configure {
            id: 1,
            width: 300,
            height: 150
        })
    );
    assert_eq!(server(&mock).borrow().buffers.len(), old_count + 2);
    let config = client.config().unwrap();
    assert_eq!((config.width, config.height), (300, 150));
    let buffer = client.buffer().unwrap();
    assert_eq!((buffer.width(), buffer.height(), buffer.stride()), (300, 150, 1200));
}

#[test]
fn focus_key_pointer_and_close_decode() {
    let mock = MockTransport::new();
    welcome(&mock, 640, 480);
    let mut client = Client::connect(mock.clone(), "app").unwrap();
    client.create(100, 100).unwrap();

    let mut focus = Vec::new();
    focus.extend_from_slice(&1u32.to_le_bytes());
    focus.push(1);
    let mut key = Vec::new();
    key.extend_from_slice(&1u32.to_le_bytes());
    key.extend_from_slice(&28u16.to_le_bytes());
    key.push(1);
    key.push(0);
    let mut pointer = Vec::new();
    pointer.extend_from_slice(&1u32.to_le_bytes());
    pointer.extend_from_slice(&12i32.to_le_bytes());
    pointer.extend_from_slice(&34i32.to_le_bytes());
    pointer.extend_from_slice(&1u32.to_le_bytes());
    // Wire format: kind is a single u8 (17-byte payload), not a u16.
    pointer.push(3);
    let mut close = Vec::new();
    close.extend_from_slice(&1u32.to_le_bytes());

    for message_bytes in [
        message(wire::FOCUS, &focus),
        message(wire::KEY, &key),
        message(wire::POINTER, &pointer),
        message(wire::CLOSE, &close),
    ] {
        server(&mock).borrow_mut().incoming.push_back(message_bytes);
    }

    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::Focus { id: 1, focused: true })
    );
    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::Key {
            id: 1,
            code: 28,
            pressed: true,
            mods: 0
        })
    );
    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::Pointer {
            id: 1,
            x: 12,
            y: 34,
            buttons: 1,
            kind: PointerKind::Button
        })
    );
    assert_eq!(
        client.poll_event().unwrap(),
        Some(Event::Close { id: 1 })
    );
}

#[test]
fn damage_is_clipped_and_unions() {
    let mock = MockTransport::new();
    welcome(&mock, 640, 480);
    let mut client = Client::connect(mock.clone(), "app").unwrap();
    client.create(100, 80).unwrap();
    client.commit().unwrap(); // clears the initial full-surface damage
    client.damage(120, 70, 50, 50); // clipped to 0x70..100 x 70..80 -> empty? y=70, h=10
    client.damage(10, 10, 20, 20);
    client.damage(50, 40, 100, 100); // union
    client.commit().unwrap();
    let shared_rc = server(&mock);
    let shared = shared_rc.borrow();
    let damage = shared
        .sent
        .iter()
        .filter(|sent| sent.ty == wire::DAMAGE)
        .last()
        .expect("damage");
    assert_eq!(wire::payload_i32(&damage.payload, 4), Some(10));
    assert_eq!(wire::payload_i32(&damage.payload, 8), Some(10));
    // Union ends at 100x80 (surface bounds).
    assert_eq!(wire::payload_i32(&damage.payload, 12), Some(90));
    assert_eq!(wire::payload_i32(&damage.payload, 16), Some(70));
}

#[test]
fn surface_buffer_rejects_bad_geometry() {
    let mut data = [0u8; 16];
    assert!(SurfaceBuffer::new(&mut data, 4, 1, 8).is_none()); // stride < w*4
    assert!(SurfaceBuffer::new(&mut data, 4, 2, 16).is_none()); // too small
    assert!(SurfaceBuffer::new(&mut data, 0, 0, 0).is_none());
    assert!(SurfaceBuffer::new(&mut data, 2, 1, 8).is_some());
}

#[test]
fn pointer_kinds_decode_from_the_17_byte_wire_payload() {
    for (byte, kind) in [
        (0u8, PointerKind::Move),
        (1, PointerKind::Enter),
        (2, PointerKind::Leave),
        (3, PointerKind::Button),
        (4, PointerKind::Wheel),
    ] {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&(-4i32).to_le_bytes());
        payload.extend_from_slice(&9i32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.push(byte);
        assert_eq!(payload.len(), 17);
        let decoded = wire::decode_event(&wire::message(wire::POINTER, &payload));
        assert_eq!(
            decoded,
            Some(Event::Pointer {
                id: 1,
                x: -4,
                y: 9,
                buttons: 1,
                kind
            }),
            "kind byte {byte}"
        );
    }
}

#[test]
fn connect_with_pid_sends_the_pid_for_crash_cleanup() {
    let mock = MockTransport::new();
    welcome(&mock, 1024, 768);
    let _client = Client::connect_with_pid(mock.clone(), "settings", 4242).expect("welcome");
    let shared = server(&mock);
    let shared = shared.borrow();
    let hello = &shared.sent[0].payload;
    let name_len = wire::payload_u16(hello, 2).unwrap() as usize;
    assert_eq!(wire::payload_u32(hello, 4 + name_len), Some(4242));
}
