mod config;
mod drm_display;
mod input;
mod keys;
mod screensaver;
mod system;
mod theme;

use anyhow::{Context, Result};
use cairo::{Context as CairoContext, Format, ImageSurface};
use config::{Config, ResolvedUser, TriggerMode};
use drm_display::DrmDisplay;
use evdev::Key;
use input::{InputAction, InputHub, TouchEvent};
use keys::{render_keys, KeyLayout};
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use screensaver::ScreensaverEngine;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::io::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use system::{is_session_locked, scan_processes, Backlight, PathWatcher};
use theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayMode {
    ActiveKeys,
    FnKeys,
    Screensaver,
    Off,
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut explicit_config: Option<PathBuf> = None;
    let mut preview_dir: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => {
                if let Some(p) = args.next() {
                    explicit_config = Some(PathBuf::from(p));
                }
            }
            "--preview" => {
                if let Some(p) = args.next() {
                    preview_dir = Some(PathBuf::from(p));
                }
            }
            "--version" | "-v" => {
                println!("omarchy-touchbar {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "omarchy-touchbar — Apple T2 Touch Bar daemon with Omarchy screensaver\n\
                     Usage:\n\
                       omarchy-touchbar [--config PATH]\n\
                       omarchy-touchbar --preview OUTPUT_DIR [--config PATH]\n\
                       omarchy-touchbar --version"
                );
                return Ok(());
            }
            _ => {}
        }
    }

    let user = ResolvedUser::detect(None);
    let config_path = explicit_config
        .clone()
        .or_else(|| user.as_ref().map(ResolvedUser::default_config_path))
        .unwrap_or_else(|| PathBuf::from("/etc/omarchy-touchbar/config.toml"));

    let cfg = Config::load(&config_path).unwrap_or_else(|err| {
        eprintln!(
            "omarchy-touchbar: failed to load {}: {err}; using defaults",
            config_path.display()
        );
        Config::default()
    });
    let resolved_user = cfg.resolved_user().or(user);

    if let Some(dir) = preview_dir {
        return run_preview(&cfg, resolved_user.as_ref(), &dir);
    }

    run_daemon(explicit_config, config_path, cfg, resolved_user)
}

fn run_preview(cfg: &Config, user: Option<&ResolvedUser>, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let w = 2008i32;
    let h = 60i32;
    let theme = Theme::load(&cfg.theme_colors_file(user));
    let font = cfg.font_name(user);
    let mut layout = KeyLayout::new(w as f64, cfg.effective_show_escape(w as u32));

    // 1. Media keys preview (highlight Play/Pause as pressed)
    if let Some(btn) = layout.media_buttons.get_mut(7) {
        btn.pressed = true;
    }
    let surface = ImageSurface::create(Format::ARgb32, w, h)?;
    {
        let cr = CairoContext::new(&surface)?;
        render_keys(&cr, w as f64, h as f64, &layout.media_buttons, &theme, &font);
    }
    surface.flush();
    let mut f = File::create(dir.join("preview_keys_media.png"))?;
    surface.write_to_png(&mut f)?;

    // 2. Fn keys preview (highlight F5 as pressed)
    layout.clear_pressed();
    if let Some(btn) = layout.fn_buttons.get_mut(4) {
        btn.pressed = true;
    }
    {
        let cr = CairoContext::new(&surface)?;
        render_keys(&cr, w as f64, h as f64, &layout.fn_buttons, &theme, &font);
    }
    surface.flush();
    let mut f = File::create(dir.join("preview_keys_fn.png"))?;
    surface.write_to_png(&mut f)?;

    // 3. Live ttfx screensaver frame preview
    let mut preview_cfg = cfg.clone();
    preview_cfg.effects = vec!["wipe".to_string()];
    preview_cfg.screensaver_fps = 60;
    let mut ss = ScreensaverEngine::new(w as u32, h as u32);
    ss.start(&preview_cfg, user)?;
    let deadline = Instant::now() + Duration::from_millis(2200);
    while Instant::now() < deadline {
        let _ = ss.poll_step(&preview_cfg, user);
        std::thread::sleep(Duration::from_millis(16));
    }
    {
        let cr = CairoContext::new(&surface)?;
        ss.render(&cr, &theme, preview_cfg.color_mode, &font);
    }
    surface.flush();
    let mut f = File::create(dir.join("preview_screensaver.png"))?;
    surface.write_to_png(&mut f)?;
    ss.stop();

    println!(
        "Wrote previews to:\n  {}\n  {}\n  {}",
        dir.join("preview_keys_media.png").display(),
        dir.join("preview_keys_fn.png").display(),
        dir.join("preview_screensaver.png").display()
    );
    Ok(())
}

fn watch_paths(config_path: &Path, cfg: &Config, user: Option<&ResolvedUser>) -> Vec<PathBuf> {
    let mut paths = vec![
        config_path.to_path_buf(),
        cfg.theme_colors_file(user),
        cfg.screensaver_text_file(user),
        PathBuf::from("/run/systemd/sessions"),
    ];
    if let Some(u) = user {
        paths.push(u.home.join(".local/state/omarchy/current/theme.generation"));
        paths.push(u.home.join(".local/state/omarchy/current/font.name"));
    }
    paths
}

fn run_daemon(
    explicit_config: Option<PathBuf>,
    mut config_path: PathBuf,
    mut cfg: Config,
    mut user: Option<ResolvedUser>,
) -> Result<()> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let reload_flag = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGTERM, Arc::clone(&stop_flag))?;
    signal_hook::flag::register(SIGINT, Arc::clone(&stop_flag))?;
    signal_hook::flag::register(SIGHUP, Arc::clone(&reload_flag))?;

    let mut display = DrmDisplay::open(cfg.rotation)?;
    let lw = display.logical_w;
    let lh = display.logical_h;

    let mut theme = Theme::load(&cfg.theme_colors_file(user.as_ref()));
    let mut font = cfg.font_name(user.as_ref());
    let mut show_escape = cfg.effective_show_escape(lw);
    let mut layout = KeyLayout::new(lw as f64, show_escape);
    let mut input = InputHub::open(&layout.all_keys())?;
    let mut backlight = Backlight::open();
    let mut screensaver = ScreensaverEngine::new(lw, lh);
    let mut watcher = PathWatcher::new(watch_paths(&config_path, &cfg, user.as_ref()));

    let mut surface = ImageSurface::create(Format::ARgb32, lw as i32, lh as i32)
        .context("failed to allocate Cairo image surface")?;

    let mut now = Instant::now();
    let mut last_touch_at = now;
    let mut last_activity_at = now;
    let mut last_proc_check = now - Duration::from_secs(5);
    let mut fn_held = false;
    let mut lid_closed = input.is_lid_closed();
    let mut session_locked = is_session_locked();
    let mut desktop_ss_running = false;
    let mut active_touches: HashMap<i32, Option<(usize, Key)>> = HashMap::new();

    let mut mode = if cfg.fn_layer_default {
        DisplayMode::FnKeys
    } else {
        DisplayMode::ActiveKeys
    };
    let mut need_redraw = true;

    backlight.set(cfg.active_brightness);
    eprintln!(
        "omarchy-touchbar: started (user={}, logical={}x{}, show_escape={}, trigger={:?}, screensaver_timeout={}s, off_timeout={}s)",
        user.as_ref().map(|u| u.username.as_str()).unwrap_or("none"),
        lw,
        lh,
        show_escape,
        cfg.trigger,
        cfg.screensaver_timeout_sec,
        cfg.off_timeout_sec
    );

    while !stop_flag.load(Ordering::Relaxed) {
        // 1. Poll input FDs + inotify watcher + optional ttfx stdout pipe
        let mut raw_fds = input.poll_fds();
        if let Some(wfd) = watcher.fd() {
            raw_fds.push(wfd);
        }
        if let Some(ss_fd) = screensaver.fd() {
            raw_fds.push(ss_fd);
        }
        let mut poll_fds: Vec<PollFd> = raw_fds
            .iter()
            .map(|&fd| {
                // SAFETY: all fds belong to live structs in this scope for the duration of poll()
                let bfd = unsafe { BorrowedFd::borrow_raw(fd) };
                PollFd::new(bfd, PollFlags::POLLIN)
            })
            .collect();

        let timeout_ms: u16 = match mode {
            DisplayMode::Screensaver => 33,
            DisplayMode::ActiveKeys | DisplayMode::FnKeys => 500,
            DisplayMode::Off => 1500,
        };
        let _ = poll(&mut poll_fds, PollTimeout::from(timeout_ms));

        now = Instant::now();

        // 2. Event-driven config / theme / branding / logind session reload via inotify or SIGHUP
        let fs_changed = watcher.drain();
        let force_reload = reload_flag.swap(false, Ordering::Relaxed);
        if force_reload || fs_changed {
            let detected_user = ResolvedUser::detect(cfg.user.as_deref());
            if detected_user != user {
                user = detected_user;
                if explicit_config.is_none() {
                    if let Some(u) = &user {
                        config_path = u.default_config_path();
                    }
                }
            }
            if let Ok(new_cfg) = Config::load(&config_path) {
                cfg = new_cfg;
                user = cfg.resolved_user().or(user);
            }
            let new_esc = cfg.effective_show_escape(lw);
            if new_esc != show_escape {
                show_escape = new_esc;
                layout = KeyLayout::new(lw as f64, show_escape);
            }
            theme = Theme::load(&cfg.theme_colors_file(user.as_ref()));
            font = cfg.font_name(user.as_ref());
            session_locked = is_session_locked();
            watcher.set_targets(watch_paths(&config_path, &cfg, user.as_ref()));
            if mode == DisplayMode::Screensaver {
                backlight.set(cfg.screensaver_brightness);
            } else if mode == DisplayMode::ActiveKeys || mode == DisplayMode::FnKeys {
                backlight.set(cfg.active_brightness);
            }
            need_redraw = true;
            eprintln!("omarchy-touchbar: reloaded config/theme (event-driven)");
        }

        // Check hyprlock / desktop omarchy-screensaver process status periodically (no Linux event exists for arbitrary process launch)
        let proc_interval = if mode == DisplayMode::Off {
            Duration::from_millis(1500)
        } else {
            Duration::from_millis(1000)
        };
        if now.duration_since(last_proc_check) >= proc_interval {
            last_proc_check = now;
            let pflags = scan_processes();
            session_locked = pflags.hyprlock_running || is_session_locked();
            desktop_ss_running = pflags.omarchy_screensaver_running;
        }

        // 3. Process evdev inputs
        let actions = input.read_actions();
        for action in actions {
            match action {
                InputAction::LidChanged(closed) => {
                    lid_closed = closed;
                    if !closed {
                        last_activity_at = now;
                        last_touch_at = now;
                    }
                }
                InputAction::UserActivity => {
                    last_activity_at = now;
                }
                InputAction::FnChanged(held) => {
                    fn_held = held;
                    last_activity_at = now;
                    last_touch_at = now;
                    release_all_touches(&mut active_touches, &mut layout, &mut input);
                    need_redraw = true;
                }
                InputAction::Touch(tev) => {
                    last_activity_at = now;
                    last_touch_at = now;

                    match tev {
                        TouchEvent::Down { slot, x_norm } => {
                            if mode == DisplayMode::Off {
                                active_touches.insert(slot, None);
                                need_redraw = true;
                                continue;
                            }
                            if mode == DisplayMode::Screensaver && cfg.swallow_wake_tap {
                                active_touches.insert(slot, None);
                                need_redraw = true;
                                continue;
                            }

                            let is_fn = is_fn_layer_active(cfg.fn_layer_default, fn_held);
                            let x_px = x_norm * (lw as f64);
                            if let Some(idx) = layout.hit_test(is_fn, x_px) {
                                let key = layout.buttons(is_fn)[idx].key;
                                layout.buttons_mut(is_fn)[idx].pressed = true;
                                input.emit_key(key, true);
                                active_touches.insert(slot, Some((idx, key)));
                                need_redraw = true;
                            } else {
                                active_touches.insert(slot, None);
                            }
                        }
                        TouchEvent::Move { slot, x_norm } => {
                            if let Some(Some((old_idx, old_key))) = active_touches.get(&slot).copied() {
                                let is_fn = is_fn_layer_active(cfg.fn_layer_default, fn_held);
                                let x_px = x_norm * (lw as f64);
                                let new_hit = layout.hit_test(is_fn, x_px);
                                if new_hit != Some(old_idx) {
                                    if let Some(b) = layout.buttons_mut(is_fn).get_mut(old_idx) {
                                        b.pressed = false;
                                    }
                                    input.emit_key(old_key, false);
                                    active_touches.insert(slot, None);
                                    need_redraw = true;
                                }
                            }
                        }
                        TouchEvent::Up { slot } => {
                            if let Some(Some((idx, key))) = active_touches.remove(&slot) {
                                for layer in [false, true] {
                                    if let Some(b) = layout.buttons_mut(layer).get_mut(idx) {
                                        if b.key == key {
                                            b.pressed = false;
                                        }
                                    }
                                }
                                input.emit_key(key, false);
                                need_redraw = true;
                            }
                        }
                    }
                }
            }
        }

        // 4. Compute desired DisplayMode
        let idle_total = now.duration_since(last_activity_at).as_secs();
        let idle_touch = now.duration_since(last_touch_at).as_secs();

        let next_mode = if lid_closed || session_locked || idle_total >= cfg.off_timeout_sec {
            DisplayMode::Off
        } else if fn_held {
            if cfg.fn_layer_default {
                DisplayMode::ActiveKeys
            } else {
                DisplayMode::FnKeys
            }
        } else {
            let enter_ss = match cfg.trigger {
                TriggerMode::TouchbarIdle => {
                    active_touches.is_empty() && idle_touch >= cfg.screensaver_timeout_sec
                }
                TriggerMode::DesktopScreensaver => desktop_ss_running && active_touches.is_empty(),
            };
            if enter_ss {
                DisplayMode::Screensaver
            } else if cfg.fn_layer_default {
                DisplayMode::FnKeys
            } else {
                DisplayMode::ActiveKeys
            }
        };

        // 5. Handle state transitions
        if next_mode != mode {
            let prev = mode;
            mode = next_mode;
            need_redraw = true;

            if prev == DisplayMode::Screensaver && mode != DisplayMode::Screensaver {
                screensaver.stop();
            }
            if mode != DisplayMode::ActiveKeys && mode != DisplayMode::FnKeys {
                release_all_touches(&mut active_touches, &mut layout, &mut input);
            }

            match mode {
                DisplayMode::ActiveKeys | DisplayMode::FnKeys => {
                    backlight.set(cfg.active_brightness);
                }
                DisplayMode::Screensaver => {
                    backlight.set(cfg.screensaver_brightness);
                    if let Err(err) = screensaver.start(&cfg, user.as_ref()) {
                        eprintln!("omarchy-touchbar: failed to start screensaver: {err}");
                    }
                }
                DisplayMode::Off => {
                    backlight.set(0);
                    let _ = display.clear_black();
                    need_redraw = false;
                }
            }
        }

        // 6. Advance screensaver animation if active
        if mode == DisplayMode::Screensaver {
            if !screensaver.is_running() {
                let _ = screensaver.start(&cfg, user.as_ref());
            }
            if screensaver.poll_step(&cfg, user.as_ref()) {
                need_redraw = true;
            }
        }

        // 7. Render & present if dirty
        if need_redraw && mode != DisplayMode::Off {
            need_redraw = false;
            {
                let cr = CairoContext::new(&surface)?;
                match mode {
                    DisplayMode::ActiveKeys => {
                        render_keys(&cr, lw as f64, lh as f64, &layout.media_buttons, &theme, &font);
                    }
                    DisplayMode::FnKeys => {
                        render_keys(&cr, lw as f64, lh as f64, &layout.fn_buttons, &theme, &font);
                    }
                    DisplayMode::Screensaver => {
                        screensaver.render(&cr, &theme, cfg.color_mode, &font);
                    }
                    DisplayMode::Off => {}
                }
            }
            surface.flush();
            let stride = surface.stride() as usize;
            let data = surface.data()?;
            if let Err(err) = display.present(&data, stride) {
                eprintln!("omarchy-touchbar: DRM present failed: {err}");
            }
        }
    }

    // Graceful cleanup on SIGTERM/SIGINT
    screensaver.stop();
    release_all_touches(&mut active_touches, &mut layout, &mut input);
    let _ = display.clear_black();
    backlight.set(0);
    eprintln!("omarchy-touchbar: exiting cleanly");
    Ok(())
}

fn is_fn_layer_active(fn_default: bool, fn_held: bool) -> bool {
    fn_default ^ fn_held
}

fn release_all_touches(
    active_touches: &mut HashMap<i32, Option<(usize, Key)>>,
    layout: &mut KeyLayout,
    input: &mut InputHub,
) {
    for (_, entry) in active_touches.drain() {
        if let Some((_, key)) = entry {
            input.emit_key(key, false);
        }
    }
    layout.clear_pressed();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_layout_covers_both_panel_widths() {
        let layout_2008 = KeyLayout::new(2008.0, false);
        assert_eq!(layout_2008.media_buttons.len(), 12);
        assert_eq!(layout_2008.fn_buttons.len(), 12);
        assert_eq!(layout_2008.hit_test(false, 50.0), Some(0));
        assert_eq!(layout_2008.hit_test(false, 1950.0), Some(11));

        let layout_2170 = KeyLayout::new(2170.0, true);
        assert_eq!(layout_2170.media_buttons.len(), 13);
        assert_eq!(layout_2170.media_buttons[0].key, Key::KEY_ESC);
    }

    #[test]
    fn renders_keys_offscreen_without_panicking() {
        let surface = ImageSurface::create(Format::ARgb32, 2008, 60).unwrap();
        let cr = CairoContext::new(&surface).unwrap();
        let layout = KeyLayout::new(2008.0, false);
        let theme = Theme::default();
        render_keys(&cr, 2008.0, 60.0, &layout.media_buttons, &theme, "monospace");
        render_keys(&cr, 2008.0, 60.0, &layout.fn_buttons, &theme, "monospace");
    }
}
