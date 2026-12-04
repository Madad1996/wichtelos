//! `/dev` device nodes, fb ioctl/mmap, memfd, poll and AF_UNIX socketpair.

use std::collections::VecDeque;

use rkos_linux_abi::ioctl::{RKIO_FB_FLUSH, RKIO_FB_INFO, RKIO_FB_MODE_GET, RKIO_FB_MODE_SET};
use rkos_linux_abi::poll::{POLLHUP, POLLIN, POLLOUT};
use rkos_linux_abi::socket::{AF_UNIX, SOCK_SEQPACKET};
use rkos_vfs::{
    shared_framebuffer, shared_input, shared_rtc, FramebufferDevice, FramebufferInfo, InputDevice,
    RtcDevice, RtcTime, Vfs,
};
use rkos_vfs::{FileTable, FileTableState, O_RDONLY};

struct TestFb {
    info: FramebufferInfo,
    mode: (u32, u32),
}

impl FramebufferDevice for TestFb {
    fn info(&self) -> FramebufferInfo {
        self.info
    }
    fn mode(&self) -> (u32, u32) {
        self.mode
    }
    fn set_mode(&mut self, width: u32, height: u32) -> Result<(), rkos_vfs::Errno> {
        if width == 320 && height == 200 {
            self.mode = (width, height);
            Ok(())
        } else {
            Err(rkos_vfs::Errno::NotSupp)
        }
    }
}

struct TestInput {
    queue: VecDeque<[u8; 8]>,
}

impl InputDevice for TestInput {
    fn read_event(&mut self, out: &mut [u8]) -> Result<usize, rkos_vfs::Errno> {
        let Some(event) = self.queue.pop_front() else {
            return Ok(0);
        };
        if out.len() < event.len() {
            return Err(rkos_vfs::Errno::Inval);
        }
        out[..8].copy_from_slice(&event);
        Ok(8)
    }
    fn poll_readable(&self) -> bool {
        !self.queue.is_empty()
    }
}

struct TestRtc {
    time: RtcTime,
}

impl RtcDevice for TestRtc {
    fn now(&self) -> RtcTime {
        self.time
    }
}

fn table_with_devices() -> FileTableState<'static> {
    let mut vfs = Vfs::empty();
    vfs.mount_devfs().unwrap();
    vfs.set_framebuffer(shared_framebuffer(TestFb {
        info: FramebufferInfo {
            base: 0x4000_0000,
            size: 1024 * 768 * 4,
            width: 1024,
            height: 768,
            stride: 1024,
            pixel_format: 0,
        },
        mode: (1024, 768),
    }));
    vfs.set_input(shared_input(TestInput {
        queue: VecDeque::from([[1, 0x21, 0, 0, 0x41, 0, 0, 0]]),
    }));
    vfs.set_rtc(shared_rtc(TestRtc {
        time: RtcTime {
            year: 2026,
            month: 12,
            day: 3,
            weekday: 4,
            hour: 12,
            minute: 34,
            second: 56,
        },
    }));
    FileTableState::new(vfs)
}

#[test]
fn dev_nodes_are_present() {
    let table = table_with_devices();
    let names: Vec<String> = table
        .vfs()
        .list("/dev")
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        names,
        ["console", "fb0", "input0", "kmsg", "null", "rtc", "tty"]
    );
}

#[test]
fn fb_ioctl_info_mode_and_mmap() {
    let mut table = table_with_devices();
    let fd = table.open("/dev/fb0", O_RDONLY, 0).unwrap();

    let mut info = [0u8; 24];
    FileTable::ioctl(&mut table, fd, RKIO_FB_INFO, info.as_mut_ptr() as u64).unwrap();
    assert_eq!(u32::from_le_bytes(info[0..4].try_into().unwrap()), 1024);
    assert_eq!(u32::from_le_bytes(info[4..8].try_into().unwrap()), 768);
    assert_eq!(
        u64::from_le_bytes(info[16..24].try_into().unwrap()),
        0x4000_0000
    );

    let mut mode = [0u8; 8];
    FileTable::ioctl(&mut table, fd, RKIO_FB_MODE_GET, mode.as_mut_ptr() as u64).unwrap();
    assert_eq!(u32::from_le_bytes(mode[0..4].try_into().unwrap()), 1024);

    mode[0..4].copy_from_slice(&320u32.to_le_bytes());
    mode[4..8].copy_from_slice(&200u32.to_le_bytes());
    FileTable::ioctl(&mut table, fd, RKIO_FB_MODE_SET, mode.as_mut_ptr() as u64).unwrap();
    FileTable::ioctl(&mut table, fd, RKIO_FB_MODE_GET, mode.as_mut_ptr() as u64).unwrap();
    assert_eq!(u32::from_le_bytes(mode[0..4].try_into().unwrap()), 320);

    let unsupported = [0xFFu8; 8];
    let error = FileTable::ioctl(
        &mut table,
        fd,
        RKIO_FB_MODE_SET,
        unsupported.as_ptr() as u64,
    );
    assert_eq!(error, Err(rkos_vfs::Errno::NotSupp));
    FileTable::ioctl(&mut table, fd, RKIO_FB_FLUSH, 0).unwrap();

    let map = table.mmap(fd, 0).unwrap();
    assert_eq!(map.phys, 0x4000_0000);
    assert_eq!(map.len, 1024 * 768 * 4);
}

#[test]
fn input_and_rtc_reads() {
    let mut table = table_with_devices();
    let input = table.open("/dev/input0", O_RDONLY, 0).unwrap();
    assert!(table.fd(input).unwrap().poll(POLLIN).unwrap() & POLLIN != 0);
    let mut event = [0u8; 8];
    assert_eq!(table.fd(input).unwrap().read(&mut event).unwrap(), 8);
    assert_eq!(event[4], 0x41);
    assert_eq!(table.fd(input).unwrap().poll(POLLIN).unwrap(), 0);

    let rtc = table.open("/dev/rtc", O_RDONLY, 0).unwrap();
    let mut time = [0u8; 8];
    assert_eq!(table.fd(rtc).unwrap().read(&mut time).unwrap(), 8);
    assert_eq!(u16::from_le_bytes([time[0], time[1]]), 2026);
    assert_eq!(time[2..], [12, 3, 4, 12, 34, 56]);
}

#[test]
fn memfd_ftruncate_dup_and_shared_mmap() {
    let mut table = table_with_devices();
    let fd = table.memfd_create("surface", 0).unwrap();
    table.ftruncate(fd, 4096).unwrap();
    table.fd(fd).unwrap().write(b"hello").unwrap();
    table.fd(fd).unwrap().seek(0, 0).unwrap();
    let mut buf = [0u8; 5];
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");

    let map = table.mmap(fd, 0).unwrap();
    assert_eq!(map.len, 4096);
    assert!(map.phys != 0);
    // The mapping is the memfd's backing store: writing through it is visible
    // through a duplicated descriptor.
    unsafe {
        core::ptr::write_bytes(map.phys as *mut u8, 0xAB, 16);
    }
    let dup = table.dup(fd).unwrap();
    table.fd(dup).unwrap().seek(0, 0).unwrap();
    let mut shared = [0u8; 16];
    assert_eq!(table.fd(dup).unwrap().read(&mut shared).unwrap(), 16);
    assert_eq!(shared, [0xAB; 16]);
}

#[test]
fn socketpair_scm_rights_and_poll() {
    let mut table = table_with_devices();
    let (left, right) = table.socketpair(AF_UNIX, SOCK_SEQPACKET, 0).unwrap();
    let memfd = table.memfd_create("carried", 0).unwrap();
    table.ftruncate(memfd, 16).unwrap();
    table.fd(memfd).unwrap().write(b"carried-fd").unwrap();

    assert_eq!(table.sendmsg(left, b"hello", &[memfd], 0).unwrap(), 5);
    assert!(table.fd(left).unwrap().poll(POLLOUT).unwrap() & POLLOUT != 0);
    assert!(table.fd(right).unwrap().poll(POLLIN).unwrap() & POLLIN != 0);

    let mut data = [0u8; 8];
    let mut fds = [-1i32; 4];
    let (count, carried) = table.recvmsg(right, &mut data, &mut fds, 0).unwrap();
    assert_eq!(count, 5);
    assert_eq!(&data[..5], b"hello");
    assert_eq!(carried, 1);
    assert!(fds[0] >= 0);

    table.fd(fds[0]).unwrap().seek(0, 0).unwrap();
    let mut payload = [0u8; 10];
    assert_eq!(table.fd(fds[0]).unwrap().read(&mut payload).unwrap(), 10);
    assert_eq!(&payload, b"carried-fd");

    // No message left: nonblocking receive reports EAGAIN.
    assert_eq!(
        table.recvmsg(right, &mut data, &mut fds, 0),
        Err(rkos_vfs::Errno::Again)
    );
    table.close(right).unwrap();
    assert!(table.fd(left).unwrap().poll(POLLOUT).unwrap() & POLLHUP != 0);
}

#[test]
fn pipe_poll_timeout_is_reported_through_readiness() {
    let mut table = table_with_devices();
    let (read, write) = table.pipe().unwrap();
    assert_eq!(table.fd(read).unwrap().poll(POLLIN).unwrap(), 0);
    table.fd(write).unwrap().write(b"x").unwrap();
    assert!(table.fd(read).unwrap().poll(POLLIN).unwrap() & POLLIN != 0);
    table.close(write).unwrap();
    assert!(table.fd(read).unwrap().poll(POLLIN).unwrap() & POLLHUP != 0);
}

#[test]
fn path_socket_bind_listen_connect_accept() {
    let mut table = table_with_devices();
    let listener = table.socket(AF_UNIX, SOCK_SEQPACKET, 0).unwrap();
    table.bind(listener, "/run/de.sock").unwrap();
    table.listen(listener, 4).unwrap();

    let client = table.socket(AF_UNIX, SOCK_SEQPACKET, 0).unwrap();
    table.connect(client, "/run/de.sock").unwrap();
    let server = table.accept(listener, 0).unwrap();

    table.sendmsg(client, b"surface", &[], 0).unwrap();
    let mut data = [0u8; 8];
    let (count, _) = table.recvmsg(server, &mut data, &mut [], 0).unwrap();
    assert_eq!(&data[..count], b"surface");

    assert_eq!(
        table.connect(client, "/run/missing.sock"),
        Err(rkos_vfs::Errno::NoEnt)
    );
}

#[test]
fn many_surface_memfds_use_the_dedicated_arena() {
    let mut table = table_with_devices();
    let len = 1_228_800usize; // 5 apps x 2 buffers x 1.2 MB
    let mut fds = Vec::new();
    for index in 0..10 {
        let fd = table.memfd_create("surface", 0).unwrap();
        table.ftruncate(fd, len as u64).unwrap();
        table.fd(fd).unwrap().seek(0, 0).unwrap();
        table.fd(fd).unwrap().write(&[index as u8; 4096]).unwrap();
        table.fd(fd).unwrap().seek(0, 0).unwrap();
        let mut first = [0u8; 4096];
        assert_eq!(table.fd(fd).unwrap().read(&mut first).unwrap(), 4096);
        assert!(first.iter().all(|byte| *byte == index as u8));
        fds.push(fd);
    }
    for fd in fds {
        table.close(fd).unwrap();
    }
}
