//! AArch64 exception vectors (16 entries, 0x80 bytes apart) and the common
//! dump handler.
//!
//! The table is installed by the early boot code in `kernel-boot` right after
//! the BSS has been cleared (or via [`install`]) before `kmain` runs. Every vector entry is a
//! tiny stub (fits into the architecturally mandated 0x80-byte slot) that
//! switches to `SP_EL1`, pushes the vector index and branches to a shared
//! prologue. Synchronous/FIQ/SError vectors build a complete
//! [`ExceptionFrame`], call [`exception_handler`] and never return (dump +
//! halt). IRQ vectors build the same frame, call the registered Rust
//! [`irq_handler`] and restore every saved register before `eret`, so a timer
//! interrupt can return to the interrupted kernel code.
//!
//! The frame layout is `#[repr(C)]` and the assembly stores into the exact
//! field offsets (checked by compile-time assertions below).
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use rkos_log::{log, logln};

/// Saved register state at the time of the exception.
#[repr(C)]
pub struct ExceptionFrame {
    /// x0..x30.
    pub x: [u64; 31],
    /// Stack pointer of the interrupted context (SP_EL1 for EL1h, SP_EL0
    /// otherwise).
    pub sp: u64,
    /// ELR_EL1 at exception entry.
    pub elr: u64,
    /// SPSR_EL1 at exception entry.
    pub spsr: u64,
    /// ESR_EL1 at exception entry.
    pub esr: u64,
    /// FAR_EL1 at exception entry.
    pub far: u64,
    /// Vector index (0..15); 0 is "current EL with SP0, synchronous".
    pub vector: u64,
    /// Padding: keeps the frame 16-byte aligned (304 bytes).
    pub _pad: u64,
}

const _: () = assert!(core::mem::size_of::<ExceptionFrame>() == 304);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, x) == 0);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, sp) == 248);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, elr) == 256);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, spsr) == 264);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, esr) == 272);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, far) == 280);
const _: () = assert!(core::mem::offset_of!(ExceptionFrame, vector) == 288);

// Each stub saves x0/x1 into a 16-byte scratch slot and passes the vector
// index in x0, so the shared prologue can build the frame without needing a
// register that is not already preserved.
global_asm!(
    r#"
.section .text.vectors, "ax"
.align 11
.global rkos_vectors
.type rkos_vectors, %function

.macro RKOS_VECTOR idx
    .balign 0x80
    msr spsel, #1                  // always use SP_EL1 in the handler
    sub sp, sp, #32
    stp x0, x1, [sp]               // scratch: original x0, x1
    str x2, [sp, #16]              // scratch: original x2
    mov x0, #\idx                  // vector index (x0 saved above)
    b rkos_exc_common
.endm

.macro RKOS_IRQ_VECTOR idx
    .balign 0x80
    msr spsel, #1
    sub sp, sp, #32
    stp x0, x1, [sp]
    str x2, [sp, #16]
    mov x0, #\idx
    b rkos_irq_common
.endm

rkos_vectors:
    RKOS_VECTOR 0                  // current EL, SP0, synchronous
    RKOS_IRQ_VECTOR 1              // current EL, SP0, IRQ
    RKOS_VECTOR 2                  // current EL, SP0, FIQ
    RKOS_VECTOR 3                  // current EL, SP0, SError
    RKOS_VECTOR 4                  // current EL, SPx, synchronous
    RKOS_IRQ_VECTOR 5              // current EL, SPx, IRQ
    RKOS_VECTOR 6                  // current EL, SPx, FIQ
    RKOS_VECTOR 7                  // current EL, SPx, SError
    RKOS_VECTOR 8                  // lower EL, AArch64, SP0, synchronous
    RKOS_IRQ_VECTOR 9              // lower EL, AArch64, SP0, IRQ
    RKOS_VECTOR 10                 // lower EL, AArch64, SP0, FIQ
    RKOS_VECTOR 11                 // lower EL, AArch64, SP0, SError
    RKOS_VECTOR 12                 // lower EL, AArch64, SPx, synchronous
    RKOS_IRQ_VECTOR 13             // lower EL, AArch64, SPx, IRQ
    RKOS_VECTOR 14                 // lower EL, AArch64, SPx, FIQ
    RKOS_VECTOR 15                 // lower EL, AArch64, SPx, SError

.size rkos_vectors, . - rkos_vectors

// Build the full ExceptionFrame from the 32-byte scratch area and leave the
// frame pointer in x0. Used by the synchronous and the IRQ entry paths.
.macro RKOS_BUILD_FRAME
    sub sp, sp, #{frame_rest}
    str x3, [sp, #{x3_off}]           // preserve original x3 before scratch use
    ldr x1, [sp, #{scratch0}]
    str x1, [sp, #{x0_off}]
    ldr x1, [sp, #{scratch1}]
    str x1, [sp, #{x1_off}]
    ldr x1, [sp, #{scratch2}]
    str x1, [sp, #{x2_off}]
    str x0, [sp, #{vector_off}]       // vector index
    stp x4, x5,   [sp, #{x4_off}]
    stp x6, x7,   [sp, #{x6_off}]
    stp x8, x9,   [sp, #{x8_off}]
    stp x10, x11, [sp, #{x10_off}]
    stp x12, x13, [sp, #{x12_off}]
    stp x14, x15, [sp, #{x14_off}]
    stp x16, x17, [sp, #{x16_off}]
    stp x18, x19, [sp, #{x18_off}]
    stp x20, x21, [sp, #{x20_off}]
    stp x22, x23, [sp, #{x22_off}]
    stp x24, x25, [sp, #{x24_off}]
    stp x26, x27, [sp, #{x26_off}]
    stp x28, x29, [sp, #{x28_off}]
    str x30,      [sp, #{x30_off}]

    // Interrupted stack pointer: SP_EL1 for EL1h, otherwise SP_EL0.
    mrs x1, spsr_el1
    and x1, x1, #0xf
    cmp x1, #0x5                     // 0b0101 = EL1h
    b.ne 1f
    add x1, sp, #{frame_size}
    b 2f
1:  mrs x1, sp_el0
2:  str x1, [sp, #{sp_off}]

    mrs x1, elr_el1
    str x1, [sp, #{elr_off}]
    mrs x1, spsr_el1
    str x1, [sp, #{spsr_off}]
    mrs x1, esr_el1
    str x1, [sp, #{esr_off}]
    mrs x1, far_el1
    str x1, [sp, #{far_off}]

    mov x0, sp
.endm

rkos_exc_common:
    RKOS_BUILD_FRAME
    bl exception_handler
3:  wfi
    b 3b

rkos_irq_common:
    RKOS_BUILD_FRAME
    bl irq_handler

    // The Rust handler returned; SP is still the frame base. Restore the
    // interrupted stack pointer first (x1/x2 scratch), then all registers.
    mov x0, sp
    ldr x1, [x0, #{sp_off}]
    mrs x2, spsr_el1
    and x2, x2, #0xf
    cmp x2, #0x5
    b.ne 6f
    mov sp, x1
    b 7f
6:  msr sp_el0, x1
    add sp, sp, #{frame_size}
7:
    ldp x2, x3, [x0, #{x2_off}]
    ldp x4, x5, [x0, #{x4_off}]
    ldp x6, x7, [x0, #{x6_off}]
    ldp x8, x9, [x0, #{x8_off}]
    ldp x10, x11, [x0, #{x10_off}]
    ldp x12, x13, [x0, #{x12_off}]
    ldp x14, x15, [x0, #{x14_off}]
    ldp x16, x17, [x0, #{x16_off}]
    ldp x18, x19, [x0, #{x18_off}]
    ldp x20, x21, [x0, #{x20_off}]
    ldp x22, x23, [x0, #{x22_off}]
    ldp x24, x25, [x0, #{x24_off}]
    ldp x26, x27, [x0, #{x26_off}]
    ldp x28, x29, [x0, #{x28_off}]
    ldr x30, [x0, #{x30_off}]
    ldr x1, [x0, #{x1_off}]
    ldr x0, [x0, #{x0_off}]
    eret
"#,
    frame_size = const core::mem::size_of::<ExceptionFrame>(),
    frame_rest = const core::mem::size_of::<ExceptionFrame>() - 32,
    scratch0 = const core::mem::size_of::<ExceptionFrame>() - 32,
    scratch1 = const core::mem::size_of::<ExceptionFrame>() - 24,
    scratch2 = const core::mem::size_of::<ExceptionFrame>() - 16,
    x0_off = const core::mem::offset_of!(ExceptionFrame, x) + 0 * 8,
    x1_off = const core::mem::offset_of!(ExceptionFrame, x) + 1 * 8,
    x2_off = const core::mem::offset_of!(ExceptionFrame, x) + 2 * 8,
    x3_off = const core::mem::offset_of!(ExceptionFrame, x) + 3 * 8,
    x4_off = const core::mem::offset_of!(ExceptionFrame, x) + 4 * 8,
    x6_off = const core::mem::offset_of!(ExceptionFrame, x) + 6 * 8,
    x8_off = const core::mem::offset_of!(ExceptionFrame, x) + 8 * 8,
    x10_off = const core::mem::offset_of!(ExceptionFrame, x) + 10 * 8,
    x12_off = const core::mem::offset_of!(ExceptionFrame, x) + 12 * 8,
    x14_off = const core::mem::offset_of!(ExceptionFrame, x) + 14 * 8,
    x16_off = const core::mem::offset_of!(ExceptionFrame, x) + 16 * 8,
    x18_off = const core::mem::offset_of!(ExceptionFrame, x) + 18 * 8,
    x20_off = const core::mem::offset_of!(ExceptionFrame, x) + 20 * 8,
    x22_off = const core::mem::offset_of!(ExceptionFrame, x) + 22 * 8,
    x24_off = const core::mem::offset_of!(ExceptionFrame, x) + 24 * 8,
    x26_off = const core::mem::offset_of!(ExceptionFrame, x) + 26 * 8,
    x28_off = const core::mem::offset_of!(ExceptionFrame, x) + 28 * 8,
    x30_off = const core::mem::offset_of!(ExceptionFrame, x) + 30 * 8,
    sp_off = const core::mem::offset_of!(ExceptionFrame, sp),
    elr_off = const core::mem::offset_of!(ExceptionFrame, elr),
    spsr_off = const core::mem::offset_of!(ExceptionFrame, spsr),
    esr_off = const core::mem::offset_of!(ExceptionFrame, esr),
    far_off = const core::mem::offset_of!(ExceptionFrame, far),
    vector_off = const core::mem::offset_of!(ExceptionFrame, vector),
);

/// Install the vector table in `VBAR_EL1`.
///
/// The boot assembly already does this before entering `kmain`; the helper
/// exists for later per-CPU setup and for self-tests.
///
/// # Safety
/// Must run at EL1 with a valid, mapped vector table.
pub unsafe fn install() {
    extern "C" {
        static rkos_vectors: u8;
    }
    let addr = core::ptr::addr_of!(rkos_vectors) as u64;
    asm!("msr vbar_el1, {addr}", "isb", addr = in(reg) addr, options(nostack));
}

/// IRQ handler registered by the kernel (GIC ack/eoi, timer, watchdog).
pub type IrqHandler = fn(&ExceptionFrame);

static IRQ_HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Register the C-ABI IRQ handler called by [`irq_handler`].
///
/// Single-threaded bring-up: the kernel registers exactly one handler before
/// it unmasks IRQs. Passing a plain function pointer keeps `rkos-arch` free of
/// a dependency on the GIC/driver crate.
pub fn set_irq_handler(handler: IrqHandler) {
    IRQ_HANDLER.store(handler as usize, Ordering::SeqCst);
}

/// Rust entry point called from the EL1 IRQ vector after the frame is saved.
///
/// The assembly restores the full [`ExceptionFrame`] and executes `eret` when
/// this function returns.
#[no_mangle]
pub extern "C" fn irq_handler(frame: &ExceptionFrame) {
    let raw = IRQ_HANDLER.load(Ordering::SeqCst);
    if raw == 0 {
        // No GIC to acknowledge; report once per interrupt is too noisy, but
        // this path only happens if IRQs are unmasked before registration.
        logln!("irq: no handler registered (elr={:#x})", frame.elr);
        return;
    }
    // SAFETY: `raw` was stored from an `IrqHandler` and is never cleared; the
    // kernel is single-threaded and registers the handler before `enable_irqs`.
    let handler: IrqHandler = unsafe { core::mem::transmute(raw) };
    handler(frame);
}

/// Classify an ESR_EL1 value (and, for asynchronous vectors, the vector slot).
pub fn classify(esr: u64, vector: u64) -> &'static str {
    match vector {
        1 | 5 | 9 | 13 => "IRQ",
        2 | 6 | 10 | 14 => "FIQ",
        3 | 7 | 11 | 15 => "SError",
        _ => match (esr >> 26) & 0x3f {
            0x15 => "SVC",
            0x24 | 0x25 => "Data Abort",
            0x20 | 0x21 => "Instruction Abort",
            0x26 => "SP Alignment",
            0x22 => "PC Alignment",
            _ => "Unknown",
        },
    }
}

/// Human-readable name of the vector slot.
pub fn vector_name(vector: u64) -> &'static str {
    match vector {
        0 | 4 => "EL1 synchronous",
        1 | 5 => "EL1 IRQ",
        2 | 6 => "EL1 FIQ",
        3 | 7 => "EL1 SError",
        8 | 12 => "EL0 synchronous",
        9 | 13 => "EL0 IRQ",
        10 | 14 => "EL0 FIQ",
        11 | 15 => "EL0 SError",
        _ => "unknown vector",
    }
}

/// Exception level encoded in an SPSR value.
pub fn spsr_el(spsr: u64) -> u64 {
    (spsr >> 2) & 0b11
}

/// The common exception entry: dump everything and halt.
///
/// This function is called from the assembly prologue with a pointer to the
/// fully populated [`ExceptionFrame`] and never returns.
#[no_mangle]
pub extern "C" fn exception_handler(frame: &ExceptionFrame) -> ! {
    crate::regs::disable_irqs();

    let kind = classify(frame.esr, frame.vector);
    let el = spsr_el(frame.spsr);
    logln!(
        "\r\nEXCEPTION: {} esr={:#018x} elr={:#018x} far={:#018x} el={}",
        kind,
        frame.esr,
        frame.elr,
        frame.far,
        el
    );
    logln!(
        "EXCEPTION: vector={} ({})",
        frame.vector,
        vector_name(frame.vector)
    );
    logln!(
        "EXCEPTION: ec={:#04x} iss={:#06x} sp={:#018x} spsr={:#018x}",
        (frame.esr >> 26) & 0x3f,
        frame.esr & 0x1ff_ffff,
        frame.sp,
        frame.spsr
    );

    // Register dump: three registers per line, then the remainder. The frame
    // has exactly x0..x30 (31 entries); the old four-register block read
    // x[31] at i=28 and panicked *inside* the exception handler, hiding the
    // real fault. Keep every index strictly within `0..31`.
    let mut i = 0usize;
    while i + 3 <= 31 {
        log!(
            "x{:02}={:#018x} x{:02}={:#018x} x{:02}={:#018x}\r\n",
            i,
            frame.x[i],
            i + 1,
            frame.x[i + 1],
            i + 2,
            frame.x[i + 2]
        );
        i += 3;
    }
    while i < 31 {
        log!("x{:02}={:#018x}\r\n", i, frame.x[i]);
        i += 1;
    }

    logln!("EXCEPTION: system halted.");
    crate::regs::halt()
}
