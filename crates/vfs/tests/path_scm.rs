use rkos_vfs::{FileTable, FileTableState, Vfs};

#[test]
fn path_socket_carries_fd_and_data() {
    let mut table = FileTableState::new(Vfs::new());
    let listener = table.socket(1, 5, 0).unwrap();
    table.bind(listener, "/run/test.sock").unwrap();
    table.listen(listener, 4).unwrap();
    let client = table.socket(1, 5, 0).unwrap();
    table.connect(client, "/run/test.sock").unwrap();
    let server = table.accept(listener, 0).unwrap();

    let fd = table.memfd_create("buf", 0).unwrap();
    table.ftruncate(fd, 4096).unwrap();
    table.sendmsg(client, b"ATTACH", &[fd], 0).unwrap();
    let mut data = [0u8; 16];
    let mut fds = [0i32; 4];
    let (count, total) = table.recvmsg(server, &mut data, &mut fds, 0).unwrap();
    eprintln!("count={count} total={total} fd={}", fds[0]);
    assert_eq!(&data[..count], b"ATTACH");
    assert_eq!(total, 1);
    assert!(fds[0] > 0);
}
