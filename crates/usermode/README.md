# rkos-usermode

EL0 user-mode runner for rkos (AArch64, QEMU virt): per-process user address
space, ELF loader, initial Linux stack, `eret` entry and the SVC bridge.

## Files

| File | Purpose |
|---|---|
| `src/space.rs` | `UserSpace`: private TTBR0 page tables (4 KiB, 4 level, 48-bit VA), `map`/`unmap`/`translate`/`activate`/`destroy`, `brk`, `UserMemory` implementation |
| `src/elf.rs` | Defensive ELF64 loader: `ET_EXEC`, static `ET_DYN`, `PT_LOAD`, BSS, `R_AARCH64_RELATIVE` |
| `src/context.rs` | `UserContext`, `SPSR_EL0T`, bare `eret` helper |
| `src/entry.rs` | own EL0 vector table, `rkos_usermode_svc`, `run_until_exit`, `exit_current` |
| `src/stack.rs` | Linux initial stack (`argc`/`argv`/`envp`/`auxv`) |
| `src/syscall.rs` | `SyscallHandler` trait (incl. `take_exec`), `ExecContext`, a small `BasicSyscalls` handler |
| `src/devices.rs` | `/dev/fb0` + `/dev/input0` ABI: canonical `linux-abi::ioctl` FbInfo/FbMode, 8-byte `rkos_hid::wire` records |
| `src/frame.rs` | frame source (free-RAM bump allocator on target, host allocator in tests) |
| `testdata/hello-musl` | static AArch64 musl hello (397,600 bytes) |
| `testdata/phase-b.rs` / `phase-b` | userland acceptance: fb0 mmap/pixel, input record, execve |
| `examples/inspect_elf.rs` | host tool that loads a real ELF into a mock space |

## Address-space design and the kernel-identity limitation

The rkos kernel still executes from its **identity map** in TTBR0 (the
high-half alias in TTBR1 exists but the kernel does not run there yet).
`UserSpace::new()` therefore deep-copies the kernel identity mappings (MMIO +
all RAM, privileged) into a *fresh* page-table tree owned by the process. The
kernel code, vector table, kernel stack, heap, page tables and initramfs stay
reachable while EL0 has its own TTBR0. EL0 cannot access the copied entries
(`AP_USER = 0`).

Consequences:

* user mappings that collide with the copied kernel map fail with
  `MapError::KernelReserved`;
* the 2 MiB block at `0x4000_0000` is dropped from the copy and reserved for
  `brk`, but the kernel image starts at `0x4020_0000`, so the default brk
  window is small. The kernel glue relocates `brk` to
  `0x2000_0000..0x3F00_0000` and anonymous `mmap` to `0x20_0000_0000` in
  `kernel/src/linux.rs`.
* the stack at `0x3F_0000_0000` is unaffected.

## Kernel integration (exact API)

```rust
// start a process (the only mandatory line):
let result: rkos_usermode::entry::RunResult =
    rkos_usermode::entry::run_until_exit(&mut space, &ctx, &mut handler);

// optional: keep the kernel's own VBAR and call the SVC hook from
// rkos_arch::vectors::exception_handler instead:
unsafe { rkos_usermode::entry::rkos_usermode_svc(frame as *const _ as *mut u64) };
```

`run_until_exit` installs its own 2 KiB vector table in `VBAR_EL1` for the
duration of the process and forwards all non-EL0-synchronous slots to the
previous table. The vector prologue matches `rkos_arch::vectors::ExceptionFrame`
exactly. The SVC handler returns `-errno` in `x0`; `exit`/`exit_group` leave
EL0 and make `run_until_exit` return `RunResult { exited, code }`.

The C ABI hook is:

```rust
#[no_mangle]
pub unsafe extern "C" fn rkos_usermode_svc(tf: *mut u64);
```

`tf` points at an `ExceptionFrame` (`x0..x30`, `sp`, `elr`, `spsr`, `esr`,
`far`, `vector`, pad). The function returns normally only if no process is
active; the vector prologue then falls back to `exception_handler`.

## Kernel feature (Phase B)

`crates/kernel/kernel` gains a `linux-abi` feature and `src/linux.rs`:
it opens the RKPK system package (`system.rkos`), mounts it via `rkos-vfs`,
starts **`/system/start`** as the first EL0 process and dispatches syscalls via
`rkos-syscalls::dispatch`. `brk`/`mmap`/`munmap`/`mprotect`/`mremap` are
handled in the glue because they need page-table changes; `ppoll` returns `0`.

Devices (canonical ABI in `rkos-linux-abi`):

* `/dev/fb0`: `FBIOGETINFO` (24 B), `FBIOGETMODE`/`FBIOSETMODE` (8 B),
  `FBIOFLUSH`; `mmap` maps the ramfb/GOP surface, write access only for
  `/system/start` (DE). ramfb is preferred (`ramfb::init_default`); GOP falls
  back read-only-mode (`SETMODE` -> `EOPNOTSUPP`).
* `/dev/input0`: 8-byte `rkos_hid::wire` records, nonblocking `EAGAIN`, blocking
  read polls the virtio-input driver. Only key presses are forwarded today
  (`poll_key`); pointer/release records are the next step.
* `execve` builds a fresh `UserSpace` (failure leaves the old image intact),
  installs it and returns to the new entry in the same process.
* `fork_from`/`clone_for_child` eagerly copy all user pages (no COW) and share
  foreign/device mappings.
* The provisional ET_EXEC window at `0x6000_0000` (16 MiB) is removed from the
  copied kernel map and reserved in the frame allocator, so `de.elf`/apps
  linked there can be loaded as normal user images.

`brk`/anonymous `mmap` use relocated windows (`0x2000_0000` / `0x20_0000_0000`)
because the kernel identity map occupies the standard Linux windows.

## Phase C status (shared memory / IPC)

The syscall layer (`rkos-syscalls`) already contains `memfd_create`,
`ftruncate`, AF_UNIX `SOCK_SEQPACKET`, `sendmsg`/`recvmsg` with `SCM_RIGHTS`
and `poll`. The remaining kernel-side work is the `FileTable` backend in
`rkos-vfs` plus `fork`/scheduling in the runner; this crate exposes the
hooks (`take_exec`, `UserSpace::map_physical`) but does not implement the
socket/memfd objects itself.

## Build and test

```bash
# host unit + integration tests (ELF parser, relocations, address space)
cd crates/usermode
cargo test --target x86_64-unknown-linux-gnu

# target build (default target is aarch64-unknown-none)
cargo build

# inspect a real binary on the host
cargo run --target x86_64-unknown-linux-gnu --example inspect_elf -- testdata/hello-musl

# kernel with the Linux ABI (from the repository root)
(cd crates/kernel/kernel-boot && cargo build --release --features linux-abi)
scripts/linux-abi-test.sh          # builds, boots QEMU headless, PASS/SKIP/FAIL

# default boot (feature off)
(cd crates/kernel/kernel-boot && cargo build --release)
```

`testdata/hello-musl` was built with:

```bash
rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
      -C strip=symbols -C linker=aarch64-linux-gnu-gcc \
      -o testdata/hello-musl hello.rs
```

(The plain `rustc` command needs an AArch64-capable linker; on this host
`cc` is x86-64, so `-C linker=aarch64-linux-gnu-gcc` is required.)

## Test results (2026-12-03)

* host: 8 ELF tests + 7 address-space tests + 4 doc-tests ignored, all green;
* `aarch64-unknown-none` build green;
* QEMU `--features linux-abi`:
  `hello from syscall abi`, `hello from linux abi`, `BUSYBOX_ALIVE`,
  `linux-abi: test OK` -> `scripts/linux-abi-test.sh` PASS;
* QEMU feature on **without** initramfs: `linux-abi: initramfs not found`
  followed by `rkos> shell ready` (fbcon fallback);
* QEMU default build (feature off) with initramfs: `fs: initramfs 8033 KiB`
  followed by `rkos> shell ready`;
* **de.elf als `/system/start`** (RKPK): `de: compositor 1024x768, backbuffer
  3 MiB`, `de: first frame (full) presented` — der Desktop-Prozess zeichnet;
* Phase B QEMU (`scripts/phase-b-test.sh`, before the RKPK migration):
  `phase-b: fb0 mmap + pixel write/read OK`, `phase-b: input record
  kind=1 flags=1 code=0 value=97 OK`, `phase-b: write access denied OK`,
  `hello from linux abi`, `PHASE-B: PASS`.

## Open points

* The kernel still runs from the identity map; a future change should move it
  to TTBR1, which would let `UserSpace` use an empty TTBR0 and the standard
  `0x4000_0000`/`0x5000_0000` brk/mmap windows.
* `mprotect` is accepted but does not change permissions (RELRO not enforced);
  `mremap` only supports MAYMOVE to a fresh mapping.
* Only `R_AARCH64_RELATIVE` relocations are implemented (`IRELATIVE`,
  `GLOB_DAT`, `JUMP_SLOT` return `ENOEXEC`).
* `fork`/`execve`/signals are not wired into the runner yet; the
  `rkos_proc::{ContextSwitch, AddressSpace, ExecBackend}` traits are still
  unimplemented.
* `AT_RANDOM` uses a fixed non-secret pattern until an RNG exists.
