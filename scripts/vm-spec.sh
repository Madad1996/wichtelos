#!/usr/bin/env bash
# Single source of truth for the rkos guest VM configuration.
#
# Every VM path is generated from this file:
#   * scripts/make-utm-bundle.sh -> run-qemu-mac.sh (QEMU fallback)
#                               -> rkos.utm/config.plist (UTM bundle)
#   * scripts/check-vm-parity.sh  verifies both against these values.
#
# Plain bash on purpose: source it (` . scripts/vm-spec.sh `), no JSON
# reader, no external dependency.  Running the file prints the spec.
#
# Keep guest-visible settings here, not in the generators.  If a value
# changes, rebuild the bundles and run scripts/check-vm-parity.sh.

# --- machine -----------------------------------------------------------------
RKOS_VM_MACHINE="virt"
# Acceleration: HVF (native, default) or TCG for reproducible debugging.
# `RKOS_VM_ACCEL=tcg` switches CPU/accel back to the emulated Cortex-A57.
RKOS_VM_ACCEL_MODE="${RKOS_VM_ACCEL:-hvf}"
case "$RKOS_VM_ACCEL_MODE" in
  hvf|hvf,*)
    RKOS_VM_CPU="${RKOS_VM_CPU:-host}"
    RKOS_VM_ACCEL="hvf"
    ;;
  tcg|tcg,*)
    RKOS_VM_CPU="${RKOS_VM_CPU:-cortex-a57}"
    RKOS_VM_ACCEL="tcg,thread=multi"
    ;;
  *)
    echo "vm-spec: unknown RKOS_VM_ACCEL=$RKOS_VM_ACCEL_MODE (hvf|tcg)" >&2
    exit 2
    ;;
esac
RKOS_VM_RAM_MIB=4096
# SMP=1: der Kernel parkt Secondaries am Entry; SMP>1 ist noch nicht freigegeben.
RKOS_VM_SMP=1

# --- guest-visible devices (same order in every output) ----------------------
# ramfb is exposed by UTM as the "virtio-ramfb" display hardware.
# virtio-sound-device is UTM's Sound card; UTM adds the Spice audiodev audio0.
# The virtio-input devices must be added explicitly: rkos has no PS/2 and no
# USB-HID driver, and UTM creates neither PS/2 nor USB input by itself.
RKOS_VM_DEVICES=(
  "ramfb"
  "virtio-keyboard-device"
  "virtio-tablet-device"
  "virtio-sound-device"
)
RKOS_VM_DISPLAY_DEVICE="ramfb"
RKOS_VM_SOUND_DEVICE="virtio-sound-device"
RKOS_VM_UTM_DISPLAY_HARDWARE="virtio-ramfb"

# --- disks: ESP (read-only) + data disk (read-write) -------------------------
RKOS_VM_ESP_NAME="rkos-esp.img"
RKOS_VM_ESP_FORMAT="raw"
RKOS_VM_ESP_READONLY=1
RKOS_VM_DATA_NAME="rkos-data.img"
RKOS_VM_DATA_FORMAT="raw"
RKOS_VM_DATA_READONLY=0
RKOS_VM_DATA_SIZE_MIB=32
# UTM keeps the same two disks, converted to qcow2.
RKOS_VM_UTM_ESP_NAME="rkos-esp.qcow2"
RKOS_VM_UTM_DATA_NAME="rkos-data.qcow2"

# --- serial: guest console -> host terminal/log -------------------------------
# QEMU fallback: -serial mon:stdio.
# UTM: built-in Terminal (Mode "Terminal", Target "Auto").
RKOS_VM_SERIAL="terminal"

# Devices that cannot be expressed by a UTM native setting (Display/Sound)
# and therefore have to be passed through QEMU.AdditionalArguments.
rkos_vm_utm_argument_devices() {
  local dev
  for dev in "${RKOS_VM_DEVICES[@]}"; do
    case "$dev" in
      "$RKOS_VM_DISPLAY_DEVICE"|"$RKOS_VM_SOUND_DEVICE") continue ;;
    esac
    printf '%s\n' "$dev"
  done
}

rkos_vm_print() {
  printf 'machine=%s\n' "$RKOS_VM_MACHINE"
  printf 'cpu=%s\n' "$RKOS_VM_CPU"
  printf 'accel=%s\n' "$RKOS_VM_ACCEL"
  printf 'ram_mib=%s\n' "$RKOS_VM_RAM_MIB"
  printf 'smp=%s\n' "$RKOS_VM_SMP"
  printf 'devices=%s\n' "${RKOS_VM_DEVICES[*]}"
  printf 'esp=%s (%s, readonly=%s)\n' "$RKOS_VM_ESP_NAME" "$RKOS_VM_ESP_FORMAT" "$RKOS_VM_ESP_READONLY"
  printf 'data=%s (%s, readonly=%s, %s MiB)\n' "$RKOS_VM_DATA_NAME" "$RKOS_VM_DATA_FORMAT" "$RKOS_VM_DATA_READONLY" "$RKOS_VM_DATA_SIZE_MIB"
  printf 'utm_esp=%s\n' "$RKOS_VM_UTM_ESP_NAME"
  printf 'utm_data=%s\n' "$RKOS_VM_UTM_DATA_NAME"
  printf 'serial=%s\n' "$RKOS_VM_SERIAL"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  rkos_vm_print
fi
