#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ $EUID -ne 0 ]]; then
  echo "Run install.sh with root privileges (pkexec or sudo)." >&2
  exit 1
fi

install -Dm755 "$ROOT/target/release/omarchy-touchbar" /usr/local/bin/omarchy-touchbar
install -Dm755 "$ROOT/system/touchbar-resume.sh" /usr/local/lib/omarchy-touchbar/touchbar-resume.sh
install -Dm644 "$ROOT/system/72-omarchy-touchbar.rules" /etc/udev/rules.d/72-omarchy-touchbar.rules
sed 's|/usr/bin/omarchy-touchbar|/usr/local/bin/omarchy-touchbar|g' "$ROOT/system/omarchy-touchbar.service" \
  > /etc/systemd/system/omarchy-touchbar.service
chmod 644 /etc/systemd/system/omarchy-touchbar.service
install -Dm644 "$ROOT/system/omarchy-touchbar-resume.service" /etc/systemd/system/omarchy-touchbar-resume.service

modprobe uinput
modprobe appletbdrm

udevadm control --reload-rules
systemctl daemon-reload

# Switch 05ac:8302 from USB Config 1 (hid_appletb_kbd) to Config 2 (appletbdrm + multitouch)
TB_DEV=""
for d in /sys/bus/usb/devices/*; do
  if [[ -f "$d/idVendor" && -f "$d/idProduct" ]]; then
    if [[ "$(cat "$d/idVendor" 2>/dev/null)" == "05ac" && "$(cat "$d/idProduct" 2>/dev/null)" == "8302" ]]; then
      TB_DEV="$d"
      break
    fi
  fi
done

if [[ -n "$TB_DEV" ]]; then
  CUR="$(cat "$TB_DEV/bConfigurationValue" 2>/dev/null || echo "")"
  if [[ "$CUR" != "2" ]]; then
    echo "Switching Touch Bar ($TB_DEV) from USB config '$CUR' to '2'..."
    echo 0 > "$TB_DEV/bConfigurationValue"
    sleep 1
    echo 2 > "$TB_DEV/bConfigurationValue"
  fi
  udevadm trigger --subsystem-match=drm --subsystem-match=input --action=change
  udevadm settle --timeout=10
fi

systemctl enable omarchy-touchbar-resume.service
systemctl enable --now omarchy-touchbar.service

echo "omarchy-touchbar installed and started."
