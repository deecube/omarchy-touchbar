# omarchy-touchbar

![Active Touch Bar keys](docs/keys.png)
![Omarchy Touch Bar screensaver](docs/screensaver.png)

An Apple T2 Touch Bar daemon for [Omarchy](https://omarchy.org/) that replaces the static firmware keyboard mode (`hid_appletb_kbd`) with:

- **Omarchy-themed media & function keys** (`Brightness`, `Workspace Layout`, `Mic Mute`, `Keyboard Backlight`, `Media`, `Audio`, and `F1–F12` on `Fn`) with live `colors.toml` theming.
- **Native `ttfx` Omarchy screensaver** on the Touch Bar OLED strip when untouched, rendering `~/.config/omarchy/branding/screensaver.txt` pixel-for-pixel at 60px height over pure `#000000` OLED black.
- **OLED burn-in protection**: horizontal wear-leveling shifts, wake-tap swallowing, automatic dim brightness during screensaver, and full blanking on system idle, screen lock, or lid close.
- **T2 USB bus protection**: identical-frame elision (0 USB traffic when pixels haven't changed), canonical full-panel `DRM_IOCTL_MODE_DIRTYFB` framing for T2 BridgeOS compatibility, strict hardware frame pacing (`10–20 FPS`, default `15`), AIMD congestion backoff, and an automatic USB stall circuit breaker so the Touch Bar can never wedge `t2bce_vhci` (shared with the internal keyboard and trackpad).
- **Clean Hyprland / Wayland isolation**: udev rules keep `appletbdrm` and the Touch Bar multitouch digitizer off `seat0` and `libinput`, plus automatic T2 suspend/resume recovery.

## Configuration

User configuration lives at `~/.config/omarchy-touchbar/config.toml` and reloads live via `inotify` (or edit visually with **Omatouch**):

```toml
trigger = "touchbar_idle"          # "touchbar_idle" | "desktop_screensaver"
screensaver_timeout_sec = 15
off_timeout_sec = 300
active_brightness = 2              # 1 (dim) or 2 (full)
screensaver_brightness = 1
color_mode = "theme"               # "theme" | "ttfx"
hold_between_effects_sec = 2.5
screensaver_fps = 15               # Clamped to 10..=20 for T2 USB stability
fn_layer_default = false
swallow_wake_tap = true
rotation = "auto"
```

## Build & Test

```bash
cargo test
cargo build --release
./target/release/omarchy-touchbar --preview ./previews
```

## Local Install / Uninstall

```bash
sudo ./install.sh
sudo ./uninstall.sh   # Restores stock firmware hid_appletb_kbd mode immediately
```

## License

MIT
