use crate::config::RotationOverride;
use anyhow::{anyhow, Context, Result};
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{connector, crtc, framebuffer, property, ClipRect, Device as ControlDevice, Mode};
use drm::Device;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelRotation {
    Normal,
    UpsideDown,
    RightUp,
    LeftUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentStats {
    /// True if a DRM ioctl was actually issued; false if the frame matched what is already on screen.
    pub flushed: bool,
    /// Wall-clock duration spent inside the kernel DRM flush ioctl (ZERO when skipped).
    pub elapsed: Duration,
    /// Number of pixels transmitted in the dirty bounding rectangle.
    pub dirty_area_px: u32,
    pub total_area_px: u32,
}

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Device for Card {}
impl ControlDevice for Card {}

pub struct DrmDisplay {
    card: Card,
    crtc: crtc::Handle,
    connector: connector::Handle,
    mode: Mode,
    fb: framebuffer::Handle,
    db: DumbBuffer,
    drm_w: u32,
    drm_h: u32,
    pub logical_w: u32,
    pub logical_h: u32,
    pub rotation: PanelRotation,
    use_dirty_fb: bool,
    /// Tightly packed (`drm_w * 4` bytes/row) rotated staging buffer in RAM.
    staging: Vec<u8>,
    /// Tightly packed shadow copy of the pixels currently committed on the Touch Bar.
    presented: Vec<u8>,
    /// Set when the USB endpoint appears wedged so Drop does not block shutdown on a dead pipe.
    usb_unhealthy: bool,
}

impl DrmDisplay {
    pub fn open(rotation_override: RotationOverride) -> Result<Self> {
        let path = find_touchbar_drm_device()?;
        eprintln!("omarchy-touchbar: opening DRM device {}", path.display());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("failed to open DRM device {}", path.display()))?;
        let card = Card(file);

        let res = card
            .resource_handles()
            .context("failed to query DRM resources")?;

        let mut chosen_conn = None;
        for &ch in res.connectors() {
            if let Ok(info) = card.get_connector(ch, true) {
                if info.state() == connector::State::Connected && !info.modes().is_empty() {
                    chosen_conn = Some((ch, info));
                    break;
                }
            }
        }

        let (conn_handle, conn_info) =
            chosen_conn.ok_or_else(|| anyhow!("no connected DRM connector on Touch Bar"))?;

        let mode = conn_info
            .modes()
            .iter()
            .copied()
            .find(|m| m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED))
            .unwrap_or_else(|| conn_info.modes()[0]);

        let crtc_handle = conn_info
            .current_encoder()
            .and_then(|e| card.get_encoder(e).ok())
            .and_then(|e| e.crtc())
            .or_else(|| res.crtcs().first().copied())
            .ok_or_else(|| anyhow!("no CRTC available on Touch Bar DRM card"))?;

        let (drm_w, drm_h) = (mode.size().0 as u32, mode.size().1 as u32);
        let detected_rot = detect_panel_orientation(&card, conn_handle, drm_w, drm_h);
        let rotation = match rotation_override {
            RotationOverride::Auto => detected_rot,
            RotationOverride::RightUp => PanelRotation::RightUp,
            RotationOverride::LeftUp => PanelRotation::LeftUp,
            RotationOverride::Normal => PanelRotation::Normal,
            RotationOverride::UpsideDown => PanelRotation::UpsideDown,
        };

        let (logical_w, logical_h) = match rotation {
            PanelRotation::RightUp | PanelRotation::LeftUp => (drm_h, drm_w),
            PanelRotation::Normal | PanelRotation::UpsideDown => (drm_w, drm_h),
        };

        eprintln!(
            "omarchy-touchbar: DRM mode {}x{}, rotation={:?}, logical={}x{}",
            drm_w, drm_h, rotation, logical_w, logical_h
        );

        let mut db = card
            .create_dumb_buffer((drm_w, drm_h), DrmFourcc::Xrgb8888, 32)
            .context("failed to create DRM dumb buffer (Xrgb8888)")?;
        let fb = card
            .add_framebuffer(&db, 24, 32)
            .context("failed to register DRM framebuffer")?;

        // Initialize with pure black before binding CRTC
        {
            let mut map = card.map_dumb_buffer(&mut db)?;
            map.as_mut().fill(0);
        }

        card.set_crtc(crtc_handle, Some(fb), (0, 0), &[conn_handle], Some(mode))
            .context("failed to set_crtc on Touch Bar DRM device")?;

        let buf_len = (drm_w as usize) * (drm_h as usize) * 4;
        Ok(Self {
            card,
            crtc: crtc_handle,
            connector: conn_handle,
            mode,
            fb,
            db,
            drm_w,
            drm_h,
            logical_w,
            logical_h,
            rotation,
            use_dirty_fb: true,
            staging: vec![0u8; buf_len],
            presented: vec![0u8; buf_len],
            usb_unhealthy: false,
        })
    }

    pub fn set_usb_unhealthy(&mut self, unhealthy: bool) {
        self.usb_unhealthy = unhealthy;
    }

    /// Rotate a Cairo ARGB32 / XRGB8888 landscape buffer (`logical_w x logical_h`) into the
    /// DRM shadow buffer, elide unchanged frames completely (0 USB traffic), copy only changed
    /// spans into the dumb buffer, and flush using the canonical full-panel clip rect required
    /// by Apple T2 BridgeOS (`appletbdrm`).
    pub fn present(&mut self, src_bgra: &[u8], src_stride: usize) -> Result<PresentStats> {
        let drm_w = self.drm_w as usize;
        let drm_h = self.drm_h as usize;
        let lw = self.logical_w as usize;
        let lh = self.logical_h as usize;
        let total_area_px = self.drm_w * self.drm_h;

        rotate_into_drm_buffer(
            src_bgra,
            src_stride,
            lw,
            lh,
            drm_w,
            drm_h,
            self.rotation,
            &mut self.staging,
        );

        let Some(clip) = compute_dirty_rect(&self.presented, &self.staging, drm_w, drm_h) else {
            return Ok(PresentStats {
                flushed: false,
                elapsed: Duration::ZERO,
                dirty_area_px: 0,
                total_area_px,
            });
        };

        self.flush_staging_clip(clip)
    }

    /// Clear the Touch Bar to pure OLED black, skipping USB traffic if already black.
    pub fn clear_black(&mut self) -> Result<PresentStats> {
        let drm_w = self.drm_w as usize;
        let drm_h = self.drm_h as usize;
        let total_area_px = self.drm_w * self.drm_h;

        self.staging.fill(0);
        let Some(clip) = compute_dirty_rect(&self.presented, &self.staging, drm_w, drm_h) else {
            return Ok(PresentStats {
                flushed: false,
                elapsed: Duration::ZERO,
                dirty_area_px: 0,
                total_area_px,
            });
        };

        self.flush_staging_clip(clip)
    }

    fn flush_staging_clip(&mut self, clip: ClipRect) -> Result<PresentStats> {
        let drm_w = self.drm_w as usize;
        let dst_pitch = self.db.pitch() as usize;
        let row_bytes = drm_w * 4;
        let y1 = clip.y1() as usize;
        let y2 = clip.y2() as usize;
        let x1 = clip.x1() as usize;
        let x2 = clip.x2() as usize;
        let span_off = x1 * 4;
        let span_len = (x2 - x1) * 4;

        // Copy only the dirty rectangle into the DRM dumb buffer
        {
            let mut map = self.card.map_dumb_buffer(&mut self.db)?;
            let dst = map.as_mut();
            for y in y1..y2 {
                let src_start = y * row_bytes + span_off;
                let dst_start = y * dst_pitch + span_off;
                dst[dst_start..dst_start + span_len]
                    .copy_from_slice(&self.staging[src_start..src_start + span_len]);
            }
        }

        // Apple T2 BridgeOS (`appletbdrm` over `t2bce_vhci`) rejects arbitrary partial
        // `ClipRect` sub-rectangles with 16-byte error replies (`Actual size (16) doesn't
        // match expected size (40)`), `-110` timeouts, and `short OUT completion` (-121).
        // We still diff against `presented` to skip identical frames completely and only
        // copy dirty pixels into the dumb buffer, then always flush the canonical full-panel rect.
        let full_clip = ClipRect::new(0, 0, self.drm_w as u16, self.drm_h as u16);

        let start = Instant::now();
        if self.use_dirty_fb {
            if let Err(err) = self.card.dirty_framebuffer(self.fb, &[full_clip]) {
                if is_dirtyfb_unsupported(&err) {
                    eprintln!(
                        "omarchy-touchbar: dirty_framebuffer unsupported ({err}), falling back to set_crtc"
                    );
                    self.use_dirty_fb = false;
                    self.card.set_crtc(
                        self.crtc,
                        Some(self.fb),
                        (0, 0),
                        &[self.connector],
                        Some(self.mode),
                    )?;
                } else {
                    // Do NOT immediately double-hammer a busy/timed-out USB endpoint with set_crtc;
                    // propagate the error so DisplayPacer's USB health guard can back off cleanly.
                    return Err(err).context("dirty_framebuffer failed on Touch Bar DRM device");
                }
            }
        } else {
            self.card.set_crtc(
                self.crtc,
                Some(self.fb),
                (0, 0),
                &[self.connector],
                Some(self.mode),
            )?;
        }
        let elapsed = start.elapsed();

        // Commit dirty rows to the shadow buffer only after the flush succeeded
        for y in y1..y2 {
            let row_start = y * row_bytes + span_off;
            self.presented[row_start..row_start + span_len]
                .copy_from_slice(&self.staging[row_start..row_start + span_len]);
        }

        let dirty_area_px = ((x2 - x1) * (y2 - y1)) as u32;
        Ok(PresentStats {
            flushed: true,
            elapsed,
            dirty_area_px,
            total_area_px: self.drm_w * self.drm_h,
        })
    }
}

impl Drop for DrmDisplay {
    fn drop(&mut self) {
        if !self.usb_unhealthy {
            let _ = self.clear_black();
        }
        let _ = self.card.destroy_framebuffer(self.fb);
        let _ = self.card.destroy_dumb_buffer(self.db);
    }
}

fn is_dirtyfb_unsupported(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(nix::libc::ENOSYS | nix::libc::EOPNOTSUPP | nix::libc::EINVAL)
    )
}

#[allow(clippy::too_many_arguments)]
fn rotate_into_drm_buffer(
    src_bgra: &[u8],
    src_stride: usize,
    lw: usize,
    lh: usize,
    drm_w: usize,
    drm_h: usize,
    rotation: PanelRotation,
    dst_packed: &mut [u8],
) {
    let dst_pitch = drm_w * 4;
    match rotation {
        PanelRotation::RightUp => {
            // Logical (lx, ly) -> DRM (dx = drm_w - 1 - ly, dy = lx)
            for ly in 0..lh {
                let src_row = &src_bgra[ly * src_stride..];
                let dx = (drm_w - 1) - ly;
                let dx_off = dx * 4;
                for lx in 0..lw {
                    let s = lx * 4;
                    let d = lx * dst_pitch + dx_off;
                    dst_packed[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                }
            }
        }
        PanelRotation::LeftUp => {
            // Logical (lx, ly) -> DRM (dx = ly, dy = drm_h - 1 - lx)
            for ly in 0..lh {
                let src_row = &src_bgra[ly * src_stride..];
                let dx_off = ly * 4;
                for lx in 0..lw {
                    let s = lx * 4;
                    let dy = (drm_h - 1) - lx;
                    let d = dy * dst_pitch + dx_off;
                    dst_packed[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                }
            }
        }
        PanelRotation::Normal => {
            for ly in 0..lh {
                let src_row = &src_bgra[ly * src_stride..ly * src_stride + lw * 4];
                let d = ly * dst_pitch;
                dst_packed[d..d + lw * 4].copy_from_slice(src_row);
            }
        }
        PanelRotation::UpsideDown => {
            for ly in 0..lh {
                let src_row = &src_bgra[ly * src_stride..];
                let dy = (drm_h - 1) - ly;
                let dy_off = dy * dst_pitch;
                for lx in 0..lw {
                    let s = lx * 4;
                    let dx = (drm_w - 1) - lx;
                    let d = dy_off + dx * 4;
                    dst_packed[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                }
            }
        }
    }
}

/// Compute the tightest DRM `ClipRect` (inclusive top-left, exclusive bottom-right)
/// covering all differing pixels between two tightly packed XRGB8888 buffers.
/// Returns `None` when the frames are pixel-identical.
fn compute_dirty_rect(prev: &[u8], next: &[u8], drm_w: usize, drm_h: usize) -> Option<ClipRect> {
    let row_bytes = drm_w * 4;
    debug_assert_eq!(prev.len(), row_bytes * drm_h);
    debug_assert_eq!(next.len(), row_bytes * drm_h);

    let mut min_x = drm_w;
    let mut min_y = drm_h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;

    for y in 0..drm_h {
        let start = y * row_bytes;
        let p_row = &prev[start..start + row_bytes];
        let n_row = &next[start..start + row_bytes];
        if p_row == n_row {
            continue;
        }

        if y < min_y {
            min_y = y;
        }
        if y + 1 > max_y {
            max_y = y + 1;
        }

        // Narrow horizontal bounds on this changed row
        let mut x_left = 0usize;
        while x_left < min_x && p_row[x_left * 4..x_left * 4 + 4] == n_row[x_left * 4..x_left * 4 + 4]
        {
            x_left += 1;
        }
        if x_left < min_x {
            min_x = x_left;
        }

        let mut x_right = drm_w;
        while x_right > max_x
            && p_row[(x_right - 1) * 4..x_right * 4] == n_row[(x_right - 1) * 4..x_right * 4]
        {
            x_right -= 1;
        }
        if x_right > max_x {
            max_x = x_right;
        }
    }

    if min_x < max_x && min_y < max_y {
        Some(ClipRect::new(
            min_x as u16,
            min_y as u16,
            max_x as u16,
            max_y as u16,
        ))
    } else {
        None
    }
}

fn detect_panel_orientation(
    card: &Card,
    conn: connector::Handle,
    drm_w: u32,
    drm_h: u32,
) -> PanelRotation {
    if let Ok(props) = card.get_properties(conn) {
        for (&prop_h, &raw_val) in props.iter() {
            if let Ok(info) = card.get_property(prop_h) {
                let name = info.name().to_string_lossy();
                if name == "panel orientation" {
                    let vtype = info.value_type();
                    if let property::Value::Enum(Some(enum_val)) = vtype.convert_value(raw_val) {
                        let ename = String::from_utf8_lossy(enum_val.name().to_bytes());
                        return match ename.as_ref() {
                            "Right Side Up" => PanelRotation::RightUp,
                            "Left Side Up" => PanelRotation::LeftUp,
                            "Upside Down" => PanelRotation::UpsideDown,
                            "Normal" => PanelRotation::Normal,
                            _ => PanelRotation::RightUp,
                        };
                    }
                }
            }
        }
    }
    if drm_h > drm_w {
        PanelRotation::RightUp
    } else {
        PanelRotation::Normal
    }
}

fn find_touchbar_drm_device() -> Result<PathBuf> {
    let symlink = Path::new("/dev/dri/touchbar");
    if symlink.exists() {
        return Ok(symlink.to_path_buf());
    }

    for entry in fs::read_dir("/dev/dri")? {
        let entry = entry?;
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.starts_with("card") {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        let card = Card(file);
        if let Ok(driver) = card.get_driver() {
            let name = driver.name().to_string_lossy();
            if name == "appletbdrm" || name == "apple" {
                return Ok(path);
            }
        }
    }

    Err(anyhow!(
        "no appletbdrm DRM device found (is USB 05ac:8302 switched to bConfigurationValue=2?)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_frames_produce_no_dirty_rect() {
        let w = 60;
        let h = 200;
        let a = vec![0x22u8; w * h * 4];
        let b = a.clone();
        assert!(compute_dirty_rect(&a, &b, w, h).is_none());
    }

    #[test]
    fn single_pixel_change_produces_exact_1x1_clip() {
        let w = 60;
        let h = 200;
        let a = vec![0u8; w * h * 4];
        let mut b = a.clone();
        let px = 17;
        let py = 123;
        let off = (py * w + px) * 4;
        b[off..off + 4].copy_from_slice(&[0xff, 0x80, 0x40, 0xff]);

        let clip = compute_dirty_rect(&a, &b, w, h).expect("expected dirty rect");
        assert_eq!((clip.x1(), clip.y1(), clip.x2(), clip.y2()), (17, 123, 18, 124));
    }

    #[test]
    fn partial_key_highlight_on_rotated_panel_keeps_damage_tight() {
        let drm_w = 60;
        let drm_h = 2008;
        let lw = 2008;
        let lh = 60;
        let src_stride = lw * 4;

        let base_logical = vec![0u8; src_stride * lh];
        let mut pressed_logical = base_logical.clone();
        // Highlight one key spanning logical x=[500..640), y=[8..52)
        for ly in 8..52 {
            for lx in 500..640 {
                let off = ly * src_stride + lx * 4;
                pressed_logical[off..off + 4].copy_from_slice(&[0x9c, 0xfb, 0x82, 0xff]);
            }
        }

        let mut drm_base = vec![0u8; drm_w * drm_h * 4];
        let mut drm_pressed = vec![0u8; drm_w * drm_h * 4];
        rotate_into_drm_buffer(
            &base_logical,
            src_stride,
            lw,
            lh,
            drm_w,
            drm_h,
            PanelRotation::RightUp,
            &mut drm_base,
        );
        rotate_into_drm_buffer(
            &pressed_logical,
            src_stride,
            lw,
            lh,
            drm_w,
            drm_h,
            PanelRotation::RightUp,
            &mut drm_pressed,
        );

        let clip = compute_dirty_rect(&drm_base, &drm_pressed, drm_w, drm_h)
            .expect("expected dirty rect");
        // RightUp maps (lx, ly) -> (dx = 59 - ly, dy = lx)
        // ly in [8..52) -> dx in [8..52); lx in [500..640) -> dy in [500..640)
        assert_eq!((clip.x1(), clip.y1(), clip.x2(), clip.y2()), (8, 500, 52, 640));
    }
}
