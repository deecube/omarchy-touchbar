#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ $EUID -ne 0 ]]; then
  echo "Run install.sh with root privileges (pkexec or sudo)." >&2
  exit 1
fi

install -Dm755 "$ROOT/target/release/omarchy-touchbar" /usr/local/bin/omarchy-touchbar
install -Dm755 "$ROOT/system/touchbar-init.sh" /usr/local/lib/omarchy-touchbar/touchbar-init.sh
install -Dm755 "$ROOT/system/touchbar-resume.sh" /usr/local/lib/omarchy-touchbar/touchbar-resume.sh
install -Dm644 "$ROOT/system/72-omarchy-touchbar.rules" /etc/udev/rules.d/72-omarchy-touchbar.rules
sed -e 's|/usr/bin/omarchy-touchbar|/usr/local/bin/omarchy-touchbar|g' \
    -e 's|/usr/lib/omarchy-touchbar|/usr/local/lib/omarchy-touchbar|g' \
    "$ROOT/system/omarchy-touchbar.service" \
  > /etc/systemd/system/omarchy-touchbar.service
chmod 644 /etc/systemd/system/omarchy-touchbar.service
install -Dm644 "$ROOT/system/omarchy-touchbar-resume.service" /etc/systemd/system/omarchy-touchbar-resume.service

modprobe uinput
modprobe appletbdrm

udevadm control --reload-rules
systemctl daemon-reload

systemctl enable omarchy-touchbar-resume.service
systemctl enable omarchy-touchbar.service
systemctl stop omarchy-touchbar.service || true
systemctl reset-failed omarchy-touchbar.service || true
/usr/local/lib/omarchy-touchbar/touchbar-init.sh --force
systemctl start omarchy-touchbar.service

echo "omarchy-touchbar installed and started."
