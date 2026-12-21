use crate::config::RotationOverride;
use anyhow::{anyhow, Context, Result};
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{connector, crtc, framebuffer, property, ClipRect, Device as ControlDevice, Mode};
use drm::Device;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelRotation {
    Normal,
    UpsideDown,
    RightUp,
    LeftUp,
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
        })
    }

    /// Blit a Cairo ARGB32 / XRGB8888 landscape buffer (`logical_w x logical_h`)
    /// onto the Touch Bar DRM dumb buffer with appropriate rotation and flush.
    pub fn present(&mut self, src_bgra: &[u8], src_stride: usize) -> Result<()> {
        let dst_pitch = self.db.pitch() as usize;
        let drm_w = self.drm_w as usize;
        let drm_h = self.drm_h as usize;
        let lw = self.logical_w as usize;
        let lh = self.logical_h as usize;

        {
            let mut map = self.card.map_dumb_buffer(&mut self.db)?;
            let dst = map.as_mut();

            match self.rotation {
                PanelRotation::RightUp => {
                    // Logical (lx, ly) -> DRM (dx = drm_w - 1 - ly, dy = lx)
                    for ly in 0..lh {
                        let src_row = &src_bgra[ly * src_stride..];
                        let dx = (drm_w - 1) - ly;
                        let dx_off = dx * 4;
                        for lx in 0..lw {
                            let s = lx * 4;
                            let d = lx * dst_pitch + dx_off;
                            dst[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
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
                            dst[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                        }
                    }
                }
                PanelRotation::Normal => {
                    for ly in 0..lh {
                        let src_row = &src_bgra[ly * src_stride..ly * src_stride + lw * 4];
                        let d = ly * dst_pitch;
                        dst[d..d + lw * 4].copy_from_slice(src_row);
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
                            dst[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                        }
                    }
                }
            }
        }

        if self.use_dirty_fb {
            let clip = ClipRect::new(0, 0, self.drm_w as u16, self.drm_h as u16);
            if let Err(err) = self.card.dirty_framebuffer(self.fb, &[clip]) {
                eprintln!("omarchy-touchbar: dirty_framebuffer failed ({err}), falling back to set_crtc");
                self.use_dirty_fb = false;
                self.card.set_crtc(
                    self.crtc,
                    Some(self.fb),
                    (0, 0),
                    &[self.connector],
                    Some(self.mode),
                )?;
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

        Ok(())
    }

    pub fn clear_black(&mut self) -> Result<()> {
        {
            let mut map = self.card.map_dumb_buffer(&mut self.db)?;
            map.as_mut().fill(0);
        }
        let clip = ClipRect::new(0, 0, self.drm_w as u16, self.drm_h as u16);
        let _ = self.card.dirty_framebuffer(self.fb, &[clip]);
        Ok(())
    }
}

impl Drop for DrmDisplay {
    fn drop(&mut self) {
        let _ = self.clear_black();
        let _ = self.card.destroy_framebuffer(self.fb);
        let _ = self.card.destroy_dumb_buffer(self.db);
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
