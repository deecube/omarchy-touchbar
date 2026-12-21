#!/bin/bash
# Cleanly initialize Apple T2 Touch Bar (05ac:8302) into USB Config 2 (appletbdrm + multitouch).
#
# Switching directly from Config 1 -> 2 in an early udev add rule frequently races T2 BridgeOS
# and causes `appletbdrm` to fail probe with -110 (ETIMEDOUT). Unconfiguring via Config 0,
# settling briefly, then enabling Config 2 reliably brings `/dev/dri/touchbar` online.
set -euo pipefail

FORCE_RESET=0
if [[ "${1:-}" == "--force" ]]; then
  FORCE_RESET=1
fi

/sbin/modprobe -q uinput || true
/sbin/modprobe -q appletbdrm || true

find_tb_usb() {
  for d in /sys/bus/usb/devices/*; do
    if [[ -f "$d/idVendor" && -f "$d/idProduct" ]]; then
      if [[ "$(cat "$d/idVendor" 2>/dev/null)" == "05ac" && "$(cat "$d/idProduct" 2>/dev/null)" == "8302" ]]; then
        echo "$d"
        return 0
      fi
    fi
  done
  return 1
}

has_appletbdrm_card() {
  if [[ -e /dev/dri/touchbar ]]; then
    return 0
  fi
  for card in /sys/class/drm/card[0-9]*; do
    [[ -d "$card/device/driver" ]] || continue
    if [[ "$(basename "$(readlink -f "$card/device/driver")")" == "appletbdrm" ]]; then
      return 0
    fi
  done
  return 1
}

wait_for_drm_card() {
  local deadline=$((SECONDS + 3))
  while (( SECONDS < deadline )); do
    if has_appletbdrm_card; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

# Wait briefly for t2bce_vhci to enumerate USB 05ac:8302 on cold boot / resume
TB_DEV=""
for _ in $(seq 1 25); do
  if TB_DEV="$(find_tb_usb)"; then
    break
  fi
  sleep 0.2
done

if [[ -z "$TB_DEV" ]]; then
  echo "touchbar-init: USB device 05ac:8302 not found" >&2
  exit 1
fi

# Fast path: already in Config 2 with appletbdrm bound (unless --force requested)
CUR_CFG="$(cat "$TB_DEV/bConfigurationValue" 2>/dev/null || echo "")"
if (( FORCE_RESET == 0 )) && [[ "$CUR_CFG" == "2" ]] && has_appletbdrm_card; then
  exit 0
fi

# Clean 0 -> settle -> 2 transition with bounded retries for T2 BridgeOS timing
for attempt in 1 2 3; do
  echo "touchbar-init: resetting $TB_DEV to USB Config 2 (attempt $attempt/3)..."
  echo 0 > "$TB_DEV/bConfigurationValue" || true
  sleep 1
  echo 2 > "$TB_DEV/bConfigurationValue" || true
  udevadm settle --timeout=5 || true

  if wait_for_drm_card; then
    udevadm trigger --subsystem-match=drm --subsystem-match=input --action=change || true
    udevadm settle --timeout=5 || true
    echo "touchbar-init: appletbdrm ready"
    exit 0
  fi

  sleep 1
done

echo "touchbar-init: appletbdrm did not bind after 3 attempts" >&2
exit 1
