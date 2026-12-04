//! Child program for the `proc-fork` acceptance test: prints one line and exits
//! with 42, so the parent's `wait4` status is unambiguous (`0x2a00`).
//!
//! Built like `proc-fork.rs` for `aarch64-unknown-linux-musl`.

fn main() {
    println!("PROC-EXIT: hello from the exec'd app");
    std::process::exit(42);
}
