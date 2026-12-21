use anyhow::{anyhow, Context, Result};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AbsoluteAxisType, AttributeSet, Device, EventType, InputEvent, Key, SwitchType};
use std::collections::HashMap;
use std::os::unix::io::{AsRawFd, RawFd};

const APPLE_VID: u16 = 0x05ac;
const TOUCHBAR_PID: u16 = 0x8302;

#[derive(Debug, Clone)]
pub enum TouchEvent {
    Down { slot: i32, x_norm: f64 },
    Move { slot: i32, x_norm: f64 },
    Up { slot: i32 },
}

#[derive(Debug, Clone)]
pub enum InputAction {
    Touch(TouchEvent),
    FnChanged(bool),
    UserActivity,
    LidChanged(bool),
}

#[derive(Debug, Clone, Copy)]
struct SlotState {
    active: bool,
    tracking_id: i32,
    raw_axis: i32,
    is_new: bool,
    moved: bool,
}

impl Default for SlotState {
    fn default() -> Self {
        Self {
            active: false,
            tracking_id: -1,
            raw_axis: 0,
            is_new: false,
            moved: false,
        }
    }
}

pub struct InputHub {
    touchbar: Option<Device>,
    touch_axis: AbsoluteAxisType,
    touch_min: f64,
    touch_max: f64,
    current_slot: i32,
    slots: HashMap<i32, SlotState>,
    keyboards: Vec<Device>,
    activity_devs: Vec<Device>,
    lid_switch: Option<Device>,
    uinput: VirtualDevice,
}

impl InputHub {
    pub fn open(keys: &[Key]) -> Result<Self> {
        let mut key_set = AttributeSet::<Key>::new();
        for &k in keys {
            key_set.insert(k);
        }
        let uinput = VirtualDeviceBuilder::new()?
            .name("Omarchy Touch Bar")
            .with_keys(&key_set)?
            .build()
            .context("failed to create /dev/uinput virtual keyboard")?;

        let mut hub = Self {
            touchbar: None,
            touch_axis: AbsoluteAxisType::ABS_MT_POSITION_X,
            touch_min: 0.0,
            touch_max: 1.0,
            current_slot: 0,
            slots: HashMap::new(),
            keyboards: Vec::new(),
            activity_devs: Vec::new(),
            lid_switch: None,
            uinput,
        };
        hub.discover_devices()?;
        Ok(hub)
    }

    pub fn discover_devices(&mut self) -> Result<()> {
        self.touchbar = None;
        self.keyboards.clear();
        self.activity_devs.clear();
        self.lid_switch = None;

        for (path, dev) in evdev::enumerate() {
            let name = dev.name().unwrap_or("").to_string();
            let id = dev.input_id();

            // Skip our own virtual uinput device
            if name == "Omarchy Touch Bar" {
                continue;
            }

            // 1. Touch Bar multitouch digitizer (05ac:8302)
            let has_mt = dev
                .supported_absolute_axes()
                .map(|axes| {
                    axes.contains(AbsoluteAxisType::ABS_MT_POSITION_X)
                        || axes.contains(AbsoluteAxisType::ABS_MT_POSITION_Y)
                })
                .unwrap_or(false);

            if id.vendor() == APPLE_VID && id.product() == TOUCHBAR_PID && has_mt {
                if let Ok(abs_state) = dev.get_abs_state() {
                    let x_info = abs_state[AbsoluteAxisType::ABS_MT_POSITION_X.0 as usize];
                    let y_info = abs_state[AbsoluteAxisType::ABS_MT_POSITION_Y.0 as usize];
                    let x_span = (x_info.maximum - x_info.minimum).abs();
                    let y_span = (y_info.maximum - y_info.minimum).abs();
                    if y_span > x_span {
                        self.touch_axis = AbsoluteAxisType::ABS_MT_POSITION_Y;
                        self.touch_min = y_info.minimum as f64;
                        self.touch_max = y_info.maximum as f64;
                    } else {
                        self.touch_axis = AbsoluteAxisType::ABS_MT_POSITION_X;
                        self.touch_min = x_info.minimum as f64;
                        self.touch_max = x_info.maximum as f64;
                    }
                    eprintln!(
                        "omarchy-touchbar: Touch Bar digitizer {} ({}) axis={:?} range={}..{}",
                        path.display(),
                        name,
                        self.touch_axis,
                        self.touch_min,
                        self.touch_max
                    );
                }
                set_nonblocking(dev.as_raw_fd());
                self.touchbar = Some(dev);
                continue;
            }

            // 2. Lid Switch
            let is_lid = dev
                .supported_switches()
                .map(|s| s.contains(SwitchType::SW_LID))
                .unwrap_or(false);
            if is_lid {
                set_nonblocking(dev.as_raw_fd());
                eprintln!("omarchy-touchbar: Lid switch {} ({})", path.display(), name);
                self.lid_switch = Some(dev);
                continue;
            }

            // 3. Keyboards (specifically watch KEY_FN + general typing activity)
            let has_fn = dev
                .supported_keys()
                .map(|k| k.contains(Key::KEY_FN))
                .unwrap_or(false);
            if has_fn {
                set_nonblocking(dev.as_raw_fd());
                eprintln!("omarchy-touchbar: Fn keyboard {} ({})", path.display(), name);
                self.keyboards.push(dev);
                continue;
            }

            // 4. Trackpad / mouse / external keyboards for activity wake/idle timer
            let is_activity = dev
                .supported_keys()
                .map(|k| k.contains(Key::KEY_SPACE) || k.contains(Key::BTN_LEFT))
                .unwrap_or(false);
            if is_activity {
                set_nonblocking(dev.as_raw_fd());
                self.activity_devs.push(dev);
            }
        }

        if self.touchbar.is_none() {
            return Err(anyhow!(
                "no Touch Bar multitouch input device (05ac:8302) found"
            ));
        }

        Ok(())
    }

    pub fn poll_fds(&self) -> Vec<RawFd> {
        let mut fds = Vec::new();
        if let Some(tb) = &self.touchbar {
            fds.push(tb.as_raw_fd());
        }
        if let Some(lid) = &self.lid_switch {
            fds.push(lid.as_raw_fd());
        }
        for k in &self.keyboards {
            fds.push(k.as_raw_fd());
        }
        for a in &self.activity_devs {
            fds.push(a.as_raw_fd());
        }
        fds
    }

    pub fn is_lid_closed(&self) -> bool {
        if let Some(lid) = &self.lid_switch {
            if let Ok(sw) = lid.get_switch_state() {
                return sw.contains(SwitchType::SW_LID);
            }
        }
        false
    }

    pub fn emit_key(&mut self, key: Key, pressed: bool) {
        let val = if pressed { 1 } else { 0 };
        let ev = InputEvent::new(EventType::KEY, key.code(), val);
        if let Err(err) = self.uinput.emit(&[ev]) {
            eprintln!("omarchy-touchbar: uinput emit failed: {err}");
        }
    }

    pub fn read_actions(&mut self) -> Vec<InputAction> {
        let mut out = Vec::new();

        // 1. Touch Bar multitouch events
        if let Some(tb) = &mut self.touchbar {
            let mut events = Vec::new();
            if let Ok(iter) = tb.fetch_events() {
                events.extend(iter);
            }
            let span = (self.touch_max - self.touch_min).max(1.0);
            for ev in events {
                match ev.event_type() {
                    EventType::ABSOLUTE => {
                        let axis = AbsoluteAxisType(ev.code());
                        if axis == AbsoluteAxisType::ABS_MT_SLOT {
                            self.current_slot = ev.value();
                        } else if axis == AbsoluteAxisType::ABS_MT_TRACKING_ID {
                            let st = self.slots.entry(self.current_slot).or_default();
                            if ev.value() >= 0 {
                                st.tracking_id = ev.value();
                                st.active = true;
                                st.is_new = true;
                                st.moved = false;
                            } else {
                                if st.active {
                                    out.push(InputAction::Touch(TouchEvent::Up {
                                        slot: self.current_slot,
                                    }));
                                }
                                st.tracking_id = -1;
                                st.active = false;
                                st.is_new = false;
                                st.moved = false;
                            }
                        } else if axis == self.touch_axis {
                            let st = self.slots.entry(self.current_slot).or_default();
                            st.raw_axis = ev.value();
                            st.moved = true;
                        }
                    }
                    EventType::SYNCHRONIZATION if ev.code() == 0 => {
                        // SYN_REPORT: flush pending slot downs & moves
                        for (&slot, st) in &mut self.slots {
                            if !st.active {
                                continue;
                            }
                            let x_norm = ((st.raw_axis as f64 - self.touch_min) / span).clamp(0.0, 1.0);
                            if st.is_new {
                                st.is_new = false;
                                st.moved = false;
                                out.push(InputAction::Touch(TouchEvent::Down { slot, x_norm }));
                            } else if st.moved {
                                st.moved = false;
                                out.push(InputAction::Touch(TouchEvent::Move { slot, x_norm }));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // 2. Lid Switch
        if let Some(lid) = &mut self.lid_switch {
            if let Ok(iter) = lid.fetch_events() {
                for ev in iter {
                    if ev.event_type() == EventType::SWITCH && ev.code() == SwitchType::SW_LID.0 {
                        out.push(InputAction::LidChanged(ev.value() != 0));
                    }
                }
            }
        }

        // 3. Keyboards (KEY_FN + user activity)
        for kbd in &mut self.keyboards {
            if let Ok(iter) = kbd.fetch_events() {
                let mut saw_activity = false;
                for ev in iter {
                    if ev.event_type() == EventType::KEY {
                        saw_activity = true;
                        if ev.code() == Key::KEY_FN.code() {
                            out.push(InputAction::FnChanged(ev.value() != 0));
                        }
                    }
                }
                if saw_activity {
                    out.push(InputAction::UserActivity);
                }
            }
        }

        // 4. Other activity devices (trackpad / external mouse / external kbd)
        for dev in &mut self.activity_devs {
            if let Ok(iter) = dev.fetch_events() {
                let mut saw = false;
                for ev in iter {
                    if matches!(
                        ev.event_type(),
                        EventType::KEY | EventType::RELATIVE | EventType::ABSOLUTE
                    ) {
                        saw = true;
                    }
                }
                if saw {
                    out.push(InputAction::UserActivity);
                }
            }
        }

        out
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
