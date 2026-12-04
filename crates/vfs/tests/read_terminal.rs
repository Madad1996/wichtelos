use rkos_pkg::Pkg;
use rkos_vfs::Vfs;

#[test]
fn terminal_from_package_is_elf() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/live/system.rkos");
    let Ok(bytes) = std::fs::read(path) else {
        eprintln!("skip: {path} not built");
        return;
    };
    let pkg = Pkg::open(&bytes).expect("parse");
    let expected = pkg
        .lookup("/apps/terminal.elf")
        .expect("package payload")
        .to_vec();
    assert_eq!(&expected[..4], b"\x7fELF");
    let vfs = Vfs::from_pkg(pkg).expect("mount");
    let data = vfs.read_file("/apps/terminal.elf").expect("read");
    assert_eq!(&data[..4], b"\x7fELF", "magic {:02x?}", &data[..8]);
    assert_eq!(data, expected, "PkgFs must return the package payload");
}
