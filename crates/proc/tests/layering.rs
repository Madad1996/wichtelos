//! Architecture gate for `rkos-proc` (docs/STRUCTURE.md, sections 1 and 3).
//!
//! `proc` is a kernel service without UI or hardware knowledge: it stores
//! process state, schedules, and routes fork/execve/wait4/signals. It must not
//! grow dependencies on the desktop, the drawing stack, the MMU or the EL0
//! runner. These tests make that rule fail loudly instead of silently.

/// The crate manifest, embedded at compile time.
const MANIFEST: &str = include_str!("../Cargo.toml");

/// The crate root, embedded at compile time.
const LIB: &str = include_str!("../src/lib.rs");

/// Return one TOML table (`[dependencies]`, `[dev-dependencies]`, ...).
fn section<'a>(manifest: &'a str, header: &str) -> &'a str {
    let start = manifest
        .find(header)
        .unwrap_or_else(|| panic!("{header} missing from Cargo.toml"));
    let rest = &manifest[start + header.len()..];
    match rest.find("\n[") {
        Some(end) => &rest[..end],
        None => rest,
    }
}

#[test]
fn the_process_layer_only_depends_on_the_shared_abi() {
    let deps = section(MANIFEST, "[dependencies]");
    assert!(
        deps.contains("rkos-linux-abi"),
        "proc talks to the syscall layer through rkos-linux-abi"
    );
    for forbidden in [
        "rkos-de",
        "rkos-theme",
        "rkos-compositor",
        "rkos-gfx",
        "rkos-app-abi",
        "rkos-vfs",
        "rkos-usermode",
        "rkos-arch",
        "rkos-mm",
        "rkos-drivers",
    ] {
        assert!(
            !deps.contains(forbidden),
            "proc must stay a kernel service, not depend on {forbidden}"
        );
    }
}

#[test]
fn the_crate_stays_no_std_and_unsafe_free() {
    assert!(LIB.contains("#![no_std]"));
    assert!(LIB.contains("#![forbid(unsafe_code)]"));
}

#[test]
fn the_process_layer_has_no_ui_or_hardware_vocabulary() {
    // A cheap textual guard: the process layer must not grow window, colour,
    // framebuffer or MMIO knowledge. (The dependency gate above is the real
    // check; this catches copy-pasted UI code.)
    let sources = [
        include_str!("../src/lib.rs"),
        include_str!("../src/table.rs"),
        include_str!("../src/sched.rs"),
        include_str!("../src/signal.rs"),
        include_str!("../src/fork.rs"),
        include_str!("../src/exec.rs"),
    ];
    for (name, source) in ["lib", "table", "sched", "signal", "fork", "exec"]
        .iter()
        .zip(sources)
    {
        for line in source.lines() {
            let code = line.trim_start();
            // Documentation may *talk* about the framebuffer (to say that this
            // crate never touches it); code must not.
            if code.starts_with("//") {
                continue;
            }
            for forbidden in ["framebuffer", "Framebuffer", "window", "palette", "theme"] {
                assert!(
                    !code.contains(forbidden),
                    "src/{name}.rs has {forbidden} in code: UI belongs to the userland"
                );
            }
        }
    }
}
