//! rkos x86_64 kernel -- milestone M1.
//!
//! Boot contract: the UEFI loader (`crates/bootloader-x86`) has already
//! loaded this ELF, called `ExitBootServices`, and jumps to `_start` with
//! `RDI` pointing at an `rkos_common::X86BootInfo` (physical address,
//! identity mapped). M1 does the minimum to prove a real x86_64 OS boot:
//!
//! 1. own stack, zeroed BSS, SSE enabled,
//! 2. GDT + TSS (IST for #DF), IDT with exception stubs,
//! 3. own page tables (1:1 low 4 GiB, 2 MiB pages) and CR3,
//! 4. COM1 serial log,
//! 5. draw a boot/logo screen on the UEFI GOP framebuffer,
//! 6. `hlt` forever.
//!
//! Deliberately **not** in M1: interrupts/timer, input, disk, heap, userland,
//! SMP, ACPI parsing and panel rotation. See `docs/X86_64.md`.

#![no_std]
#![no_main]

mod fb;
mod font;
mod gdt;
mod idt;
mod paging;
mod serial;
mod text;

use core::arch::{asm, global_asm};

use rkos_common::{MemoryKind, X86BootInfo};

/// Native panel rotation of the Steam Deck in degrees clockwise.
///
/// The Deck's internal panel is a **portrait 800x1280** panel; a landscape
/// 1280x800 framebuffer has to be rotated by 90 degrees for the user.
///
/// TODO(P1 / DE): the future compositor/DE must read this constant (or the
/// `panel_rotation` field in `X86BootInfo`) and rotate its scanout. M1 does
/// **not** rotate anything -- the boot screen is intentionally unrotated.
pub const PANEL_ROTATION_DEGREES: u32 = 90;

global_asm!(
    r#"
.section .text.boot, "ax"
.global _start
.type _start, @function
_start:
    cli
    cld
    /* RDI = X86BootInfo; keep it across the BSS clear. */
    mov r12, rdi

    lea rsp, [rip + __stack_top]
    xor ebp, ebp

    /* Zero .bss (including the stack); the loader already did this, but the
       kernel must not depend on it. */
    lea rdi, [rip + __bss_start]
    lea rcx, [rip + __bss_end]
    sub rcx, rdi
    xor eax, eax
    rep stosb

    /* Enable SSE: clear CR0.EM, set CR0.MP and CR4.OSFXSR|OSXMMEXCPT. */
    mov rax, cr0
    and rax, -5
    or rax, 2
    mov cr0, rax
    mov rax, cr4
    or rax, 0x600
    mov cr4, rax

    mov rdi, r12
    call kmain
1:
    cli
    hlt
    jmp 1b
.size _start, . - _start
"#
);

fn halt_forever() -> ! {
    loop {
        // SAFETY: IF=0, halting until an NMI (or forever) is always safe.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Last-resort panic handler. Uses raw COM1 I/O so it also works before the
/// serial device has been initialised (writes are simply lost then).
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    serial::_print(format_args!("\n[PANIC] {}\n", info));
    halt_forever()
}

fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

/// Sum the memory-map lengths that represent actual RAM.
///
/// `Reserved` entries include firmware holes and the PCI/MMIO windows above
/// RAM (e.g. a 12 GiB "reserved" gap on a 1 GiB QEMU machine), so they must
/// not be counted as RAM for the mode line.
fn ram_bytes(info: &X86BootInfo) -> u64 {
    let mut total = 0u64;
    for entry in info.memory_map.entries.iter().take(info.memory_map.count) {
        if matches!(
            entry.kind,
            MemoryKind::Conventional
                | MemoryKind::BootServices
                | MemoryKind::Reclaimable
                | MemoryKind::Kernel
        ) {
            total = total.saturating_add(entry.len);
        }
    }
    total
}

/// C entry point, called from `_start` with `RDI = &X86BootInfo`.
#[no_mangle]
pub extern "C" fn kmain(boot_info: *const X86BootInfo) -> ! {
    serial::init();

    kprintln!();
    kprintln!("rkos 0.2.0 (x86_64) -- M1 bring-up");
    kprintln!(
        "[kernel] entered in long mode, RDI=0x{:016x}",
        boot_info as u64
    );

    if boot_info.is_null() {
        kprintln!("[kernel] FATAL: null BootInfo pointer");
        halt_forever();
    }

    // Copy the handoff onto the kernel stack before the CR3 switch. There are
    // two reasons: (a) the loader only *prefers* a page below 1 GiB, so the
    // original page may be outside the 4 GiB identity map, and (b) after
    // `mov cr3` the firmware mapping is gone. The stack is part of .bss and is
    // mapped by the kernel's own tables.
    //
    // SAFETY: the loader guarantees a valid, mapped X86BootInfo page in RDI
    // before jumping here; the pointer is page-aligned.
    let info_copy: X86BootInfo = unsafe { core::ptr::read(boot_info) };
    let info: &X86BootInfo = &info_copy;
    if !info.is_valid() {
        kprintln!(
            "[kernel] FATAL: bad BootInfo magic=0x{:016x} version={} header={}",
            info.magic,
            info.version,
            info.header_size
        );
        halt_forever();
    }
    kprintln!(
        "[kernel] BootInfo ok: magic=0x{:016x} version={} size={}B",
        info.magic,
        info.version,
        info.header_size
    );
    kprintln!(
        "[kernel] kernel: base=0x{:016x} size={} KiB",
        info.kernel_base,
        info.kernel_size / 1024
    );
    kprintln!(
        "[kernel] framebuffer: {}x{} stride={} px format={} base=0x{:016x} size={} KiB",
        info.framebuffer.width,
        info.framebuffer.height,
        info.framebuffer.stride,
        fb::format_name(info.framebuffer.pixel_format),
        info.framebuffer.base,
        info.framebuffer.size / 1024
    );
    kprintln!(
        "[kernel] memory map: {} entries, {} MiB conventional, {} MiB RAM",
        info.memory_map.count,
        mib(info.conventional_bytes()),
        mib(ram_bytes(info))
    );
    if info.rsdp != 0 {
        kprintln!(
            "[kernel] ACPI RSDP @0x{:016x} (not parsed in M1)",
            info.rsdp
        );
    } else {
        kprintln!("[kernel] no ACPI RSDP in BootInfo");
    }

    // SAFETY: single-threaded early boot; no exceptions are expected between
    // GDT/IDT installation and the first serial line.
    unsafe {
        gdt::init();
        kprintln!("[kernel] GDT + TSS loaded, IST1 ready for #DF");
        idt::init();
        kprintln!("[kernel] IDT loaded (vectors 0..=31, exception stubs)");
    }

    if cfg!(feature = "selftest-exception") {
        kprintln!("[selftest] executing ud2, expecting EXCEPTION vector=6");
        // SAFETY: deliberate invalid opcode to exercise the IDT path. The
        // exception handler prints on COM1 and halts; this never returns.
        unsafe {
            asm!("ud2");
        }
    }

    // SAFETY: page tables are static, zeroed and only touched here.
    let cr3 = unsafe { paging::init(info.framebuffer.base, info.framebuffer.size) };
    kprintln!(
        "[kernel] paging: identity 0..4 GiB, 2 MiB pages, CR3=0x{:016x}",
        cr3
    );
    // SAFETY: kernel code, stack, BootInfo and framebuffer are mapped.
    unsafe {
        paging::activate(cr3);
    }
    kprintln!(
        "[kernel] long mode + own page tables active (CR3=0x{:016x})",
        paging::current_cr3()
    );

    let rotation = PANEL_ROTATION_DEGREES;
    if rotation != 0 {
        kprintln!(
            "[kernel] PANEL_ROTATION={} deg (P1/DE TODO, not applied in M1)",
            rotation
        );
    }

    let usable_mib = mib(info.conventional_bytes());
    let mapped_mib = mib(ram_bytes(info));
    match fb::Screen::new(&info.framebuffer) {
        Some(mut screen) => {
            kprintln!(
                "[kernel] drawing {}x{} boot screen on GOP 0x{:016x}",
                screen.width(),
                screen.height(),
                info.framebuffer.base
            );
            fb::draw_boot_screen(&mut screen, info, cr3, usable_mib, mapped_mib, rotation);
            kprintln!("[kernel] M1 screen drawn, halting");
        }
        None => {
            kprintln!(
                "[kernel] FATAL: framebuffer not usable ({}x{}, stride {}, format {})",
                info.framebuffer.width,
                info.framebuffer.height,
                info.framebuffer.stride,
                info.framebuffer.pixel_format
            );
        }
    }

    halt_forever();
}
