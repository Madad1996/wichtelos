use rkos_pkg::{BuildEntry, Pkg};
use rkos_vfs::{FileTable, FileTableState, Vfs, O_RDONLY};

fn payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(7))
        .collect()
}

fn check(len: usize) {
    let original = payload(len);
    let image = Pkg::build(&[BuildEntry::file("/roms/test.gb", &original)]).unwrap();
    let pkg = Pkg::open(&image).unwrap();
    let vfs = Vfs::from_pkg(pkg).unwrap();
    assert_eq!(
        vfs.read_file("/roms/test.gb").unwrap(),
        original,
        "read_file {len}"
    );
    let pkg = Pkg::open(&image).unwrap();
    let vfs = Vfs::from_pkg(pkg).unwrap();
    let mut table = FileTableState::new(vfs);
    let fd = table.open("/roms/test.gb", O_RDONLY, 0).unwrap();
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = table.fd(fd).unwrap().read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(out.len(), len, "loop {len}");
    assert_eq!(out, original, "bytes {len}");
}

#[test]
fn exact_rom_sizes() {
    for len in [4095, 4096, 4097, 262144, 1_048_576] {
        check(len);
    }
}
