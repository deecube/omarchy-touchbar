#!/bin/bash
set -euo pipefail

# Wait briefly for T2 VHCI USB bus to finish waking up
sleep 0.5

systemctl stop omarchy-touchbar.service || true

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

if TB_DEV="$(find_tb_usb)"; then
  CFG="$(cat "$TB_DEV/bConfigurationValue" 2>/dev/null || echo "")"
  if [[ "$CFG" != "2" || ! -e /dev/dri/touchbar ]]; then
    echo 0 > "$TB_DEV/bConfigurationValue" || true
    sleep 1
    echo 2 > "$TB_DEV/bConfigurationValue" || true
    udevadm settle --timeout=5 || true
  fi
fi

systemctl start omarchy-touchbar.service || true
