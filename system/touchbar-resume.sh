#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Wait briefly for T2 VHCI USB bus to finish waking up
sleep 0.5

systemctl stop omarchy-touchbar.service || true
systemctl reset-failed omarchy-touchbar.service || true

"$SCRIPT_DIR/touchbar-init.sh" --force || true

systemctl start omarchy-touchbar.service || true
