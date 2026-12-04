//! The saved EL0 register context and the bare `eret` entry.
//!
//! The full process runner in [`crate::entry`] uses its own save/restore
//! around this context so that `exit` can return to the kernel caller. The
//! standalone [`enter`] helper is the minimal variant: switch to EL0 and never
//! come back; it is useful with a kernel-side vector hook.

use rkos_linux_abi::Errno;

/// `SPSR_EL1` value for EL0t with all interrupts masked (D/A/I/F = 1).
pub const SPSR_EL0T: u64 = 0x3C0;

/// Register state of an EL0 process.
///
/// `repr(C)` and field order match the offsets used by the entry assembly.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserContext {
    /// x0..x30.
    pub regs: [u64; 31],
    /// Stack pointer (`SP_EL0`).
    pub sp: u64,
    /// Program counter (`ELR_EL1`).
    pub pc: u64,
    /// Saved program status (`SPSR_EL1`); usually [`SPSR_EL0T`].
    pub pstate: u64,
    /// Thread pointer (`TPIDR_EL0`).
    pub tpidr_el0: u64,
}

const _: () = assert!(core::mem::size_of::<UserContext>() == 280);
const _: () = assert!(core::mem::offset_of!(UserContext, regs) == 0);
const _: () = assert!(core::mem::offset_of!(UserContext, sp) == 248);
const _: () = assert!(core::mem::offset_of!(UserContext, pc) == 256);
const _: () = assert!(core::mem::offset_of!(UserContext, pstate) == 264);
const _: () = assert!(core::mem::offset_of!(UserContext, tpidr_el0) == 272);

impl UserContext {
    /// A context that starts at `pc` with stack pointer `sp`.
    pub const fn new(pc: u64, sp: u64) -> Self {
        Self {
            regs: [0; 31],
            sp,
            pc,
            pstate: SPSR_EL0T,
            tpidr_el0: 0,
        }
    }

    /// Set argument register `index` (0..=5) for the Linux ABI.
    pub fn set_arg(&mut self, index: usize, value: u64) {
        if index < 6 {
            self.regs[index] = value;
        }
    }

    /// Read argument register `index` (0..=5).
    pub const fn arg(&self, index: usize) -> u64 {
        if index < 6 {
            self.regs[index]
        } else {
            0
        }
    }

    /// `true` when `SP_EL0` is 16-byte and `PC` is 4-byte aligned.
    pub const fn is_aligned(&self) -> bool {
        self.sp & 0xF == 0 && self.pc & 3 == 0
    }

    /// `true` when the context is in EL0t.
    pub const fn is_el0(&self) -> bool {
        self.pstate & 0x1f == 0
    }
}

/// Enter EL0 with `ctx` and execute until an exception.
///
/// # Safety
/// The caller must have arranged a working EL0 exception path (vector table +
/// SVC hook) and an address space in which `ctx.pc`/`ctx.sp` are mapped.
pub unsafe fn enter(ctx: &UserContext) -> Result<(), Errno> {
    if !ctx.is_aligned() || !ctx.is_el0() {
        return Err(Errno::Inval);
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: checked above; the caller guarantees the exception path.
        unsafe { enter_naked(ctx as *const UserContext) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = ctx;
        Err(Errno::NoSys)
    }
}

/// Load every EL0 register from `ctx` and `eret`.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn enter_naked(ctx: *const UserContext) -> ! {
    core::arch::naked_asm!(
        // x9 = context pointer; program the system registers first.
        "ldr x10, [x0, #{sp}]",
        "msr sp_el0, x10",
        "ldr x10, [x0, #{pc}]",
        "msr elr_el1, x10",
        "ldr x10, [x0, #{pstate}]",
        "msr spsr_el1, x10",
        "ldr x10, [x0, #{tpidr}]",
        "msr tpidr_el0, x10",
        "isb",
        "mov x9, x0",
        // Restore x0..x30; x9 is loaded last because it is the base register.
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
        sp = const core::mem::offset_of!(UserContext, sp),
        pc = const core::mem::offset_of!(UserContext, pc),
        pstate = const core::mem::offset_of!(UserContext, pstate),
        tpidr = const core::mem::offset_of!(UserContext, tpidr_el0),
    )
}
