//! `/dev/kmsg`: per-fd text cursors, poll and RKIO ioctls.

use std::sync::Mutex;

use rkos_vfs::{FileTable, FileTableState, Vfs, O_RDONLY, RKIO_LOG_CLEAR, RKIO_LOG_WRITE};

static SERIAL: Mutex<()> = Mutex::new(());

fn table() -> FileTableState<'static> {
    let mut vfs = Vfs::empty();
    vfs.mount_devfs().unwrap();
    FileTableState::new(vfs)
}

fn read_line(table: &mut FileTableState<'_>, fd: i32) -> String {
    let mut buffer = [0u8; 256];
    let count = table.fd(fd).unwrap().read(&mut buffer).unwrap();
    String::from_utf8(buffer[..count].to_vec()).unwrap()
}

#[test]
fn kmsg_reads_text_lines_and_polls() {
    let _serial = SERIAL.lock().unwrap();
    rkos_log::clear();
    let mut table = table();
    let fd = table.open("/dev/kmsg", O_RDONLY, 0).unwrap();
    table.ioctl(fd, RKIO_LOG_CLEAR, &mut []).unwrap();
    rkos_log::writeln_meta(rkos_log::LEVEL_INFO, "proc", format_args!("first"));
    rkos_log::writeln_meta(rkos_log::LEVEL_WARN, "vfs", format_args!("second"));

    assert!(table.fd(fd).unwrap().poll(1).unwrap() & 1 != 0);
    let first = read_line(&mut table, fd);
    assert!(first.ends_with('\n'), "{first:?}");
    assert!(first.contains(" info proc first"), "{first:?}");
    let second = read_line(&mut table, fd);
    assert!(second.contains(" warn vfs second"), "{second:?}");
    assert_eq!(
        table.fd(fd).unwrap().read(&mut [0u8; 8]),
        Err(rkos_vfs::Errno::Again)
    );
    assert_eq!(table.fd(fd).unwrap().poll(1).unwrap(), 0);
}

#[test]
fn kmsg_cursor_is_per_file_description() {
    let _serial = SERIAL.lock().unwrap();
    rkos_log::clear();
    let mut table = table();
    let first_fd = table.open("/dev/kmsg", O_RDONLY, 0).unwrap();
    let second_fd = table.open("/dev/kmsg", O_RDONLY, 0).unwrap();
    table.ioctl(first_fd, RKIO_LOG_CLEAR, &mut []).unwrap();
    rkos_log::writeln_meta(rkos_log::LEVEL_INFO, "test", format_args!("one"));

    let first = read_line(&mut table, first_fd);
    let second = read_line(&mut table, second_fd);
    assert!(first.contains("test one"));
    assert!(second.contains("test one"));
}

#[test]
fn kmsg_write_and_clear_ioctl() {
    let _serial = SERIAL.lock().unwrap();
    rkos_log::clear();
    let mut table = table();
    let fd = table.open("/dev/kmsg", O_RDONLY, 0).unwrap();
    table.ioctl(fd, RKIO_LOG_CLEAR, &mut []).unwrap();
    let mut message = *b"hello from userland";
    table.ioctl(fd, RKIO_LOG_WRITE, &mut message).unwrap();
    let line = read_line(&mut table, fd);
    assert!(line.contains(" info user hello from userland"), "{line:?}");
    table.ioctl(fd, RKIO_LOG_CLEAR, &mut []).unwrap();
    assert_eq!(
        table.fd(fd).unwrap().read(&mut [0u8; 32]),
        Err(rkos_vfs::Errno::Again)
    );
}
