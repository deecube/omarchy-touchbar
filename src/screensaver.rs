use crate::config::{ColorMode, Config, ResolvedUser};
use crate::theme::{Rgb, Theme};
use anyhow::Result;
use cairo::Context;
use nix::unistd::{setgid, setuid, User};
use pango::FontDescription;
use std::io::Read;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const CELL_H: usize = 6;
const CELL_W: usize = 5;
const ROWS: u16 = 10;

pub struct ScreensaverEngine {
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    parser: vt100::Parser,
    cols: u16,
    logical_w: usize,
    logical_h: usize,
    hold_until: Option<Instant>,
    effect_idx: usize,
    shift_step: usize,
    x_shift_px: isize,
    dirty: bool,
    read_buf: Vec<u8>,
}

impl ScreensaverEngine {
    pub fn new(logical_w: u32, logical_h: u32) -> Self {
        let lw = logical_w as usize;
        let lh = logical_h as usize;
        let cols = (lw / CELL_W).max(82) as u16;
        // Start at a pseudo-random index based on monotonic clock nanos
        let seed_idx = (Instant::now().elapsed().subsec_nanos() as usize)
            ^ (std::process::id() as usize);
        Self {
            child: None,
            stdout: None,
            parser: vt100::Parser::new(ROWS + 1, cols, 0),
            cols,
            logical_w: lw,
            logical_h: lh,
            hold_until: None,
            effect_idx: seed_idx,
            shift_step: 0,
            x_shift_px: 0,
            dirty: false,
            read_buf: vec![0u8; 16384],
        }
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some() || self.hold_until.is_some()
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.stdout.as_ref().map(|s| s.as_raw_fd())
    }

    pub fn next_wake_in(&self, now: Instant) -> Option<Duration> {
        self.hold_until.map(|until| until.saturating_duration_since(now))
    }

    pub fn start(&mut self, cfg: &Config, user: Option<&ResolvedUser>) -> Result<()> {
        self.stop();
        self.spawn_next_effect(cfg, user, None)
    }

    pub fn start_with_fps(
        &mut self,
        cfg: &Config,
        user: Option<&ResolvedUser>,
        fps_override: u32,
    ) -> Result<()> {
        self.stop();
        self.spawn_next_effect(cfg, user, Some(fps_override))
    }

    pub fn stop(&mut self) {
        self.stdout = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.hold_until = None;
        self.dirty = false;
    }

    fn spawn_next_effect(
        &mut self,
        cfg: &Config,
        user: Option<&ResolvedUser>,
        fps_override: Option<u32>,
    ) -> Result<()> {
        let effects = if cfg.effects.is_empty() {
            vec!["beams".to_string()]
        } else {
            cfg.effects.clone()
        };
        let effect = &effects[self.effect_idx % effects.len()];
        self.effect_idx = self.effect_idx.wrapping_add(1);

        // Gentle horizontal pixel-shift across runs for OLED wear leveling
        const SHIFTS: &[isize] = &[0, 18, -18, 36, -36, 12, -12, 28, -28];
        self.x_shift_px = SHIFTS[self.shift_step % SHIFTS.len()];
        self.shift_step = self.shift_step.wrapping_add(1);

        let input_path = cfg.screensaver_text_file(user);
        let fps = fps_override.unwrap_or_else(|| cfg.effective_screensaver_fps());

        self.parser = vt100::Parser::new(ROWS + 1, self.cols, 0);

        let mut cmd = Command::new("/usr/bin/ttfx");
        cmd.arg("-i")
            .arg(&input_path)
            .arg("--ignore-terminal-dimensions")
            .arg("--canvas-width")
            .arg(self.cols.to_string())
            .arg("--canvas-height")
            .arg(ROWS.to_string())
            .arg("--anchor-canvas")
            .arg("c")
            .arg("--anchor-text")
            .arg("c")
            .arg("--terminal-background-color")
            .arg("#000000")
            .arg("--frame-rate")
            .arg(fps.to_string())
            .arg("--no-eol")
            .arg("--no-restore-cursor")
            .arg(effect)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        // Drop privileges when running as root so child ttfx executes as the active desktop user
        if nix::unistd::geteuid().is_root() {
            if let Some(u) = user {
                if let Ok(Some(pw)) = User::from_name(&u.username) {
                    let uid = pw.uid;
                    let gid = pw.gid;
                    unsafe {
                        cmd.pre_exec(move || {
                            let _ = setgid(gid);
                            let _ = setuid(uid);
                            Ok(())
                        });
                    }
                }
            }
        }

        let mut child = cmd.spawn()?;
        if let Some(stdout) = child.stdout.take() {
            set_nonblocking(stdout.as_raw_fd());
            self.stdout = Some(stdout);
        }
        self.child = Some(child);
        self.hold_until = None;
        self.dirty = true;
        Ok(())
    }

    /// Drain all currently buffered ANSI output from `ttfx` (without starving input polling)
    /// and advance between effect loops. Returns `true` if terminal state changed.
    pub fn poll_step(&mut self, cfg: &Config, user: Option<&ResolvedUser>, fps_override: Option<u32>) -> bool {
        const MAX_BYTES_PER_POLL: usize = 256 * 1024;
        let mut eof = false;
        let mut total_read = 0usize;
        if let Some(stdout) = &mut self.stdout {
            while total_read < MAX_BYTES_PER_POLL {
                match stdout.read(&mut self.read_buf) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        total_read += n;
                        // Emulate PTY ONLCR (\n -> \r\n) since ttfx writes bare LF over pipes
                        let mut expanded = Vec::with_capacity(n + n / 16);
                        for &b in &self.read_buf[..n] {
                            if b == b'\n' {
                                expanded.push(b'\r');
                            }
                            expanded.push(b);
                        }
                        self.parser.process(&expanded);
                        self.dirty = true;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
        }

        if eof {
            self.stdout = None;
            if let Some(mut c) = self.child.take() {
                let _ = c.wait();
            }
            let hold = Duration::from_secs_f64(cfg.hold_between_effects_sec.max(0.2));
            self.hold_until = Some(Instant::now() + hold);
        }

        if let Some(until) = self.hold_until {
            if Instant::now() >= until {
                self.hold_until = None;
                if let Err(err) = self.spawn_next_effect(cfg, user, fps_override) {
                    eprintln!("omarchy-touchbar: failed to spawn next ttfx effect: {err}");
                }
            }
        }

        let was_dirty = self.dirty;
        self.dirty = false;
        was_dirty
    }

    pub fn render(
        &self,
        cr: &Context,
        theme: &Theme,
        color_mode: ColorMode,
        font_family: &str,
    ) {
        // Pure OLED black backdrop
        cr.set_source_rgb(0.0, 0.0, 0.0);
        let _ = cr.paint();

        let screen = self.parser.screen();
        let grid_w = (self.cols as usize) * CELL_W;
        let base_x = ((self.logical_w as isize - grid_w as isize) / 2) + self.x_shift_px;
        let base_y = (self.logical_h.saturating_sub(ROWS as usize * CELL_H)) / 2;

        let mut font_desc = FontDescription::from_string(font_family);
        font_desc.set_absolute_size((CELL_H as f64 + 1.0) * pango::SCALE as f64);

        let cols = self.cols as usize;

        for row in 0..(ROWS as usize) {
            let py = (base_y + row * CELL_H) as f64;
            for col in 0..cols {
                let Some(cell) = screen.cell(row as u16, col as u16) else {
                    continue;
                };
                let contents = cell.contents();
                let ch = contents.chars().next().unwrap_or(' ');

                let px = base_x + (col * CELL_W) as isize;
                if px + (CELL_W as isize) <= 0 || px >= self.logical_w as isize {
                    continue;
                }
                let pxf = px as f64;
                let x_norm = (pxf / self.logical_w as f64).clamp(0.0, 1.0);

                // Optional non-black background cell
                if let Some(bg_rgb) = resolve_vt_color(cell.bgcolor(), false) {
                    let c = map_color(bg_rgb, theme, color_mode, x_norm);
                    if c.r > 0 || c.g > 0 || c.b > 0 {
                        let (r, g, b) = c.as_f64();
                        cr.set_source_rgb(r, g, b);
                        cr.rectangle(pxf, py, CELL_W as f64, CELL_H as f64);
                        let _ = cr.fill();
                    }
                }

                if ch == ' ' || ch == '\0' {
                    continue;
                }

                let fg_raw = resolve_vt_color(cell.fgcolor(), true).unwrap_or(theme.accent);
                let fg = map_color(fg_raw, theme, color_mode, x_norm);
                let (r, g, b) = fg.as_f64();
                cr.set_source_rgb(r, g, b);

                if !draw_block_glyph(cr, ch, pxf, py, CELL_W as f64, CELL_H as f64) {
                    let layout = pangocairo::functions::create_layout(cr);
                    layout.set_font_description(Some(&font_desc));
                    layout.set_text(&contents);
                    cr.move_to(pxf, py - 1.0);
                    pangocairo::functions::show_layout(cr, &layout);
                }
            }
        }
    }
}

impl Drop for ScreensaverEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn map_color(src: Rgb, theme: &Theme, mode: ColorMode, x_norm: f64) -> Rgb {
    match mode {
        ColorMode::Theme => theme.remap_ttfx_color(src, x_norm),
        ColorMode::Ttfx => src,
    }
}

fn resolve_vt_color(c: vt100::Color, is_fg: bool) -> Option<Rgb> {
    match c {
        vt100::Color::Default => None,
        vt100::Color::Rgb(r, g, b) => {
            if !is_fg && r == 0 && g == 0 && b == 0 {
                None
            } else {
                Some(Rgb { r, g, b })
            }
        }
        vt100::Color::Idx(idx) => {
            if !is_fg && idx == 0 {
                None
            } else {
                Some(ansi_256_to_rgb(idx))
            }
        }
    }
}

fn ansi_256_to_rgb(idx: u8) -> Rgb {
    const ANSI16: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    if idx < 16 {
        let (r, g, b) = ANSI16[idx as usize];
        return Rgb { r, g, b };
    }
    if idx < 232 {
        let n = idx - 16;
        let r = n / 36;
        let g = (n % 36) / 6;
        let b = n % 6;
        let map = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return Rgb {
            r: map(r),
            g: map(g),
            b: map(b),
        };
    }
    let v = 8 + (idx - 232) * 10;
    Rgb { r: v, g: v, b: v }
}

/// Crisp integer-aligned vector rectangles for Unicode block & beam characters.
/// Ensures Omarchy's 10-row `screensaver.txt` block art renders razor-sharp on the 60px OLED.
fn draw_block_glyph(cr: &Context, ch: char, x: f64, y: f64, w: f64, h: f64) -> bool {
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    match ch {
        '█' => {
            cr.rectangle(x, y, w, h);
            let _ = cr.fill();
            true
        }
        '▀' => {
            cr.rectangle(x, y, w, half_h);
            let _ = cr.fill();
            true
        }
        '▄' => {
            cr.rectangle(x, y + half_h, w, half_h);
            let _ = cr.fill();
            true
        }
        '▌' => {
            cr.rectangle(x, y, half_w, h);
            let _ = cr.fill();
            true
        }
        '▐' => {
            cr.rectangle(x + half_w, y, half_w, h);
            let _ = cr.fill();
            true
        }
        '▁' => {
            cr.rectangle(x, y + h * 0.85, w, h * 0.15);
            let _ = cr.fill();
            true
        }
        '▂' => {
            cr.rectangle(x, y + h * 0.75, w, h * 0.25);
            let _ = cr.fill();
            true
        }
        '▃' => {
            cr.rectangle(x, y + h * 0.625, w, h * 0.375);
            let _ = cr.fill();
            true
        }
        '▅' => {
            cr.rectangle(x, y + h * 0.375, w, h * 0.625);
            let _ = cr.fill();
            true
        }
        '▆' => {
            cr.rectangle(x, y + h * 0.25, w, h * 0.75);
            let _ = cr.fill();
            true
        }
        '▇' => {
            cr.rectangle(x, y + h * 0.125, w, h * 0.875);
            let _ = cr.fill();
            true
        }
        '▉' => {
            cr.rectangle(x, y, w * 0.875, h);
            let _ = cr.fill();
            true
        }
        '▊' => {
            cr.rectangle(x, y, w * 0.75, h);
            let _ = cr.fill();
            true
        }
        '▋' => {
            cr.rectangle(x, y, w * 0.625, h);
            let _ = cr.fill();
            true
        }
        '▍' => {
            cr.rectangle(x, y, w * 0.375, h);
            let _ = cr.fill();
            true
        }
        '▎' => {
            cr.rectangle(x, y, w * 0.25, h);
            let _ = cr.fill();
            true
        }
        '▏' => {
            cr.rectangle(x, y, w * 0.15, h);
            let _ = cr.fill();
            true
        }
        '░' | '▒' | '▓' => {
            let alpha = match ch {
                '░' => 0.28,
                '▒' => 0.55,
                _ => 0.80,
            };
            // Preserve current source color with reduced density
            let _ = cr.push_group();
            cr.rectangle(x, y, w, h);
            let _ = cr.fill();
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(alpha);
            true
        }
        '▖' => {
            cr.rectangle(x, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▗' => {
            cr.rectangle(x + half_w, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▘' => {
            cr.rectangle(x, y, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▝' => {
            cr.rectangle(x + half_w, y, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▙' => {
            cr.rectangle(x, y, half_w, h);
            cr.rectangle(x + half_w, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▛' => {
            cr.rectangle(x, y, w, half_h);
            cr.rectangle(x, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▜' => {
            cr.rectangle(x, y, w, half_h);
            cr.rectangle(x + half_w, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '▟' => {
            cr.rectangle(x + half_w, y, half_w, h);
            cr.rectangle(x, y + half_h, half_w, half_h);
            let _ = cr.fill();
            true
        }
        '─' | '━' | '_' => {
            let y_off = if ch == '_' { h - 1.5 } else { half_h - 0.75 };
            cr.rectangle(x, y + y_off, w, 1.5);
            let _ = cr.fill();
            true
        }
        '│' | '┃' => {
            cr.rectangle(x + half_w - 0.75, y, 1.5, h);
            let _ = cr.fill();
            true
        }
        _ => false,
    }
}

fn set_nonblocking(fd: RawFd) {
    unsafe {
        let flags = nix::libc::fcntl(fd, nix::libc::F_GETFL);
        if flags >= 0 {
            let _ = nix::libc::fcntl(fd, nix::libc::F_SETFL, flags | nix::libc::O_NONBLOCK);
        }
    }
}
