//! Host tool: load an AArch64 ELF into a mock user address space and print
//! what the runner would map. Useful to validate real binaries (static musl,
//! BusyBox PIE) without QEMU.
//!
//! Run with:
//! `cargo run --target x86_64-unknown-linux-gnu --example inspect_elf -- <file>`

use std::fs;

use rkos_usermode::elf::{load, LoadedImage};
use rkos_usermode::space::UserSpace;
use rkos_usermode::stack;

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "testdata/hello-musl".to_string());
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("inspect_elf: cannot read {path}: {error}");
            std::process::exit(2);
        }
    };
    let mut space = match UserSpace::new() {
        Ok(space) => space,
        Err(error) => {
            eprintln!("inspect_elf: cannot create address space: {error:?}");
            std::process::exit(2);
        }
    };
    let image = match load(&mut space, &bytes) {
        Ok(image) => image,
        Err(error) => {
            eprintln!("inspect_elf: {path}: load failed: {error:?}");
            std::process::exit(1);
        }
    };
    let sp = match stack::setup(
        &mut space,
        Some(&image),
        &[path.as_str()],
        &["PATH=/bin", "HOME=/"],
        64 * 1024,
    ) {
        Ok(sp) => sp,
        Err(error) => {
            eprintln!("inspect_elf: stack setup failed: {error:?}");
            std::process::exit(1);
        }
    };
    let entry_page = space.translate(image.entry & !0xfff).unwrap_or(0);
    println!("file        {path} ({} bytes)", bytes.len());
    print_image(&image);
    println!("stack       sp={sp:#x} (argc/argv/auxv built)");
    println!(
        "entry page  va={:#x} pa={entry_page:#x}",
        image.entry & !0xfff
    );
    println!("mappings    {}..{:#x}", image.load_min, image.load_max);
}

fn print_image(image: &LoadedImage) {
    println!(
        "loaded      type={} entry={:#x} bias={:#x} phdr={:#x} phent={} phnum={}",
        if image.e_type == 3 {
            "ET_DYN"
        } else {
            "ET_EXEC"
        },
        image.entry,
        image.bias,
        image.phdr,
        image.phent,
        image.phnum,
    );
}
