//! GDT + TSS for the x86_64 kernel.
//!
//! The firmware already runs us in long mode with a valid GDT, but an OS
//! kernel must not rely on firmware descriptors: M1 installs a flat 64-bit
//! code/data pair and a TSS so the double-fault handler has a known-good stack
//! (IST1) even when the normal kernel stack is corrupt.

use core::arch::global_asm;
use core::mem::size_of;
use core::ptr::addr_of_mut;

/// 64-bit code selector (GDT index 1).
pub const KERNEL_CODE: u16 = 0x08;
/// 64-bit Task State Segment (Intel SDM Vol. 3, 7.2.2).
#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

const TSS_SIZE: usize = size_of::<Tss>();

static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: 0,
};

#[repr(C, align(16))]
struct GdtTable {
    entries: [u64; 5],
}

static mut GDT: GdtTable = GdtTable { entries: [0; 5] };

#[repr(C, packed)]
struct GdtPointer {
    limit: u16,
    base: u64,
}

static mut GDTR: GdtPointer = GdtPointer { limit: 0, base: 0 };

/// Dedicated stack for the double-fault handler (TSS IST1).
#[repr(C, align(16))]
struct DfStack([u8; 16 * 1024]);

static mut DF_STACK: DfStack = DfStack([0; 16 * 1024]);

extern "C" {
    static __stack_top: u8;
}

global_asm!(
    r#"
.section .text
.global rkos_gdt_load
.type rkos_gdt_load, @function
rkos_gdt_load:
    lgdt [rdi]
    /* Reload CS with a far return: push selector, push target, retfq. */
    push 0x08
    lea rax, [rip + rkos_gdt_cs]
    push rax
    retfq
rkos_gdt_cs:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov ax, 0x18
    ltr ax
    ret
.size rkos_gdt_load, . - rkos_gdt_load
"#
);

extern "C" {
    fn rkos_gdt_load(pointer: *const GdtPointer);
}

/// Encode a 16-byte system-segment descriptor for the TSS.
const fn tss_descriptor(base: u64, limit: u32) -> (u64, u64) {
    let low = (limit as u64 & 0xffff)
        | ((base & 0xffff) << 16)
        | (((base >> 16) & 0xff) << 32)
        | (0x89u64 << 40) // present, DPL0, type 0x9 (available 64-bit TSS)
        | (((limit as u64 >> 16) & 0x0f) << 48)
        | (((base >> 24) & 0xff) << 56);
    (low, base >> 32)
}

/// Install the kernel GDT and TSS.
///
/// # Safety
/// Must run on the boot CPU before any exception can occur.
pub unsafe fn init() {
    // SAFETY: single-threaded boot path; all statics are exclusively ours.
    unsafe {
        let tss = addr_of_mut!(TSS);
        (*tss).rsp0 = core::ptr::addr_of!(__stack_top) as u64;
        (*tss).ist[0] = core::ptr::addr_of!(DF_STACK) as u64 + size_of::<DfStack>() as u64;
        (*tss).iomap_base = TSS_SIZE as u16;

        let gdt = addr_of_mut!(GDT);
        (*gdt).entries[0] = 0; // null
        (*gdt).entries[1] = 0x00af_9a00_0000_ffff; // 64-bit code, DPL0
        (*gdt).entries[2] = 0x00af_9200_0000_ffff; // 64-bit data, DPL0
        let (low, high) = tss_descriptor(tss as u64, (TSS_SIZE - 1) as u32);
        (*gdt).entries[3] = low;
        (*gdt).entries[4] = high;

        let gdtr = addr_of_mut!(GDTR);
        (*gdtr).limit = (size_of::<GdtTable>() - 1) as u16;
        (*gdtr).base = gdt as u64;

        rkos_gdt_load(gdtr);
    }
}
