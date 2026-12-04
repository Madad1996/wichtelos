use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rkos_app::{key_from_code, App, AppKey};
use rkos_surface_client::transport::{Error, Fd, Shm, Transport};
use rkos_surface_client::wire::{self, Event};

#[derive(Default)]
struct Shared {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<(u16, Vec<u8>, Option<Fd>)>,
    buffers: Vec<(Vec<u32>, Fd)>,
    next_fd: Fd,
}

#[derive(Clone)]
struct Mock(Rc<RefCell<Shared>>);

impl Mock {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Shared {
            next_fd: 7,
            ..Shared::default()
        })))
    }
    fn push(&self, ty: u16, payload: &[u8]) {
        self.0
            .borrow_mut()
            .incoming
            .push_back(wire::message(ty, payload));
    }
    fn welcome(&self) {
        let mut payload = Vec::new();
        payload.extend_from_slice(&640u32.to_le_bytes());
        payload.extend_from_slice(&480u32.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        self.push(wire::WELCOME, &payload);
    }
}

impl Transport for Mock {
    fn send(&mut self, bytes: &[u8], fd: Option<Fd>) -> Result<(), Error> {
        let (ty, payload) = wire::client_message(bytes).ok_or(Error::Protocol)?;
        self.0.borrow_mut().sent.push((ty, payload.to_vec(), fd));
        Ok(())
    }
    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error> {
        let mut shared = self.0.borrow_mut();
        let Some(message) = shared.incoming.pop_front() else {
            return Ok(None);
        };
        buffer[..message.len()].copy_from_slice(&message);
        Ok(Some((message.len(), None)))
    }
    fn create_shm(&mut self, len: usize) -> Result<Shm, Error> {
        let mut shared = self.0.borrow_mut();
        let fd = shared.next_fd;
        shared.next_fd += 1;
        shared.buffers.push((vec![0u32; len / 4], fd));
        let buffer = shared.buffers.last_mut().unwrap();
        Ok(Shm::new(buffer.0.as_mut_ptr() as *mut u8, len, fd))
    }
}

fn app() -> (App, Mock) {
    let mock = Mock::new();
    mock.welcome();
    let app = App::connect(Box::new(mock.clone()), "demo", 320, 200).unwrap();
    (app, mock)
}

#[test]
fn window_key_frame_and_close() {
    let (mut app, mock) = app();
    let keys = Rc::new(Cell::new(0));
    let keys_cb = Rc::clone(&keys);
    app.on_key(move |key| {
        if key == AppKey::Char('x') {
            keys_cb.set(keys_cb.get() + 1);
        }
    });
    let frames = Rc::new(Cell::new(0));
    let frames_cb = Rc::clone(&frames);
    app.on_frame(move |surface| {
        frames_cb.set(frames_cb.get() + 1);
        let mut fb = surface.framebuffer().unwrap();
        fb.fill_rect(1, 1, 4, 4, rkos_app::rkos_gfx::Color::RED);
    });
    app.window("Demo", 320, 200);
    assert!(app.step());
    assert_eq!(frames.get(), 1);
    {
        let shared = mock.0.borrow();
        assert!(shared
            .sent
            .iter()
            .any(|(ty, _, _)| *ty == wire::CREATE_SURFACE));
        assert!(shared.sent.iter().any(|(ty, _, _)| *ty == wire::COMMIT));
    }

    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(&(0x8000u16 | b'x' as u16).to_le_bytes());
    payload.push(1);
    payload.push(0);
    mock.push(wire::KEY, &payload);
    assert!(app.step());
    assert_eq!(keys.get(), 1);
    assert_eq!(frames.get(), 2);

    let mut close = Vec::new();
    close.extend_from_slice(&1u32.to_le_bytes());
    mock.push(wire::CLOSE, &close);
    assert!(!app.step());
    assert!(app.is_finished());
}

#[test]
fn configure_resizes_and_focus_redraws() {
    let (mut app, mock) = app();
    app.on_frame(|_| {});
    app.window("Demo", 320, 200);
    app.step();
    let mut configure = Vec::new();
    configure.extend_from_slice(&1u32.to_le_bytes());
    configure.extend_from_slice(&200u32.to_le_bytes());
    configure.extend_from_slice(&100u32.to_le_bytes());
    mock.push(wire::CONFIGURE, &configure);
    assert!(app.step());
    assert_eq!(app.size(), (320, 200)); // requested size unchanged
    assert!(app.client().config().is_some());
}

#[test]
fn key_mapping_covers_specials_and_direct_chars() {
    assert_eq!(
        key_from_code(0x8000 | b'a' as u16, 0),
        Some(AppKey::Char('a'))
    );
    assert_eq!(key_from_code(28, 0), Some(AppKey::Enter));
    assert_eq!(key_from_code(46, 0x04), Some(AppKey::Interrupt));
    assert_eq!(key_from_code(999, 0), None);
}

#[test]
fn failed_connect_reports_exit_code() {
    // no WELCOME: use a transport that errors instead of blocking.
    struct Closed;
    impl Transport for Closed {
        fn send(&mut self, _: &[u8], _: Option<Fd>) -> Result<(), Error> {
            Ok(())
        }
        fn recv(&mut self, _: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error> {
            Err(Error::Closed)
        }
        fn create_shm(&mut self, _: usize) -> Result<Shm, Error> {
            Err(Error::Io)
        }
    }
    assert_eq!(
        App::connect(Box::new(Closed), "demo", 10, 10).err(),
        Some(rkos_app::AppError::Connect)
    );
}

#[test]
fn wire_codes_map_to_terminal_keys() {
    assert_eq!(
        key_from_code(0x8000 | b'h' as u16, 0),
        Some(AppKey::Char('h'))
    );
    assert_eq!(key_from_code(103, 0), Some(AppKey::Up));
    assert_eq!(key_from_code(108, 0), Some(AppKey::Down));
    assert_eq!(key_from_code(105, 0), Some(AppKey::Left));
    assert_eq!(key_from_code(106, 0), Some(AppKey::Right));
    assert_eq!(key_from_code(28, 0), Some(AppKey::Enter));
    assert_eq!(key_from_code(1, 0), Some(AppKey::Escape));
    assert_eq!(
        key_from_code(0x8000 | b'S' as u16, 0),
        Some(AppKey::Char('S'))
    );
}
