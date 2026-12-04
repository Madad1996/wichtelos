//! rkos kernel core (bare metal, AArch64).
//!
//! The kernel boots the machine: UART, MMU, heap, exceptions, timer, VFS and
//! the `/system/start` EL0 start. It contains no desktop, theme, framebuffer drawing or
//! app policy; those live in userland (see `docs/STRUCTURE.md`).
//!
//! The PL011 UART shell is the emergency console when no system package `/system/start` is
//! available.
#![no_std]

extern crate alloc;

use core::sync::atomic::{AtomicU32, Ordering};

pub mod clock;
pub mod console;
pub mod emergency;
pub mod process;
pub mod modules;
pub mod net;
pub mod process_api;
pub mod smp;
#[cfg(feature = "usb-selftest")]
pub mod usb;
pub mod watchdog;

pub use rkos_arch as arch;
pub use rkos_drivers as drivers;
pub use rkos_mm::{heap, mmu};

/// Generic timer helpers, re-exported under the kernel's `timer` path.
pub mod timer {
    pub use rkos_arch::timer::*;
}

pub use drivers::uart::PanicWriter;

/// Write formatted ASCII to the PL011 UART (the log sink writer).
pub fn print_fmt(args: core::fmt::Arguments) {
    use core::fmt::Write;
    let mut uart = drivers::uart::Uart::new();
    let _ = uart.write_fmt(args);
}

/// Install the PL011 UART as the global log writer (first call wins).
pub fn init_logging() {
    rkos_log::install(|s| {
        drivers::uart::Uart::new().puts(s);
    });
    rkos_log::install_clock(arch::timer::now_ms);
}

/// Formatted UART output without an automatic newline.
#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {
        rkos_log::log!($($arg)*)
    };
}

/// Formatted UART output with a trailing `\r\n`.
#[macro_export]
macro_rules! kprintln {
    () => {
        rkos_log::logln!()
    };
    ($($arg:tt)*) => {
        rkos_log::logln!($($arg)*)
    };
}

/// Bare-metal kernel entry, called from `_start` after BSS clear and `VBAR_EL1`
/// setup. `x0` is the raw handover pointer from the boot loader (0 on the
/// QEMU `-kernel` bring-up path).
#[allow(unreachable_code)]
#[no_mangle]
pub extern "C" fn kernel_main(boot_info: u64) -> ! {
    let mut uart = drivers::uart::Uart::new();
    unsafe { uart.init() };
    init_logging();

    // LLVM may use NEON for memset/memcpy; enable FP/SIMD before Rust code.
    arch::enable_fp_simd();

    kprintln!(
        "\r\nrkos kernel: boot OK (bare metal aarch64, EL{})",
        arch::current_el()
    );
    kprintln!(
        "rkos kernel: boot cpu mpidr={:#x}",
        arch::regs::mpidr()
    );
    match smp::secondary_mpidr() {
        Some(mpidr) => kprintln!("rkos kernel: secondary cpu parked at entry, mpidr={:#x}", mpidr),
        None => kprintln!("rkos kernel: no secondary cpu reached the entry"),
    }
    kprintln!("rkos kernel: boot_info={:#x}", boot_info);
    timer::report();

    let boot = match boot_info_ref(boot_info) {
        Handoff::Valid(bi) => {
            kprintln!(
                "rkos kernel: BootInfo v{} kernel={:#x} size={:#x} memregions={}",
                bi.version, bi.kernel_base, bi.kernel_size, bi.memory_map.count
            );
            Some(bi)
        }
        Handoff::Direct => {
            kprintln!(
                "rkos kernel: kein BootInfo (Direktboot, boot_info={:#x})",
                boot_info
            );
            None
        }
        Handoff::Unsupported(version) => {
            kprintln!(
                "rkos kernel: BootInfo v{} wird nicht unterstuetzt (min v{}, aktuell v{})",
                version,
                rkos_common::bootinfo::MIN_VERSION,
                rkos_common::bootinfo::VERSION
            );
            kprintln!("rkos kernel: alter Bootloader? Bitte system.rkos/v3-Bootloader verwenden - Halt.");
            arch::halt()
        }
        Handoff::Invalid(version) => {
            kprintln!("rkos kernel: BootInfo v{} ist ungueltig/korrupt - Halt.", version);
            arch::halt()
        }
    };

    let layout = unsafe { mmu::init(boot, boot_info) };
    if let Some(layout) = layout {
        kprintln!(
            "rkos kernel: MMU enabled (identity map, {} tables)",
            layout.tables
        );
    } else {
        kprintln!("rkos kernel: MMU init failed - continuing without MMU");
    }
    heap::init();
    // Arm the heap's OOM hook first, then keep the handoff framebuffer ready
    // for the last-resort screen. Both are allocation-free on the failure
    // path; an OOM during the framebuffer setup still gets the UART/rklog
    // report.
    heap::set_oom_hook(emergency::oom_hook);
    emergency::init(boot);
    print_boot_info(boot);

    clock::init();

    #[cfg(feature = "usb-selftest")]
    usb::probe();

    #[cfg(feature = "selftest-bootinfo")]
    bootinfo_selftest();
    heap::selftest();
    #[cfg(feature = "selftest-oom")]
    oom_selftest();
    #[cfg(feature = "selftest-mmu")]
    mmu_selftest();
    #[cfg(feature = "selftest-exception")]
    exception_selftest();
    #[cfg(feature = "net-selftest")]
    net_selftest();

    watchdog::start();
    modules::init(boot);

    // Hand the machine to `/system/start` (EL0) from the system package. If
    // there is no package or no start entry, the UART shell stays available.
    let ran_init = process::run(boot);
    if ran_init {
        kprintln!("start: /system/start exited, falling back to the UART emergency shell");
    } else {
        kprintln!("start: kein /system/start im System-Paket, UART-Notkonsole");
    }
    run_uart_shell()
}

/// Kernel log ring adapter for the userland `rklog` viewer (terminal crate).
struct KernelLog {
    cursor: AtomicU32,
}

impl rkos_terminal::log::Kmsg for KernelLog {
    fn read_record(&self) -> Option<alloc::vec::Vec<u8>> {
        let mut buffer = [0u8; 256];
        let cursor = self.cursor.load(Ordering::Relaxed);
        let (seq, len) = rkos_log::read_line(cursor, &mut buffer)?;
        self.cursor.store(seq, Ordering::Relaxed);
        Some(buffer[..len].to_vec())
    }

    fn has_more(&self) -> bool {
        rkos_log::readable(self.cursor.load(Ordering::Relaxed))
    }

    fn clear(&self) -> bool {
        rkos_log::clear();
        self.cursor.store(0, Ordering::Relaxed);
        true
    }
}

static KERNEL_LOG: KernelLog = KernelLog {
    cursor: AtomicU32::new(0),
};

/// Last-resort kernel panic report: UART plus one structured `rklog` error
/// record with `file:line`. Never returns.
pub fn panic_report(info: &core::panic::PanicInfo) -> ! {
    {
        // SAFETY: panic path, interrupts masked, last-resort UART access.
        unsafe {
            let _ = crate::drivers::uart::PANIC.write_fmt(format_args!("panic: {}\r\n", info));
        }
    }
    let mut text = emergency::AsciiBuf::new();
    let _ = core::fmt::Write::write_fmt(&mut text, format_args!("panic: {}", info));
    if let Some(location) = info.location() {
        let _ = core::fmt::Write::write_fmt(
            &mut text,
            format_args!(" [{}:{}]", location.file(), location.line()),
        );
    }
    emergency::report("rkos: Kernel-Panic", &[text.as_str()])
}

/// Emergency console: UART + the terminal crate's line editor/shell. No
/// framebuffer, no desktop, no app filesystem policy.
fn run_uart_shell() -> ! {
    use alloc::string::String;
    use rkos_terminal::{Session, ShellContext};

    let mut io = console::KernelUartIo::new();
    let mut context = ShellContext::new(0, String::new());
    context.version = "0.2.0 (kernel)";
    context.reboot = None;
    context.now = None;
    context.kmsg = Some(&KERNEL_LOG);
    kprint!("rkos> shell ready (terminal prompt is rkos:/>)\r\n");
    Session::new(&mut io, context).run()
}

/// Handoff classification: direct boot, supported v3 package, or an old /
/// malformed BootInfo that must not be silently ignored.
enum Handoff {
    Direct,
    Valid(&'static rkos_common::BootInfo),
    Unsupported(u16),
    Invalid(u16),
}

/// Validate the raw `x0` handover pointer from the boot loader.
fn boot_info_ref(raw: u64) -> Handoff {
    if raw == 0 || raw & 7 != 0 {
        return Handoff::Direct;
    }
    let ram_end = mmu::ram_end();
    if raw < mmu::RAM_BASE
        || raw.saturating_add(core::mem::size_of::<rkos_common::BootInfo>() as u64) > ram_end
    {
        return Handoff::Direct;
    }
    let magic = unsafe { core::ptr::read_volatile(raw as *const u64) };
    if magic != rkos_common::MAGIC {
        return Handoff::Direct;
    }
    let bi = unsafe { &*(raw as *const rkos_common::BootInfo) };
    if !(rkos_common::bootinfo::MIN_VERSION..=rkos_common::bootinfo::VERSION).contains(&bi.version) {
        return Handoff::Unsupported(bi.version);
    }
    if !bi.is_valid() {
        return Handoff::Invalid(bi.version);
    }
    Handoff::Valid(bi)
}

fn print_boot_info(boot: Option<&'static rkos_common::BootInfo>) {
    let Some(bi) = boot else {
        return;
    };
    kprintln!(
        "rkos kernel: BootInfo kernel_base={:#x} kernel_size={:#x} memregions={}",
        bi.kernel_base,
        bi.kernel_size,
        bi.memory_map.count
    );
    kprintln!(
        "rkos kernel: framebuffer base={:#x} size={:#x} {}x{} stride={} format={}",
        bi.framebuffer.base,
        bi.framebuffer.size,
        bi.framebuffer.width,
        bi.framebuffer.height,
        bi.framebuffer.stride,
        bi.framebuffer.pixel_format
    );
    if bi.cmdline_len > 0 {
        kprintln!("rkos kernel: cmdline=\"{}\"", bi.cmdline_str());
    }
}

#[cfg(feature = "selftest-bootinfo")]
fn bootinfo_selftest() {
    use rkos_common::{FrameBuffer, MemoryEntry, MemoryKind};

    static mut FAKE: rkos_common::BootInfo = rkos_common::BootInfo::new();
    static BAD_MAGIC: u64 = 0xDEAD_BEEF_DEAD_BEEF;

    // SAFETY: single-threaded boot, the static is only touched here.
    unsafe {
        let fake: &mut rkos_common::BootInfo = &mut *core::ptr::addr_of_mut!(FAKE);
        fake.kernel_base = 0x4020_0000;
        fake.kernel_size = 0x30_0000;
        fake.fdt_base = 0x4F00_0000;
        fake.memory_map.count = 3;
        fake.memory_map.entries[0] = MemoryEntry {
            base: 0x4000_0000,
            len: 0x4000_0000,
            kind: MemoryKind::Conventional,
            attributes: 0,
        };
        fake.memory_map.entries[1] = MemoryEntry {
            base: 0x0900_0000,
            len: 0x1000,
            kind: MemoryKind::Device,
            attributes: 1,
        };
        fake.memory_map.entries[2] = MemoryEntry {
            base: 0x4020_0000,
            len: 0x30_0000,
            kind: MemoryKind::Kernel,
            attributes: 0,
        };
        fake.framebuffer = FrameBuffer {
            base: 0x4C00_0000,
            size: 1024 * 768 * 4,
            width: 1024,
            height: 768,
            stride: 1024,
            pixel_format: 0,
        };
        let cmdline = b"console=ttyAMA0 selftest=bootinfo";
        fake.cmdline[..cmdline.len()].copy_from_slice(cmdline);
        fake.cmdline_len = cmdline.len();
    }

    let raw = core::ptr::addr_of!(FAKE) as u64;
    match boot_info_ref(raw) {
        Some(bi) => {
            kprintln!("selftest: BootInfo OK (magic/version valid at {:#x})", raw);
            print_boot_info(Some(bi));
            mmu::report_memory_map(Some(bi));
            if bi.memory_map.count == 3
                && bi.framebuffer.width == 1024
                && bi.framebuffer.height == 768
            {
                kprintln!("selftest: BootInfo fields OK (regions=3, framebuffer=1024x768)");
            } else {
                kprintln!("selftest: FAIL - BootInfo fields wrong");
            }
        }
        None => kprintln!("selftest: FAIL - valid fake BootInfo was rejected"),
    }

    let bad_raw = core::ptr::addr_of!(BAD_MAGIC) as u64;
    if boot_info_ref(bad_raw).is_none() {
        kprintln!("selftest: invalid BootInfo correctly rejected");
    } else {
        kprintln!("selftest: FAIL - invalid BootInfo accepted");
    }
}

#[cfg(feature = "selftest-oom")]
fn oom_selftest() -> ! {
    kprintln!("selftest: heap OOM - requesting 64 MiB from an 8 MiB arena");
    let vec: alloc::vec::Vec<u8> = alloc::vec::Vec::with_capacity(64 * 1024 * 1024);
    kprintln!(
        "selftest: BUG - huge allocation unexpectedly succeeded ({} bytes)",
        vec.capacity()
    );
    arch::halt()
}

#[cfg(feature = "selftest-exception")]
fn exception_selftest() -> ! {
    kprintln!("selftest: exception - executing svc #0 now");
    unsafe { core::arch::asm!("svc #0", options(nostack)) };
    // An SVC always traps; reaching this point means the vectors are broken.
    kprintln!("selftest: BUG - svc #0 returned");
    arch::halt()
}

#[cfg(feature = "selftest-mmu")]
fn mmu_selftest() -> ! {
    #[repr(align(4096))]
    struct Page([u8; 4096]);

    static mut ALIAS_PAGE: Page = Page([0; 4096]);
    static mut MAPPED_PAGE: Page = Page([0; 4096]);

    let alias_pa = core::ptr::addr_of_mut!(ALIAS_PAGE) as u64;
    let alias_va = mmu::HIGH_BASE + alias_pa;
    kprintln!(
        "selftest: MMU - identity pa={:#x}, high-half alias={:#x}",
        alias_pa,
        alias_va
    );
    unsafe {
        core::ptr::write_volatile(alias_va as *mut u64, 0xDEAD_BEEF_CAFE_BABE);
        let via_identity = core::ptr::read_volatile(alias_pa as *const u64);
        if via_identity != 0xDEAD_BEEF_CAFE_BABE {
            kprintln!(
                "selftest: FAIL - high-half alias read back {:#x}",
                via_identity
            );
            arch::halt();
        }
    }
    kprintln!("selftest: MMU high-half alias readback OK");

    // Regression: block descriptors must translate with their real size. A
    // 2 MiB L2 block used to be treated as a 4 KiB page, so unaligned addresses
    // inside the identity RAM came back with a truncated physical address.
    for (name, va, want) in [
        ("identity L2 block", 0x4020_1234u64, 0x4020_1234u64),
        (
            "high-half L2 block",
            mmu::HIGH_BASE + 0x4020_1234,
            0x4020_1234u64,
        ),
        ("identity L1 block", 0x4000_1234u64, 0x4000_1234u64),
    ] {
        match mmu::walk(va) {
            Some(w) if w.pa == want => kprintln!(
                "selftest: MMU {} walk({:#x}) -> pa={:#x} OK",
                name,
                va,
                w.pa
            ),
            Some(w) => {
                kprintln!(
                    "selftest: FAIL - MMU {} walk({:#x}) -> pa={:#x}, want {:#x}",
                    name,
                    va,
                    w.pa,
                    want
                );
                arch::halt();
            }
            None => {
                kprintln!("selftest: FAIL - MMU {} walk({:#x}) unmapped", name, va);
                arch::halt();
            }
        }
    }

    let mapped_pa = core::ptr::addr_of_mut!(MAPPED_PAGE) as u64;
    let mapped_va = 0x1_0000_0000u64; // 4 GiB, currently unmapped
    match mmu::map_page(mapped_va, mapped_pa, mmu::MapFlags::KERNEL_RW) {
        Ok(()) => kprintln!(
            "selftest: MMU map_page({:#x} -> {:#x}) OK",
            mapped_va,
            mapped_pa
        ),
        Err(e) => {
            kprintln!("selftest: FAIL - map_page: {:?}", e);
            arch::halt();
        }
    }
    unsafe {
        core::ptr::write_volatile(mapped_va as *mut u64, 0x1122_3344_5566_7788);
        let via_va = core::ptr::read_volatile(mapped_va as *const u64);
        let via_pa = core::ptr::read_volatile(mapped_pa as *const u64);
        if via_va != 0x1122_3344_5566_7788 || via_pa != 0x1122_3344_5566_7788 {
            kprintln!("selftest: FAIL - mapped page readback");
            arch::halt();
        }
    }
    kprintln!("selftest: MMU mapped page readback OK");
    match mmu::unmap_page(mapped_va) {
        Ok(true) => kprintln!("selftest: MMU unmap_page({:#x}) OK", mapped_va),
        other => {
            kprintln!("selftest: FAIL - unmap_page: {:?}", other);
            arch::halt();
        }
    }

    kprintln!(
        "selftest: MMU - triggering Data Abort at {:#x} now",
        mapped_va
    );
    unsafe {
        core::ptr::read_volatile(mapped_va as *const u64);
    }
    kprintln!("selftest: BUG - unmapped access did not fault");
    arch::halt()
}

/// Bring up virtio-net and the smoltcp stack (`rkos-net`) for `scripts/net-test.sh`.
///
/// The selftest pings the QEMU user-net gateway (10.0.2.2) and then runs a TCP
/// echo listener on port 5555, so the harness can verify ICMP and TCP from the
/// host.  It never returns: QEMU keeps the echo service alive until the test
/// timeout.  Compiled only with `--features net-selftest`.
#[cfg(feature = "net-selftest")]
fn net_selftest() {
    use rkos_net::{Ipv4Address, NetError};

    kprintln!("net: selftest start (virtio-net + smoltcp)");
    // SAFETY: boot-time, single-threaded, no other virtio-net user; the kernel
    // never initialised the driver before.
    let Some(virtio) = (unsafe { drivers::virtio_net::VirtioNet::init() }) else {
        kprintln!("net: kein virtio-net");
        return;
    };
    let mac = virtio.mac();
    let link_up = virtio.link_up();
    kprintln!(
        "net: virtio-net mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], link_up
    );
    if !link_up {
        kprintln!("net: Link ist down, selftest uebersprungen");
        return;
    }
    let Some(mut net) = rkos_net::Network::new(virtio) else {
        kprintln!("net: Network::new fehlgeschlagen");
        return;
    };
    net.set_static(
        Ipv4Address::new(10, 0, 2, 15),
        24,
        Ipv4Address::new(10, 0, 2, 2),
    );

    // Seed the stack's timestamp before the first ping: `ping()` records
    // `sent_ms` from the last `poll()`, so without this the first RTT would be
    // measured from time zero instead of from the actual send.
    net.poll(timer::now_ms());

    // ICMP: ping the QEMU user-net gateway.
    if let Some(request) = net.ping(Ipv4Address::new(10, 0, 2, 2)) {
        let deadline = timer::now_ms().saturating_add(2_000);
        let mut pong = false;
        while timer::now_ms() < deadline {
            net.poll(timer::now_ms());
            if let Some(reply) = net.ping_result(request) {
                kprintln!("net: ping 10.0.2.2 ok, {} ms", reply.rtt_ms);
                pong = true;
                break;
            }
        }
        if !pong {
            kprintln!("net: ping 10.0.2.2 timeout");
        }
    } else {
        kprintln!("net: ping konnte nicht gestartet werden");
    }

    // TCP: echo on port 5555 (hostfwd from scripts/net-test.sh).
    let Some(mut listener) = net.tcp_listen(5555) else {
        kprintln!("net: tcp listen fehlgeschlagen");
        return;
    };
    kprintln!("net: tcp echo auf 5555 bereit");
    let mut buffer = [0u8; 512];
    loop {
        net.poll(timer::now_ms());
        while let Some(connection) = net.tcp_accept(&mut listener) {
            loop {
                net.poll(timer::now_ms());
                match net.tcp_read(connection, &mut buffer) {
                    Ok(0) => {
                        // No data buffered: stop when the peer closed.
                        if !net.tcp_connected(connection) {
                            break;
                        }
                    }
                    Ok(n) => {
                        let _ = net.tcp_write(connection, &buffer[..n]);
                    }
                    Err(NetError::NotReady) => {}
                    Err(_) => break,
                }
            }
            net.tcp_close(connection);
        }
        // Avoid a hot spin while no client is connected.
        timer::sleep_ms(1);
    }
}
