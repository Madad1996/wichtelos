//! Minimal static Linux/AArch64 program for the rkos Linux-ABI test.
//!
//! Uses Rust's `std` (and therefore musl's startup code, `write(2)` and
//! `exit_group(2)`), which makes it the "normal userland" counterpart to
//! `syscall-hello.rs`.
//!
//! Build (see `scripts/fetch-busybox.sh`):
//!
//! ```text
//! rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
//!       -C relocation-model=static -C link-arg=-no-pie \
//!       tools/busybox/src/hello.rs -o tools/busybox/aarch64/hello
//! ```

fn main() {
    println!("hello from linux abi");
}
