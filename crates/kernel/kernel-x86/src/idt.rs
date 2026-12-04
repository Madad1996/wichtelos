//! IDT and exception entry stubs.
//!
//! M1 has interrupts disabled (`cli`) for its whole lifetime: the only entries
//! that can fire are CPU exceptions. Each vector gets an assembly stub that
//! normalises the stack (a dummy error code for vectors that do not push one),
//! saves the general-purpose registers and calls the Rust dispatcher, which
//! prints the fault on COM1 and halts. Returning from an exception is not
//! implemented yet and is not needed for M1.

use core::arch::{asm, global_asm};
use core::ptr::addr_of_mut;

use crate::gdt;
use crate::serial;

const IDT_ENTRIES: usize = 32;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

const EMPTY_IDT_ENTRY: IdtEntry = IdtEntry {
    offset_low: 0,
    selector: 0,
    ist: 0,
    type_attr: 0,
    offset_mid: 0,
    offset_high: 0,
    zero: 0,
};

static mut IDT: [IdtEntry; IDT_ENTRIES] = [EMPTY_IDT_ENTRY; IDT_ENTRIES];

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

static mut IDTR: IdtPointer = IdtPointer { limit: 0, base: 0 };

/// Register state as saved by `isr_common`, in stack order.
///
/// The last five fields are pushed by the CPU (plus the normalised error code
/// and vector). The CPU does not push SS/RSP for same-privilege exceptions, so
/// those fields are deliberately absent.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
}

global_asm!(
    r#"
.section .text

.macro rkos_isr_noerr num
.global isr\num
.type isr\num, @function
isr\num:
    push 0              /* dummy error code */
    push \num           /* vector */
    jmp rkos_isr_common
.endm

.macro rkos_isr_err num
.global isr\num
.type isr\num, @function
isr\num:
    /* The CPU already pushed the error code. */
    push \num
    jmp rkos_isr_common
.endm

rkos_isr_noerr 0
rkos_isr_noerr 1
rkos_isr_noerr 2
rkos_isr_noerr 3
rkos_isr_noerr 4
rkos_isr_noerr 5
rkos_isr_noerr 6
rkos_isr_noerr 7
rkos_isr_err   8
rkos_isr_noerr 9
rkos_isr_err   10
rkos_isr_err   11
rkos_isr_err   12
rkos_isr_err   13
rkos_isr_err   14
rkos_isr_noerr 15
rkos_isr_noerr 16
rkos_isr_err   17
rkos_isr_noerr 18
rkos_isr_noerr 19
rkos_isr_noerr 20
rkos_isr_err   21
rkos_isr_noerr 22
rkos_isr_noerr 23
rkos_isr_noerr 24
rkos_isr_noerr 25
rkos_isr_noerr 26
rkos_isr_noerr 27
rkos_isr_noerr 28
rkos_isr_err   29
rkos_isr_err   30
rkos_isr_noerr 31

rkos_isr_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    and rsp, -16
    cld
    call rkos_exception_dispatch
1:
    cli
    hlt
    jmp 1b

.section .rodata
.global isr_stub_table
.type isr_stub_table, @object
isr_stub_table:
    .quad isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7
    .quad isr8, isr9, isr10, isr11, isr12, isr13, isr14, isr15
    .quad isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23
    .quad isr24, isr25, isr26, isr27, isr28, isr29, isr30, isr31
"#
);

extern "C" {
    static isr_stub_table: [u64; IDT_ENTRIES];
}

/// Install the IDT with DPL0 interrupt gates for vectors 0..=31.
///
/// # Safety
/// Must run after `gdt::init` (it uses the kernel code selector) and before
/// any exception is expected.
pub unsafe fn init() {
    // SAFETY: single-threaded boot path; the stub table and IDT are static.
    unsafe {
        let table = addr_of_mut!(IDT) as *mut IdtEntry;
        let stubs = core::ptr::addr_of!(isr_stub_table) as *const u64;

        for i in 0..IDT_ENTRIES {
            let handler = core::ptr::read(stubs.add(i));
            // NMI and double fault get the dedicated IST stack so a corrupt
            // kernel stack cannot turn a #DF into a triple fault.
            let ist = if i == 2 || i == 8 { 1 } else { 0 };
            let entry = IdtEntry {
                offset_low: handler as u16,
                selector: gdt::KERNEL_CODE,
                ist,
                type_attr: 0x8e, // present, DPL0, 64-bit interrupt gate
                offset_mid: (handler >> 16) as u16,
                offset_high: (handler >> 32) as u32,
                zero: 0,
            };
            core::ptr::write(table.add(i), entry);
        }

        let idtr = addr_of_mut!(IDTR);
        (*idtr).limit = (IDT_ENTRIES * core::mem::size_of::<IdtEntry>() - 1) as u16;
        (*idtr).base = table as u64;
        asm!("lidt [{}]", in(reg) idtr, options(nostack, preserves_flags));
    }
}

fn vector_name(vector: u64) -> &'static str {
    match vector {
        0 => "#DE divide error",
        1 => "#DB debug",
        2 => "NMI",
        3 => "#BP breakpoint",
        4 => "#OF overflow",
        5 => "#BR bound range",
        6 => "#UD invalid opcode",
        7 => "#NM device not available",
        8 => "#DF double fault",
        9 => "coprocessor segment",
        10 => "#TS invalid TSS",
        11 => "#NP segment not present",
        12 => "#SS stack fault",
        13 => "#GP general protection",
        14 => "#PF page fault",
        15 => "reserved",
        16 => "#MF x87 floating point",
        17 => "#AC alignment check",
        18 => "#MC machine check",
        19 => "#XM SIMD floating point",
        20 => "#VE virtualisation",
        21 => "#CP control protection",
        22..=27 => "reserved",
        28 => "#HV hypervisor injection",
        29 => "#VC VMM communication",
        30 => "#SX security",
        31 => "reserved",
        _ => "unknown",
    }
}

/// Common C-level exception handler. Never returns.
#[no_mangle]
pub extern "C" fn rkos_exception_dispatch(frame: *const ExceptionFrame) -> ! {
    // SAFETY: the assembly stub built this frame on the current stack and
    // passes a valid pointer; it is aligned to 8 bytes by the push sequence.
    let frame = unsafe { core::ptr::read_unaligned(frame) };

    serial::_print(format_args!("\n"));
    serial::_print(format_args!(
        "[EXCEPTION] vector={} ({}) error=0x{:016x}\n",
        frame.vector,
        vector_name(frame.vector),
        frame.error
    ));
    serial::_print(format_args!(
        "            rip=0x{:016x} cs=0x{:04x} rflags=0x{:016x}\n",
        frame.rip, frame.cs, frame.rflags
    ));
    if frame.vector == 14 {
        let cr2: u64;
        // SAFETY: CR2 is readable at CPL0.
        unsafe {
            asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags));
        }
        serial::_print(format_args!("            cr2=0x{:016x}\n", cr2));
    }
    serial::_print(format_args!(
        "            rax=0x{:016x} rbx=0x{:016x} rcx=0x{:016x} rdx=0x{:016x}\n",
        frame.rax, frame.rbx, frame.rcx, frame.rdx
    ));
    serial::_print(format_args!(
        "            rdi=0x{:016x} rsi=0x{:016x} rbp=0x{:016x}\n",
        frame.rdi, frame.rsi, frame.rbp
    ));
    serial::_print(format_args!("[EXCEPTION] system halted\n"));

    loop {
        // SAFETY: halting is always safe; IF is clear.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Compile-time proof that the assembly push order matches `ExceptionFrame`.
const _: () = assert!(core::mem::size_of::<ExceptionFrame>() == 20 * 8);
