//! EL0 entry, the EL0 exception vector and the SVC bridge.
//!
//! # How a process runs
//!
//! 1. [`run_until_exit`] installs a small private vector table
//!    (`rkos_usermode_vectors`) in `VBAR_EL1`, saves the kernel's callee-saved
//!    registers and stack pointer, switches `TTBR0_EL1` to the process
//!    address space and `eret`s to EL0.
//! 2. The two "lower EL, AArch64, synchronous" entries of that table build the
//!    same `ExceptionFrame` as `rkos_arch::vectors` and call
//!    [`rkos_usermode_svc`].
//! 3. SVCs are dispatched to the [`SyscallHandler`]; the frame's `x0` becomes
//!    the return value and the handler `eret`s back to EL0.
//! 4. `exit`/`exit_group` (and any user fault) restore `TTBR0_EL1`,
//!    `VBAR_EL1`, `SP_EL1` and the kernel's callee-saved registers, then
//!    return to the caller of [`run_until_exit`].
//!
//! All other vector slots are forwarded to whatever table was installed
//! before, so kernel exceptions still reach `rkos_arch::vectors`.
//!
//! ## The two kernel integration lines
//!
//! The runner is self-contained, so strictly only the start line is needed:
//!
//! ```rust,ignore
//! let result = rkos_usermode::entry::run_until_exit(&mut space, &ctx, &mut handler);
//! ```
//!
//! A kernel that wants to keep its own `VBAR_EL1` for the whole boot can
//! instead call the exported hook from `exception_handler` (one line, before
//! the dump):
//!
//! ```rust,ignore
//! rkos_usermode::entry::rkos_usermode_svc(frame as *const _ as *mut u64);
//! ```
//!
//! `frame` is `&rkos_arch::vectors::ExceptionFrame`; the pointer layout is
//! identical (x0..x30, sp, elr, spsr, esr, far, vector, pad).

use core::cell::UnsafeCell;

use rkos_linux_abi::Errno;

use crate::context::UserContext;
use crate::space::UserSpace;
use crate::syscall::SyscallHandler;

/// Result of [`run_until_exit`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunResult {
    /// `true` for a normal `exit`/`exit_group`.
    pub exited: bool,
    /// Exit code (or, when `exited == false`, a negative failure/signal code;
    /// [`RunResult::BLOCKED_CODE`] means "yielded, not exited").
    pub code: i32,
}

impl RunResult {
    /// Normal exit with `code`.
    pub const fn exit(code: i32) -> Self {
        Self { exited: true, code }
    }

    /// Sentinel exit code for a blocked (not exited) process.
    pub const BLOCKED_CODE: i32 = i32::MIN;

    /// The process yielded because a syscall would block.
    pub const fn blocked() -> Self {
        Self {
            exited: false,
            code: Self::BLOCKED_CODE,
        }
    }

    /// `true` when the process yielded instead of exiting.
    pub const fn is_blocked(&self) -> bool {
        !self.exited && self.code == Self::BLOCKED_CODE
    }

    /// The process faulted or could not be started.
    pub const fn failed(code: i32) -> Self {
        Self {
            exited: false,
            code,
        }
    }

    fn pack(self) -> u64 {
        ((self.code as u32 as u64) << 32) | self.exited as u64
    }

    fn unpack(value: u64) -> Self {
        Self {
            exited: value & 0xff != 0,
            code: (value >> 32) as u32 as i32,
        }
    }
}

/// Saved kernel state around the EL0 excursion.
#[repr(C)]
struct RunControl {
    ctx: *const UserContext,
    kernel_ttbr0: u64,
    kernel_vbar: u64,
    saved_sp: u64,
    x19: u64,
    x20: u64,
    x21: u64,
    x22: u64,
    x23: u64,
    x24: u64,
    x25: u64,
    x26: u64,
    x27: u64,
    x28: u64,
    x29: u64,
    x30: u64,
    result: u64,
}

#[derive(Clone, Copy)]
struct Active {
    space: *mut UserSpace,
    handler: *mut dyn SyscallHandler,
    ctrl: *mut RunControl,
}

struct Global(UnsafeCell<Option<Active>>);

// SAFETY: the runner is strictly single-threaded (one kernel CPU, interrupts
// masked) and `ACTIVE` is only touched while a process is running.
unsafe impl Sync for Global {}

static ACTIVE: Global = Global(UnsafeCell::new(None));

#[cfg(target_arch = "aarch64")]
pub use imp::*;

#[cfg(not(target_arch = "aarch64"))]
pub use host::*;

/// Run an EL0 process until it exits or faults.
///
/// On the bare-metal target this blocks the calling kernel thread and returns
/// when the user code calls `exit`/`exit_group` or takes a synchronous
/// exception. On a host build it returns [`RunResult::failed`] with `-ENOSYS`.
pub fn run_until_exit(
    space: &mut UserSpace,
    ctx: &UserContext,
    handler: &mut dyn SyscallHandler,
) -> RunResult {
    #[cfg(target_arch = "aarch64")]
    {
        imp::run(space, ctx, handler)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (space, ctx, handler);
        RunResult::failed(-(Errno::NoSys as i32))
    }
}

/// Terminate the currently running EL0 process from kernel code.
///
/// Used by a [`SyscallHandler`] implementation whose `ProcessApi::exit` is
/// called directly (the runner normally intercepts `exit`/`exit_group` before
/// dispatch). Never returns; halts if no process is active.
pub fn exit_current(code: i32) -> ! {
    #[cfg(target_arch = "aarch64")]
    {
        imp::exit_current(code)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = code;
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
mod host {
    /// Host stub: the SVC hook is a no-op, so callers can link the crate in
    /// tests without AArch64 assembly.
    ///
    /// # Safety
    /// No requirements; retained for ABI compatibility.
    #[no_mangle]
    pub unsafe extern "C" fn rkos_usermode_svc(_tf: *mut u64) {}
}

#[cfg(target_arch = "aarch64")]
mod imp {
    use super::*;

    use crate::context::SPSR_EL0T;

    use rkos_linux_abi::abi::NR;
    use rkos_linux_abi::{Syscall, SyscallArgs};

    use crate::space::{read_vbar_el1, write_vbar_el1};

    extern "C" {
        static rkos_usermode_vectors: u8;
    }

    // Forwarding targets for vector slots 0..15 (original VBAR_EL1 entries).
    // The assembly loads this array through `adrp`/`:lo12:`.
    #[no_mangle]
    pub static mut RKOS_UM_FWD: [u64; 16] = [0; 16];

    const FRAME_SIZE: u64 = 304;
    const FRAME_REST: u64 = FRAME_SIZE - 32;
    const SCRATCH0: u64 = FRAME_SIZE - 32;
    const SCRATCH1: u64 = FRAME_SIZE - 24;
    const SCRATCH2: u64 = FRAME_SIZE - 16;
    const X3_OFF: u64 = 3 * 8;
    const X4_OFF: u64 = 4 * 8;
    const X6_OFF: u64 = 6 * 8;
    const X8_OFF: u64 = 8 * 8;
    const X10_OFF: u64 = 10 * 8;
    const X12_OFF: u64 = 12 * 8;
    const X14_OFF: u64 = 14 * 8;
    const X16_OFF: u64 = 16 * 8;
    const X18_OFF: u64 = 18 * 8;
    const X20_OFF: u64 = 20 * 8;
    const X22_OFF: u64 = 22 * 8;
    const X24_OFF: u64 = 24 * 8;
    const X26_OFF: u64 = 26 * 8;
    const X28_OFF: u64 = 28 * 8;
    const X30_OFF: u64 = 30 * 8;
    const SP_OFF: u64 = 31 * 8;
    const ELR_OFF: u64 = 32 * 8;
    const SPSR_OFF: u64 = 33 * 8;
    const ESR_OFF: u64 = 34 * 8;
    const FAR_OFF: u64 = 35 * 8;
    const VECTOR_OFF: u64 = 36 * 8;

    const _: () = assert!(FRAME_SIZE as usize == core::mem::size_of::<ArchFrame>());

    /// Mirror of `rkos_arch::vectors::ExceptionFrame` for offset-safe access.
    #[repr(C)]
    struct ArchFrame {
        x: [u64; 31],
        sp: u64,
        elr: u64,
        spsr: u64,
        esr: u64,
        far: u64,
        vector: u64,
        _pad: u64,
    }

    const _: () = assert!(core::mem::offset_of!(ArchFrame, sp) == SP_OFF as usize);
    const _: () = assert!(core::mem::offset_of!(ArchFrame, elr) == ELR_OFF as usize);
    const _: () = assert!(core::mem::offset_of!(ArchFrame, spsr) == SPSR_OFF as usize);
    const _: () = assert!(core::mem::offset_of!(ArchFrame, esr) == ESR_OFF as usize);
    const _: () = assert!(core::mem::offset_of!(ArchFrame, far) == FAR_OFF as usize);
    const _: () = assert!(core::mem::offset_of!(ArchFrame, vector) == VECTOR_OFF as usize);

    core::arch::global_asm!(
        r#"
.section .text.rkos_usermode_vectors, "ax"
.balign 2048
.global rkos_usermode_vectors
.type rkos_usermode_vectors, %function

.macro RKOS_UM_FWD idx
    .balign 0x80
    adrp x16, RKOS_UM_FWD
    add x16, x16, #:lo12:RKOS_UM_FWD
    ldr x16, [x16, #(8 * \idx)]
    br x16
.endm

.macro RKOS_UM_VECTOR idx
    .balign 0x80
    msr spsel, #1
    sub sp, sp, #32
    stp x0, x1, [sp]
    str x2, [sp, #16]
    mov x0, #\idx
    b rkos_um_common
.endm

rkos_usermode_vectors:
    RKOS_UM_FWD 0
    RKOS_UM_FWD 1
    RKOS_UM_FWD 2
    RKOS_UM_FWD 3
    RKOS_UM_FWD 4
    RKOS_UM_FWD 5
    RKOS_UM_FWD 6
    RKOS_UM_FWD 7
    RKOS_UM_VECTOR 8
    RKOS_UM_FWD 9
    RKOS_UM_FWD 10
    RKOS_UM_FWD 11
    RKOS_UM_VECTOR 12
    RKOS_UM_FWD 13
    RKOS_UM_FWD 14
    RKOS_UM_FWD 15

.size rkos_usermode_vectors, . - rkos_usermode_vectors

rkos_um_common:
    sub sp, sp, #{frame_rest}
    str x3, [sp, #{x3_off}]
    ldr x1, [sp, #{scratch0}]
    str x1, [sp, #{x0_off}]
    ldr x1, [sp, #{scratch1}]
    str x1, [sp, #{x1_off}]
    ldr x1, [sp, #{scratch2}]
    str x1, [sp, #{x2_off}]
    str x0, [sp, #{vector_off}]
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

    mrs x1, spsr_el1
    and x1, x1, #0xf
    cmp x1, #0x5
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
    bl rkos_usermode_svc
    // Only reached for exceptions the runner does not handle: hand the frame
    // to the kernel's dump handler (and halt there).
    mov x0, sp
    bl exception_handler
3:  wfi
    b 3b
"#,
        frame_rest = const FRAME_REST,
        scratch0 = const SCRATCH0,
        scratch1 = const SCRATCH1,
        scratch2 = const SCRATCH2,
        x0_off = const 0u64,
        x1_off = const 8u64,
        x2_off = const 16u64,
        x3_off = const X3_OFF,
        x4_off = const X4_OFF,
        x6_off = const X6_OFF,
        x8_off = const X8_OFF,
        x10_off = const X10_OFF,
        x12_off = const X12_OFF,
        x14_off = const X14_OFF,
        x16_off = const X16_OFF,
        x18_off = const X18_OFF,
        x20_off = const X20_OFF,
        x22_off = const X22_OFF,
        x24_off = const X24_OFF,
        x26_off = const X26_OFF,
        x28_off = const X28_OFF,
        x30_off = const X30_OFF,
        sp_off = const SP_OFF,
        elr_off = const ELR_OFF,
        spsr_off = const SPSR_OFF,
        esr_off = const ESR_OFF,
        far_off = const FAR_OFF,
        vector_off = const VECTOR_OFF,
        frame_size = const FRAME_SIZE,
    );

    fn vectors() -> u64 {
        core::ptr::addr_of!(rkos_usermode_vectors) as u64
    }

    fn set_forwarders(original: u64) {
        // SAFETY: single-threaded; no other borrow of the static exists.
        let table = core::ptr::addr_of_mut!(RKOS_UM_FWD) as *mut u64;
        for index in 0..16usize {
            // SAFETY: index < 16.
            unsafe { core::ptr::write(table.add(index), original + index as u64 * 0x80) };
        }
        // SAFETY: make the stores visible before VBAR_EL1 is switched.
        unsafe {
            core::arch::asm!("dsb ish", "isb", options(nostack));
        }
    }

    pub(super) fn run(
        space: &mut UserSpace,
        ctx: &UserContext,
        handler: &mut dyn SyscallHandler,
    ) -> RunResult {
        if !ctx.is_aligned() || !ctx.is_el0() {
            return RunResult::failed(-(Errno::Inval as i32));
        }
        if !space.has_kernel_mappings() {
            return RunResult::failed(-(Errno::NoSys as i32));
        }
        let space_ptr: *mut UserSpace = space;
        // SAFETY: the trait object lives for the whole call. The `'static`
        // lifetime is erased only because the slot is a `static`; `ACTIVE` is
        // cleared before `run` returns.
        let handler_ptr: *mut dyn SyscallHandler =
            unsafe { core::mem::transmute(handler as *mut dyn SyscallHandler) };
        // A `wait4` handler may run another process (the child) inside its
        // syscall, which re-enters `run`. Save the outer runner state so the
        // parent keeps working when the nested run returns.
        let previous_active = unsafe { *ACTIVE.0.get() };
        let previous_forwarders = unsafe { RKOS_UM_FWD };
        let previous_root = crate::space::kernel_root();
        let kernel_vbar = read_vbar_el1();
        set_forwarders(kernel_vbar);
        // SAFETY: EL1, MMU on, only this CPU.
        let activation = match unsafe { space.activate() } {
            Ok(activation) => activation,
            Err(error) => return RunResult::failed(-(error.errno() as i32)),
        };
        // Top level: the activation's previous TTBR0 is the kernel root.
        // Nested (wait4 inside a syscall): `KERNEL_ROOT` already holds the
        // kernel root; `previous_ttbr0` is the *parent user* space, which must
        // not be used for a child execve's kernel clone.
        crate::space::set_kernel_root(if previous_root != 0 {
            previous_root
        } else {
            activation.previous_ttbr0()
        });
        let control = RunControl {
            ctx: ctx as *const UserContext,
            kernel_ttbr0: activation.previous_ttbr0(),
            kernel_vbar,
            saved_sp: 0,
            x19: 0,
            x20: 0,
            x21: 0,
            x22: 0,
            x23: 0,
            x24: 0,
            x25: 0,
            x26: 0,
            x27: 0,
            x28: 0,
            x29: 0,
            x30: 0,
            result: 0,
        };
        let control_ptr: *mut RunControl = &control as *const RunControl as *mut RunControl;
        // SAFETY: single-threaded; the previous slot is restored by
        // `leave_to_kernel` and cleared below.
        unsafe {
            *ACTIVE.0.get() = Some(Active {
                space: space_ptr,
                handler: handler_ptr,
                ctrl: control_ptr,
            });
            write_vbar_el1(vectors());
        }
        // SAFETY: the control block and context live on this stack frame until
        // the process exits; `leave_to_kernel` returns here.
        let packed = unsafe { enter_and_wait(control_ptr) };
        drop(activation);
        // Restore the outer state (0/None for the top-level call, the parent's
        // values when a `wait4` nested us).
        crate::space::set_kernel_root(previous_root);
        unsafe {
            RKOS_UM_FWD = previous_forwarders;
            *ACTIVE.0.get() = previous_active;
        }
        RunResult::unpack(packed)
    }

    #[unsafe(naked)]
    unsafe extern "C" fn enter_and_wait(control: *mut RunControl) -> u64 {
        core::arch::naked_asm!(
            "stp x19, x20, [x0, #{x19}]",
            "stp x21, x22, [x0, #{x21}]",
            "stp x23, x24, [x0, #{x23}]",
            "stp x25, x26, [x0, #{x25}]",
            "stp x27, x28, [x0, #{x27}]",
            "stp x29, x30, [x0, #{x29}]",
            "mov x9, sp",
            "str x9, [x0, #{saved_sp}]",
            "ldr x9, [x0, #{ctx}]",
            "ldr x10, [x9, #{sp}]",
            "msr sp_el0, x10",
            "ldr x10, [x9, #{pc}]",
            "msr elr_el1, x10",
            "ldr x10, [x9, #{pstate}]",
            "msr spsr_el1, x10",
            "ldr x10, [x9, #{tpidr}]",
            "msr tpidr_el0, x10",
            "isb",
            "ldp x0, x1, [x9, #0]",
            "ldp x2, x3, [x9, #16]",
            "ldp x4, x5, [x9, #32]",
            "ldp x6, x7, [x9, #48]",
            "ldr x8, [x9, #64]",
            "ldp x10, x11, [x9, #80]",
            "ldp x12, x13, [x9, #96]",
            "ldp x14, x15, [x9, #112]",
            "ldp x16, x17, [x9, #128]",
            "ldp x18, x19, [x9, #144]",
            "ldp x20, x21, [x9, #160]",
            "ldp x22, x23, [x9, #176]",
            "ldp x24, x25, [x9, #192]",
            "ldp x26, x27, [x9, #208]",
            "ldp x28, x29, [x9, #224]",
            "ldr x30, [x9, #240]",
            "ldr x9, [x9, #72]",
            "eret",
            ctx = const core::mem::offset_of!(RunControl, ctx),
            saved_sp = const core::mem::offset_of!(RunControl, saved_sp),
            sp = const core::mem::offset_of!(UserContext, sp),
            pc = const core::mem::offset_of!(UserContext, pc),
            pstate = const core::mem::offset_of!(UserContext, pstate),
            tpidr = const core::mem::offset_of!(UserContext, tpidr_el0),
            x19 = const core::mem::offset_of!(RunControl, x19),
            x21 = const core::mem::offset_of!(RunControl, x21),
            x23 = const core::mem::offset_of!(RunControl, x23),
            x25 = const core::mem::offset_of!(RunControl, x25),
            x27 = const core::mem::offset_of!(RunControl, x27),
            x29 = const core::mem::offset_of!(RunControl, x29),
        )
    }

    /// Restore the kernel and return to the caller of [`run`].
    #[unsafe(naked)]
    unsafe extern "C" fn leave_to_kernel(control: *mut RunControl) -> ! {
        core::arch::naked_asm!(
            "mov x9, x0",
            "ldr x10, [x9, #{kernel_ttbr0}]",
            "msr ttbr0_el1, x10",
            "isb",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            "ldr x10, [x9, #{kernel_vbar}]",
            "msr vbar_el1, x10",
            "isb",
            "ldr x10, [x9, #{saved_sp}]",
            "mov sp, x10",
            "ldp x19, x20, [x9, #{x19}]",
            "ldp x21, x22, [x9, #{x21}]",
            "ldp x23, x24, [x9, #{x23}]",
            "ldp x25, x26, [x9, #{x25}]",
            "ldp x27, x28, [x9, #{x27}]",
            "ldp x29, x30, [x9, #{x29}]",
            "ldr x0, [x9, #{result}]",
            "ret",
            kernel_ttbr0 = const core::mem::offset_of!(RunControl, kernel_ttbr0),
            kernel_vbar = const core::mem::offset_of!(RunControl, kernel_vbar),
            saved_sp = const core::mem::offset_of!(RunControl, saved_sp),
            result = const core::mem::offset_of!(RunControl, result),
            x19 = const core::mem::offset_of!(RunControl, x19),
            x21 = const core::mem::offset_of!(RunControl, x21),
            x23 = const core::mem::offset_of!(RunControl, x23),
            x25 = const core::mem::offset_of!(RunControl, x25),
            x27 = const core::mem::offset_of!(RunControl, x27),
            x29 = const core::mem::offset_of!(RunControl, x29),
        )
    }

    /// Restore every EL0 register from an `ExceptionFrame` and `eret`.
    #[unsafe(naked)]
    unsafe extern "C" fn eret_from_frame(frame: *mut u64) -> ! {
        core::arch::naked_asm!(
            "mov x9, x0",
            // Restore SP_EL1 to its value before the vector prologue allocated
            // the frame: tf + FRAME_SIZE. Without this every syscall would
            // leak the handler frame and eventually overflow the kernel stack.
            "add x10, x9, #{FRAME_SIZE}",
            "mov sp, x10",
            "ldr x10, [x9, #{SP_OFF}]",
            "msr sp_el0, x10",
            "ldr x10, [x9, #{ELR_OFF}]",
            "msr elr_el1, x10",
            "ldr x10, [x9, #{SPSR_OFF}]",
            "msr spsr_el1, x10",
            "isb",
            "ldp x0, x1, [x9, #0]",
            "ldp x2, x3, [x9, #16]",
            "ldp x4, x5, [x9, #32]",
            "ldp x6, x7, [x9, #48]",
            "ldr x8, [x9, #64]",
            "ldp x10, x11, [x9, #80]",
            "ldp x12, x13, [x9, #96]",
            "ldp x14, x15, [x9, #112]",
            "ldp x16, x17, [x9, #128]",
            "ldp x18, x19, [x9, #144]",
            "ldp x20, x21, [x9, #160]",
            "ldp x22, x23, [x9, #176]",
            "ldp x24, x25, [x9, #192]",
            "ldp x26, x27, [x9, #208]",
            "ldp x28, x29, [x9, #224]",
            "ldr x30, [x9, #240]",
            "ldr x9, [x9, #72]",
            "eret",
            FRAME_SIZE = const FRAME_SIZE,
            SP_OFF = const SP_OFF,
            ELR_OFF = const ELR_OFF,
            SPSR_OFF = const SPSR_OFF,
        )
    }

    fn exit_process(control: *mut RunControl, handler: *mut dyn SyscallHandler, code: i32) -> ! {
        // SAFETY: only called from the SVC hook while a process is active.
        unsafe {
            (*control).result = RunResult::exit(code).pack();
            (*handler).on_exit(code);
            leave_to_kernel(control)
        }
    }

    pub(super) fn exit_current(code: i32) -> ! {
        // SAFETY: only meaningful while a process is running; the slot is
        // cleared by `run` after `leave_to_kernel`.
        unsafe {
            match (*ACTIVE.0.get()).as_mut() {
                Some(active) => exit_process(active.ctrl, active.handler, code),
                None => rkos_arch::regs::halt(),
            }
        }
    }

    fn fault_process(control: *mut RunControl, code: i32) -> ! {
        // SAFETY: only called from the SVC hook while a process is active.
        unsafe {
            (*control).result = RunResult::failed(code).pack();
            leave_to_kernel(control)
        }
    }

    /// EL0 synchronous exception entry used by the runner's vector table.
    ///
    /// `tf` points to an `rkos_arch::vectors::ExceptionFrame`. SVCs are
    /// dispatched and the function returns to EL0; `exit` and faults return to
    /// the kernel caller of [`run_until_exit`]. It returns normally only when
    /// no process is active, in which case the vector prologue falls back to
    /// the kernel's own exception handler.
    ///
    /// This is also the hook a kernel can call from its own
    /// `exception_handler`.
    ///
    /// Materialise the EL0 register state from an exception frame.
    ///
    /// # Safety
    /// `tf` must point to a complete `ExceptionFrame` and `space` must be the
    /// address space active when the exception was taken.
    unsafe fn context_from_frame(tf: *mut u64) -> UserContext {
        let mut context = UserContext::new(0, 0);
        for (index, slot) in context.regs.iter_mut().enumerate() {
            // SAFETY: the vector prologue wrote all 31 registers.
            *slot = unsafe { *tf.add(index) };
        }
        // SAFETY: frame fields, see `ArchFrame`.
        context.sp = unsafe { *tf.add((SP_OFF / 8) as usize) };
        // SAFETY: frame field.
        context.pc = unsafe { *tf.add((ELR_OFF / 8) as usize) };
        // SAFETY: frame field.
        context.pstate = unsafe { *tf.add((SPSR_OFF / 8) as usize) };
        let tpidr: u64;
        // SAFETY: read-only thread pointer register.
        unsafe {
            core::arch::asm!("mrs {}, tpidr_el0", out(reg) tpidr, options(nomem, nostack))
        };
        context.tpidr_el0 = tpidr;
        context
    }

    /// Log an EL0 fault in enough detail to tell an invalid address from a
    /// stale instruction stream: ESR fields, the instruction word that is in
    /// memory at the reported `ELR`, the fault status code and the full
    /// register file the faulting instruction saw.
    ///
    /// The memory word is the important part: when it differs from the
    /// instruction the CPU executed, the I-cache did not see the bytes the
    /// loader wrote (HVF/KVM run on a real, separately maintained I-cache).
    ///
    /// # Safety
    /// `tf` must point to a complete `ExceptionFrame` and `space` must be the
    /// address space active when the exception was taken.
    unsafe fn dump_fault(
        tf: *mut u64,
        space: *mut UserSpace,
        esr: u64,
        far: u64,
        elr: u64,
        kind: &'static str,
    ) {
        let (spsr, sp, tpidr, sctlr, ttbr0, vbar): (u64, u64, u64, u64, u64, u64);
        // SAFETY: EL1, read-only system registers.
        unsafe {
            core::arch::asm!("mrs {}, spsr_el1", out(reg) spsr, options(nomem, nostack));
            core::arch::asm!("mrs {}, sp_el0", out(reg) sp, options(nomem, nostack));
            core::arch::asm!("mrs {}, tpidr_el0", out(reg) tpidr, options(nomem, nostack));
            core::arch::asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));
            core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
            core::arch::asm!("mrs {}, vbar_el1", out(reg) vbar, options(nomem, nostack));
        }
        // The EL0 instruction that is actually stored at the reported PC.
        let mut bytes = [0u8; 4];
        let insn = match unsafe { (&*space).read_bytes(elr & !3, &mut bytes) } {
            Ok(()) => u32::from_le_bytes(bytes),
            Err(_) => 0,
        };
        let ec = (esr >> 26) & 0x3f;
        let iss = esr & 0x01ff_ffff;
        rkos_log::logln!(
            "\r\nproc: fault: {} esr={:#010x} ec={:#04x} iss={:#08x} fsc={:#04x} wnr={}",
            kind,
            esr,
            ec,
            iss,
            esr & 0x3f,
            (esr >> 6) & 1
        );
        rkos_log::logln!(
            "proc: fault: far={:#018x} elr={:#018x} insn={:#010x} (memory)",
            far,
            elr,
            insn
        );
        rkos_log::logln!(
            "proc: fault: sp={:#018x} spsr={:#018x} tpidr={:#018x}",
            sp,
            spsr,
            tpidr
        );
        rkos_log::logln!(
            "proc: fault: sctlr={:#018x} ttbr0={:#018x} vbar={:#018x}",
            sctlr,
            ttbr0,
            vbar
        );
        let mut index = 0usize;
        while index + 4 <= 31 {
            // SAFETY: the vector prologue wrote all 31 registers.
            let a = unsafe { *tf.add(index) };
            let b = unsafe { *tf.add(index + 1) };
            let c = unsafe { *tf.add(index + 2) };
            let d = unsafe { *tf.add(index + 3) };
            rkos_log::log!(
                "proc: fault: x{:02}={:#018x} x{:02}={:#018x} x{:02}={:#018x} x{:02}={:#018x}\r\n",
                index,
                a,
                index + 1,
                b,
                index + 2,
                c,
                index + 3,
                d
            );
            index += 4;
        }
        while index < 31 {
            let value = unsafe { *tf.add(index) };
            rkos_log::log!("proc: fault: x{:02}={:#018x}\r\n", index, value);
            index += 1;
        }
    }

    /// # Safety
    /// `tf` must point to a valid, fully populated `ExceptionFrame`.
    #[no_mangle]
    pub unsafe extern "C" fn rkos_usermode_svc(tf: *mut u64) {
        // SAFETY: single-threaded; the slot is only set while a process runs.
        let active = unsafe { (*ACTIVE.0.get()).as_mut() };
        let Some(active) = active else {
            return;
        };
        // SAFETY: the vector prologue built a complete frame at `tf`.
        let vector = unsafe { *tf.add((VECTOR_OFF / 8) as usize) };
        if vector != 8 && vector != 12 {
            return;
        }
        // SAFETY: frame field.
        let esr = unsafe { *tf.add((ESR_OFF / 8) as usize) };
        let ec = (esr >> 26) & 0x3f;
        if ec != 0x15 {
            let far = unsafe { *tf.add((FAR_OFF / 8) as usize) };
            let elr = unsafe { *tf.add((ELR_OFF / 8) as usize) };
            let kind = match ec {
                0x24 | 0x25 => "data abort",
                0x20 | 0x21 => "instruction abort",
                0x26 => "sp alignment",
                0x22 => "pc alignment",
                _ => "EL0 exception",
            };
            // SAFETY: the frame is complete; the active space is the one the
            // fault belongs to. Dump what is needed to tell a bad address from
            // a bad instruction stream: the instruction word in memory at
            // ELR plus the registers the faulting instruction actually saw.
            unsafe { dump_fault(tf, active.space, esr, far, elr, kind) };
            // The kernel handler reports the crash with its PID.
            // SAFETY: the handler owns the active slot during this call.
            unsafe { (*active.handler).on_fault(esr, far, elr, kind) };
            // Data/instruction abort, alignment fault, ... : end the run
            // instead of halting the whole kernel in the dump handler.
            fault_process(active.ctrl, -(Errno::Fault as i32));
        }

        // SAFETY: frame fields.
        let number = unsafe { *tf.add(8) };
        let args = unsafe {
            SyscallArgs::new(
                *tf.add(0),
                *tf.add(1),
                *tf.add(2),
                *tf.add(3),
                *tf.add(4),
                *tf.add(5),
            )
        };
        if number == NR::exit || number == NR::exit_group {
            exit_process(active.ctrl, active.handler, args.a0 as i32);
        }
        let call = Syscall { number, args };
        // Hand the EL0 register state to the handler: `fork` derives the child's
        // start context from it, `wait4` keeps it to resume the parent.
        // SAFETY: the frame is complete and `active` is valid during the call.
        let context = unsafe { context_from_frame(tf) };
        unsafe { (*active.handler).set_context(context) };
        // SAFETY: the trait object was installed by `run` and lives until the
        // process returns; the space pointer is equally valid.
        let result = unsafe { (*active.handler).syscall(call, &mut *active.space) };
        // A blocking syscall (or a used-up quantum) yields to the kernel
        // scheduler. The handler stored the resume context (x0 = syscall
        // result) through `set_context`/`ProcessService`; the runner only
        // returns to the kernel.
        // SAFETY: the handler owns the active slot during this call.
        if unsafe { (*active.handler).take_block() } {
            unsafe {
                (*active.ctrl).result = RunResult::blocked().pack();
                leave_to_kernel(active.ctrl)
            }
        }
        // A successful execve replaced the address space. Switch to the new
        // entry point with a zeroed register file and the new stack.
        // SAFETY: the handler owns the active slot during this call.
        if let Some(exec) = unsafe { (*active.handler).take_exec() } {
            unsafe {
                for index in 0..31 {
                    *tf.add(index) = 0;
                }
                *tf.add(31) = exec.sp;
                *tf.add(32) = exec.entry;
                *tf.add(33) = SPSR_EL0T;
                core::arch::asm!(
                    "msr tpidr_el0, {tpidr}",
                    "isb",
                    tpidr = in(reg) exec.tpidr_el0,
                    options(nostack)
                );
            }
            unsafe { eret_from_frame(tf) }
        }
        let value = match result {
            Ok(value) => value,
            Err(error) => error.neg() as u64,
        };
        // SAFETY: frame field. On AArch64 the SVC exception already saves the
        // address of the *next* instruction in ELR_EL1, so it must not be
        // advanced again (doing so skips one guest instruction and was the
        // cause of the musl -ENOSYS runaway).
        unsafe { *tf.add(0) = value };
        // SAFETY: the frame is complete; restore all registers and return to EL0.
        unsafe { eret_from_frame(tf) }
    }
}
