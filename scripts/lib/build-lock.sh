#!/usr/bin/env bash
# Global serialization for heavy rkos build steps.
#
# Every heavy script (build-apps.sh, build-de-elf.sh, make-release-image.sh,
# build-esp.sh, build-x86.sh, build-std.sh, make-utm-bundle.sh and the build /
# QEMU stages of verify-all.sh) takes the *same* exclusive flock on
# build/.build.lock.  Concurrent runs wait for each other instead of fighting
# over the shared Cargo target directories, build/apps, build/esp.img and
# dist/.
#
# The lock is reentrant across script boundaries: rkos_build_lock exports
# RKOS_BUILD_LOCK_HELD=1, and children inherit it.  A script invoked by
# another lock holder (make-release-image.sh -> build-de-elf.sh /
# build-apps.sh, build-esp.sh -> build-apps.sh, make-utm-bundle.sh ->
# make-release-image.sh, verify-all.sh -> build-apps.sh, ...) therefore reuses
# the parent's lock instead of deadlocking by re-opening build/.build.lock.
#
# usage: . scripts/lib/build-lock.sh
#        rkos_build_lock            # blocking; exits the caller on timeout
#        rkos_build_lock_try        # non-blocking; returns 1 when busy

RKOS_BUILD_LOCK_FILE="${RKOS_BUILD_LOCK_FILE:-build/.build.lock}"
RKOS_BUILD_LOCK_TIMEOUT="${RKOS_BUILD_LOCK_TIMEOUT:-1800}"

rkos_build_lock_held() {
  [ "${RKOS_BUILD_LOCK_HELD:-0}" = 1 ]
}

# Blocks until this process (or an ancestor) owns build/.build.lock.
rkos_build_lock() {
  if rkos_build_lock_held; then
    return 0
  fi
  mkdir -p "$(dirname "$RKOS_BUILD_LOCK_FILE")"
  exec 8>"$RKOS_BUILD_LOCK_FILE"
  if ! flock -n 8; then
    echo "build-lock: waiting for another build (flock $RKOS_BUILD_LOCK_FILE)" >&2
    if ! flock -w "$RKOS_BUILD_LOCK_TIMEOUT" 8; then
      echo "build-lock: timeout after ${RKOS_BUILD_LOCK_TIMEOUT}s" >&2
      return 1
    fi
    echo "build-lock: acquired" >&2
  fi
  RKOS_BUILD_LOCK_HELD=1
  export RKOS_BUILD_LOCK_HELD
}

# Non-blocking variant for scripts that want to report instead of wait.
rkos_build_lock_try() {
  if rkos_build_lock_held; then
    return 0
  fi
  mkdir -p "$(dirname "$RKOS_BUILD_LOCK_FILE")"
  exec 8>"$RKOS_BUILD_LOCK_FILE"
  if ! flock -n 8; then
    return 1
  fi
  RKOS_BUILD_LOCK_HELD=1
  export RKOS_BUILD_LOCK_HELD
  return 0
}
