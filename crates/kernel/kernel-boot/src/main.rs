//! Bare-metal kernel entry point.
#![no_std]
#![no_main]

mod boot;

use rkos_kernel_core::kernel_main;

/// x0 carries the physical address of the BootInfo tree from the bootloader
/// (0 when booted directly for bring-up). The global heap and allocator live in
/// `rkos_kernel_core::heap`.
#[no_mangle]
pub extern "C" fn kmain(boot_info: u64) -> ! {
    kernel_main(boot_info)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    rkos_kernel_core::panic_report(info)
}
