#!/usr/bin/env bash
# Host-side gates for the rkos std thread/sync/TLS PAL (Phase C).
#
#   1. `rkos-sys` wrappers (futex/clone/TLS/errno) with the mock dispatcher,
#   2. the PAL primitives (Mutex/Condvar/RwLock/Once/Parker) compiled verbatim
#      with a deterministic futex backend,
#   3. the real futex backend (timeout arithmetic, EINTR/ETIMEDOUT/ENOSYS),
#   4. the key-based TLS layout arithmetic,
#   5. static checks that every `target_os = "rkos"` dispatch arm exists.
#
# Requires no kernel and no QEMU. The QEMU proof (std-thread-demo) needs the
# kernel `clone(CLONE_VM)` + futex support and is run separately by the lead.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

PAL=std-port/patches/std/sys/pal/rkos

echo "== rkos-sys host tests =="
( cd crates/rkos-sys && cargo test --quiet )

echo "== thread/sync/TLS PAL host tests =="
( cd std-port/dev-thread && cargo test --quiet )

echo "== dispatch patches reference the PAL =="
for f in \
  "$PAL/thread.rs" \
  "$PAL/sync/mod.rs" "$PAL/sync/futex.rs" "$PAL/sync/mutex.rs" \
  "$PAL/sync/condvar.rs" "$PAL/sync/rwlock.rs" "$PAL/sync/once.rs" \
  "$PAL/sync/thread_parking.rs" \
  "$PAL/thread_local/mod.rs" "$PAL/thread_local/key.rs" "$PAL/thread_local/layout.rs"
do
  [ -f "$f" ] || { echo "missing PAL file: $f" >&2; exit 1; }
done
for f in \
  std-port/patches/std/sys/thread/mod.rs \
  std-port/patches/std/sys/sync/mutex/mod.rs \
  std-port/patches/std/sys/sync/condvar/mod.rs \
  std-port/patches/std/sys/sync/rwlock/mod.rs \
  std-port/patches/std/sys/sync/once/mod.rs \
  std-port/patches/std/sys/sync/futex/mod.rs \
  std-port/patches/std/sys/sync/thread_parking/mod.rs \
  std-port/patches/std/sys/thread_local/mod.rs
do
  grep -q 'target_os = "rkos"' "$f" || { echo "missing rkos arm: $f" >&2; exit 1; }
done
# The PAL tree is included in the build overlay; every arm's module path must
# resolve to a file (guarded by the explicit list above), and std-core's
# pal/rkos/mod.rs must declare the three modules.
grep -q 'pub mod thread;' std-port/patches/std/sys/pal/rkos/mod.rs
grep -q 'pub mod sync;' std-port/patches/std/sys/pal/rkos/mod.rs
grep -q 'pub mod thread_local;' std-port/patches/std/sys/pal/rkos/mod.rs

echo "std-thread host gates: PASS"
