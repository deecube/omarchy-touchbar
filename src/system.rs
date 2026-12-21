use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use std::fs;
use std::os::unix::io::{AsFd, AsRawFd, RawFd};
use std::path::{Path, PathBuf};

pub struct Backlight {
    brightness_path: Option<PathBuf>,
    max_brightness: u8,
    last_written: Option<u8>,
}

impl Backlight {
    pub fn open() -> Self {
        let dir = find_backlight_dir();
        let (brightness_path, max_brightness) = if let Some(d) = dir {
            let max = fs::read_to_string(d.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u8>().ok())
                .unwrap_or(2);
            (Some(d.join("brightness")), max)
        } else {
            (None, 2)
        };
        Self {
            brightness_path,
            max_brightness,
            last_written: None,
        }
    }

    pub fn set(&mut self, level: u8) {
        let Some(path) = &self.brightness_path else {
            return;
        };
        let clamped = level.min(self.max_brightness);
        if self.last_written == Some(clamped) {
            return;
        }
        if let Err(err) = fs::write(path, format!("{clamped}\n")) {
            eprintln!(
                "omarchy-touchbar: failed to write brightness {clamped} to {}: {err}",
                path.display()
            );
        } else {
            self.last_written = Some(clamped);
        }
    }
}

fn find_backlight_dir() -> Option<PathBuf> {
    let preferred = Path::new("/sys/class/backlight/appletb_backlight");
    if preferred.exists() {
        return Some(preferred.to_path_buf());
    }
    let entries = fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.contains("appletb") || name.contains("touchbar") || name.contains("dfr") {
            return Some(entry.path());
        }
    }
    None
}

/// Fast `/proc` scan to check lock & desktop screensaver state.
pub struct ProcessFlags {
    pub hyprlock_running: bool,
    pub omarchy_screensaver_running: bool,
}

pub fn scan_processes() -> ProcessFlags {
    let mut flags = ProcessFlags {
        hyprlock_running: false,
        omarchy_screensaver_running: false,
    };

    let Ok(entries) = fs::read_dir("/proc") else {
        return flags;
    };

    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(s) = fname.to_str() else { continue };
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        if let Ok(comm) = fs::read_to_string(comm_path) {
            match comm.trim() {
                "hyprlock" => flags.hyprlock_running = true,
                "omarchy-screens" | "omarchy-screensaver" => {
                    flags.omarchy_screensaver_running = true;
                }
                _ => {}
            }
        }
        if flags.hyprlock_running && flags.omarchy_screensaver_running {
            break;
        }
    }

    flags
}

pub fn is_session_locked() -> bool {
    let Ok(entries) = fs::read_dir("/run/systemd/sessions") else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Ok(content) = fs::read_to_string(&path) {
                let is_seat0 = content.lines().any(|l| l == "SEAT=seat0");
                let is_locked = content.lines().any(|l| l == "LOCKED=1");
                if is_seat0 && is_locked {
                    return true;
                }
            }
        }
    }
    false
}

/// Event-driven Linux inotify watcher over config, theme, branding, and logind session dirs.
/// Watching the nearest existing ancestor directory survives atomic file swaps and newly created dirs.
pub struct PathWatcher {
    inotify: Option<Inotify>,
    targets: Vec<PathBuf>,
}

impl PathWatcher {
    pub fn new(targets: Vec<PathBuf>) -> Self {
        let mut w = Self {
            inotify: None,
            targets,
        };
        w.rearm();
        w
    }

    pub fn set_targets(&mut self, targets: Vec<PathBuf>) {
        if self.targets != targets {
            self.targets = targets;
            self.rearm();
        }
    }

    pub fn rearm(&mut self) {
        let Ok(ino) = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC) else {
            self.inotify = None;
            return;
        };
        let mask = AddWatchFlags::IN_CLOSE_WRITE
            | AddWatchFlags::IN_MOVED_TO
            | AddWatchFlags::IN_CREATE
            | AddWatchFlags::IN_DELETE
            | AddWatchFlags::IN_ATTRIB;

        let mut watched: Vec<PathBuf> = Vec::new();
        for target in &self.targets {
            if let Some(dir) = nearest_existing_dir(target) {
                if !watched.contains(&dir) && ino.add_watch(&dir, mask).is_ok() {
                    watched.push(dir);
                }
            }
        }
        self.inotify = Some(ino);
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.inotify.as_ref().map(|i| i.as_fd().as_raw_fd())
    }

    /// Drain pending inotify events; returns true if anything changed and re-arms watches.
    pub fn drain(&mut self) -> bool {
        let Some(ino) = &self.inotify else {
            return false;
        };
        let mut changed = false;
        while let Ok(events) = ino.read_events() {
            if events.is_empty() {
                break;
            }
            changed = true;
        }
        if changed {
            self.rearm();
        }
        changed
    }
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(p) = cur {
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}
