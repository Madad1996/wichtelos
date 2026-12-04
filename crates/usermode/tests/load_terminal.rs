use rkos_usermode::{elf, space::UserSpace};

#[test]
fn terminal_shell_elf_loads() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../build/apps/terminal.elf"
    );
    let data = std::fs::read(path).expect("read terminal.elf");
    let mut space = UserSpace::new().expect("space");
    match elf::load(&mut space, &data) {
        Ok(image) => println!("loaded entry={:#x} span={:#x}..{:#x}", image.entry, image.load_min, image.load_max),
        Err(error) => panic!("load failed: {error:?}"),
    }
}
