mod common;
use common::*;
use rkos_linux_abi::NR;

#[test]
fn app_style_4k_reads_return_full_rom() {
    let mut h = Harness::new();
    let data: Vec<u8> = (0..262144).map(|i| (i as u8).wrapping_mul(31).wrapping_add(7)).collect();
    let fd = h.files.add_file(&data);
    let buf = h.user_buf(4096);
    let mut out = Vec::new();
    loop {
        let n = h.call(NR::read, [fd as u64, buf, 4096, 0, 0, 0]).expect("read");
        let n = n as usize;
        if n == 0 { break; }
        out.extend_from_slice(&h.get(buf, n));
    }
    assert_eq!(out.len(), data.len());
    assert_eq!(out, data);
}

#[test]
fn short_backend_reads_are_filled_within_one_syscall() {
    let mut h = Harness::new();
    let data: Vec<u8> = (0..4096).map(|i| (i as u8).wrapping_mul(7)).collect();
    // 44 bytes per backend read mimics the truncated GB-ROM tail.
    let fd = h.files.add_short_file(&data, 44);
    let buf = h.user_buf(4096);
    let n = h.call(NR::read, [fd as u64, buf, 4096, 0, 0, 0]).expect("read");
    assert_eq!(n as usize, 4096);
    assert_eq!(h.get(buf, 4096), data);
}
