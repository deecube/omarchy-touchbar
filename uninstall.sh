#!/bin/bash
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
  echo "Run uninstall.sh with root privileges (pkexec or sudo)." >&2
  exit 1
fi

systemctl disable --now omarchy-touchbar.service || true
systemctl disable --now omarchy-touchbar-resume.service || true

rm -f /etc/systemd/system/omarchy-touchbar.service
rm -f /etc/systemd/system/omarchy-touchbar-resume.service
rm -f /etc/udev/rules.d/72-omarchy-touchbar.rules
rm -f /usr/local/bin/omarchy-touchbar
rm -rf /usr/local/lib/omarchy-touchbar

systemctl daemon-reload
udevadm control --reload-rules

# Restore 05ac:8302 to USB Config 1 (firmware hid_appletb_kbd mode)
for d in /sys/bus/usb/devices/*; do
  if [[ -f "$d/idVendor" && -f "$d/idProduct" ]]; then
    if [[ "$(cat "$d/idVendor" 2>/dev/null)" == "05ac" && "$(cat "$d/idProduct" 2>/dev/null)" == "8302" ]]; then
      echo "Restoring Touch Bar ($d) to USB config 1 (hid_appletb_kbd)..."
      echo 0 > "$d/bConfigurationValue"
      sleep 1
      echo 1 > "$d/bConfigurationValue"
      modprobe hid_appletb_kbd || true
      break
    fi
  fi
done

udevadm settle --timeout=5 || true
echo "omarchy-touchbar uninstalled and stock firmware Touch Bar restored."
echo "Note: you may also remove ~/.config/uwsm/env.d/20-touchbar-drm and ~/.config/omarchy-touchbar/ if desired."
