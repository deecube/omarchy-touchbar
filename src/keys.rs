use crate::theme::{Rgb, Theme};
use cairo::Context;
use evdev::Key;
use pango::FontDescription;
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    BrightnessDown,
    BrightnessUp,
    Layout,
    MicMute,
    KbdDown,
    KbdUp,
    Prev,
    PlayPause,
    Next,
    VolMute,
    VolDown,
    VolUp,
    Text(&'static str),
}

#[derive(Debug, Clone)]
pub struct Button {
    pub key: Key,
    pub icon: Icon,
    pub x: f64,
    pub w: f64,
    pub pressed: bool,
}

#[derive(Debug, Clone)]
pub struct KeyLayout {
    pub media_buttons: Vec<Button>,
    pub fn_buttons: Vec<Button>,
}

impl KeyLayout {
    pub fn new(width: f64, show_escape: bool) -> Self {
        let mut media_specs: Vec<(Key, Icon)> = Vec::new();
        let mut fn_specs: Vec<(Key, Icon)> = Vec::new();

        if show_escape {
            media_specs.push((Key::KEY_ESC, Icon::Text("esc")));
            fn_specs.push((Key::KEY_ESC, Icon::Text("esc")));
        }

        media_specs.extend_from_slice(&[
            (Key::KEY_BRIGHTNESSDOWN, Icon::BrightnessDown),
            (Key::KEY_BRIGHTNESSUP, Icon::BrightnessUp),
            (Key::KEY_SWITCHVIDEOMODE, Icon::Layout),
            (Key::KEY_MICMUTE, Icon::MicMute),
            (Key::KEY_KBDILLUMDOWN, Icon::KbdDown),
            (Key::KEY_KBDILLUMUP, Icon::KbdUp),
            (Key::KEY_PREVIOUSSONG, Icon::Prev),
            (Key::KEY_PLAYPAUSE, Icon::PlayPause),
            (Key::KEY_NEXTSONG, Icon::Next),
            (Key::KEY_MUTE, Icon::VolMute),
            (Key::KEY_VOLUMEDOWN, Icon::VolDown),
            (Key::KEY_VOLUMEUP, Icon::VolUp),
        ]);

        fn_specs.extend_from_slice(&[
            (Key::KEY_F1, Icon::Text("F1")),
            (Key::KEY_F2, Icon::Text("F2")),
            (Key::KEY_F3, Icon::Text("F3")),
            (Key::KEY_F4, Icon::Text("F4")),
            (Key::KEY_F5, Icon::Text("F5")),
            (Key::KEY_F6, Icon::Text("F6")),
            (Key::KEY_F7, Icon::Text("F7")),
            (Key::KEY_F8, Icon::Text("F8")),
            (Key::KEY_F9, Icon::Text("F9")),
            (Key::KEY_F10, Icon::Text("F10")),
            (Key::KEY_F11, Icon::Text("F11")),
            (Key::KEY_F12, Icon::Text("F12")),
        ]);

        Self {
            media_buttons: layout_buttons(&media_specs, width, show_escape),
            fn_buttons: layout_buttons(&fn_specs, width, show_escape),
        }
    }

    pub fn buttons(&self, fn_layer: bool) -> &[Button] {
        if fn_layer {
            &self.fn_buttons
        } else {
            &self.media_buttons
        }
    }

    pub fn buttons_mut(&mut self, fn_layer: bool) -> &mut [Button] {
        if fn_layer {
            &mut self.fn_buttons
        } else {
            &mut self.media_buttons
        }
    }

    pub fn hit_test(&self, fn_layer: bool, x: f64) -> Option<usize> {
        self.buttons(fn_layer)
            .iter()
            .position(|b| x >= b.x && x <= b.x + b.w)
    }

    pub fn clear_pressed(&mut self) {
        for b in &mut self.media_buttons {
            b.pressed = false;
        }
        for b in &mut self.fn_buttons {
            b.pressed = false;
        }
    }

    pub fn all_keys(&self) -> Vec<Key> {
        let mut keys = Vec::new();
        for b in self.media_buttons.iter().chain(self.fn_buttons.iter()) {
            if !keys.contains(&b.key) {
                keys.push(b.key);
            }
        }
        keys
    }
}

fn layout_buttons(specs: &[(Key, Icon)], total_width: f64, has_escape: bool) -> Vec<Button> {
    let n = specs.len();
    if n == 0 {
        return Vec::new();
    }
    let margin_x = 12.0;
    let gap = 12.0;
    // Slight visual group gaps on the 12-key row: [2 display] [2 omarchy] [2 kbd] [3 media] [3 audio]
    let group_extra = if !has_escape && n == 12 { 14.0 } else { 0.0 };
    let group_breaks: &[usize] = if !has_escape && n == 12 {
        &[2, 4, 6, 9]
    } else if has_escape && n == 13 {
        &[1, 3, 5, 7, 10]
    } else {
        &[]
    };

    let total_gaps = (n - 1) as f64 * gap + group_breaks.len() as f64 * group_extra;
    let btn_w = ((total_width - 2.0 * margin_x - total_gaps) / n as f64).max(40.0);

    let mut buttons = Vec::with_capacity(n);
    let mut x = margin_x;
    for (i, &(key, icon)) in specs.iter().enumerate() {
        if i > 0 {
            x += gap;
            if group_breaks.contains(&i) {
                x += group_extra;
            }
        }
        buttons.push(Button {
            key,
            icon,
            x,
            w: btn_w,
            pressed: false,
        });
        x += btn_w;
    }
    buttons
}

pub fn render_keys(
    cr: &Context,
    _width: f64,
    height: f64,
    buttons: &[Button],
    theme: &Theme,
    font_family: &str,
) {
    // Pure OLED black backdrop
    cr.set_source_rgb(0.0, 0.0, 0.0);
    let _ = cr.paint();

    let pad_y = 6.0;
    let btn_h = (height - 2.0 * pad_y).max(20.0);
    let radius = 10.0;

    let mut font_desc = FontDescription::from_string(font_family);
    font_desc.set_absolute_size(20.0 * pango::SCALE as f64);
    font_desc.set_weight(pango::Weight::Semibold);

    for btn in buttons {
        let (fill, fg, border) = if btn.pressed {
            (theme.key_active_bg, theme.key_active_fg, theme.accent)
        } else {
            (theme.key_bg, theme.key_fg, theme.key_border)
        };

        // Rounded button cap
        rounded_rect(cr, btn.x, pad_y, btn.w, btn_h, radius);
        let (r, g, b) = fill.as_f64();
        cr.set_source_rgb(r, g, b);
        let _ = cr.fill_preserve();

        let (br, bg, bb) = border.as_f64();
        cr.set_source_rgba(br, bg, bb, if btn.pressed { 0.95 } else { 0.55 });
        cr.set_line_width(1.25);
        let _ = cr.stroke();

        // Subtle accent indicator dot at top-center when pressed
        let cx = btn.x + btn.w * 0.5;
        let cy = pad_y + btn_h * 0.5;
        draw_icon(cr, btn.icon, cx, cy, fg, &font_desc);
    }
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI * 0.5);
    cr.arc(x + r, y + h - r, r, PI * 0.5, PI);
    cr.arc(x + r, y + r, r, PI, PI * 1.5);
    cr.close_path();
}

fn draw_icon(
    cr: &Context,
    icon: Icon,
    cx: f64,
    cy: f64,
    color: Rgb,
    font_desc: &FontDescription,
) {
    let (r, g, b) = color.as_f64();
    cr.set_source_rgb(r, g, b);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    match icon {
        Icon::Text(label) => {
            let layout = pangocairo::functions::create_layout(cr);
            layout.set_font_description(Some(font_desc));
            layout.set_text(label);
            let (tw, th) = layout.pixel_size();
            cr.move_to(cx - tw as f64 * 0.5, cy - th as f64 * 0.5);
            pangocairo::functions::show_layout(cr, &layout);
        }
        Icon::BrightnessDown => draw_sun(cr, cx, cy, 4.5, 8.5, 11.0, 2.0),
        Icon::BrightnessUp => draw_sun(cr, cx, cy, 5.5, 10.0, 14.0, 2.2),
        Icon::Layout => {
            // Tiling layout icon (3 clean tiles)
            cr.set_line_width(2.0);
            rounded_rect(cr, cx - 12.0, cy - 9.0, 10.5, 18.0, 2.0);
            let _ = cr.stroke();
            rounded_rect(cr, cx + 1.5, cy - 9.0, 10.5, 7.5, 2.0);
            let _ = cr.stroke();
            rounded_rect(cr, cx + 1.5, cy + 1.5, 10.5, 7.5, 2.0);
            let _ = cr.stroke();
        }
        Icon::MicMute => {
            // Microphone capsule + stand + slash
            cr.set_line_width(2.0);
            rounded_rect(cr, cx - 4.0, cy - 11.0, 8.0, 12.0, 4.0);
            let _ = cr.stroke();
            cr.new_sub_path();
            cr.arc(cx, cy - 2.0, 8.0, 0.15 * PI, 0.85 * PI);
            let _ = cr.stroke();
            cr.move_to(cx, cy + 6.0);
            cr.line_to(cx, cy + 10.5);
            cr.move_to(cx - 4.5, cy + 10.5);
            cr.line_to(cx + 4.5, cy + 10.5);
            let _ = cr.stroke();
            // Diagonal mute slash
            cr.set_line_width(2.2);
            cr.move_to(cx - 10.5, cy - 9.5);
            cr.line_to(cx + 10.5, cy + 9.5);
            let _ = cr.stroke();
        }
        Icon::KbdDown => draw_kbd_light(cr, cx, cy, false),
        Icon::KbdUp => draw_kbd_light(cr, cx, cy, true),
        Icon::Prev => {
            // Vertical bar + two left-pointing triangles
            cr.rectangle(cx - 11.5, cy - 7.5, 2.6, 15.0);
            let _ = cr.fill();
            draw_tri_left(cr, cx - 8.0, cy, 8.5, 7.5);
            draw_tri_left(cr, cx + 1.5, cy, 8.5, 7.5);
        }
        Icon::PlayPause => {
            // Play triangle + pause bars
            cr.move_to(cx - 11.5, cy - 8.0);
            cr.line_to(cx - 0.5, cy);
            cr.line_to(cx - 11.5, cy + 8.0);
            cr.close_path();
            let _ = cr.fill();
            cr.rectangle(cx + 3.0, cy - 7.5, 3.0, 15.0);
            cr.rectangle(cx + 8.5, cy - 7.5, 3.0, 15.0);
            let _ = cr.fill();
        }
        Icon::Next => {
            draw_tri_right(cr, cx - 10.0, cy, 8.5, 7.5);
            draw_tri_right(cr, cx - 0.5, cy, 8.5, 7.5);
            cr.rectangle(cx + 9.0, cy - 7.5, 2.6, 15.0);
            let _ = cr.fill();
        }
        Icon::VolMute => {
            draw_speaker(cr, cx - 4.0, cy);
            cr.set_line_width(2.2);
            cr.move_to(cx + 3.0, cy - 4.5);
            cr.line_to(cx + 11.0, cy + 4.5);
            cr.move_to(cx + 11.0, cy - 4.5);
            cr.line_to(cx + 3.0, cy + 4.5);
            let _ = cr.stroke();
        }
        Icon::VolDown => {
            draw_speaker(cr, cx - 4.0, cy);
            cr.set_line_width(2.1);
            cr.new_sub_path();
            cr.arc(cx + 1.0, cy, 6.0, -0.32 * PI, 0.32 * PI);
            let _ = cr.stroke();
        }
        Icon::VolUp => {
            draw_speaker(cr, cx - 5.5, cy);
            cr.set_line_width(2.1);
            cr.new_sub_path();
            cr.arc(cx - 0.5, cy, 5.5, -0.32 * PI, 0.32 * PI);
            let _ = cr.stroke();
            cr.new_sub_path();
            cr.arc(cx - 0.5, cy, 10.5, -0.36 * PI, 0.36 * PI);
            let _ = cr.stroke();
        }
    }
}

fn draw_sun(cr: &Context, cx: f64, cy: f64, r_inner: f64, r_ray_in: f64, r_ray_out: f64, lw: f64) {
    cr.set_line_width(lw);
    cr.new_sub_path();
    cr.arc(cx, cy, r_inner, 0.0, 2.0 * PI);
    let _ = cr.stroke();
    for i in 0..8 {
        let a = i as f64 * (PI / 4.0);
        cr.move_to(cx + a.cos() * r_ray_in, cy + a.sin() * r_ray_in);
        cr.line_to(cx + a.cos() * r_ray_out, cy + a.sin() * r_ray_out);
    }
    let _ = cr.stroke();
}

fn draw_kbd_light(cr: &Context, cx: f64, cy: f64, bright: bool) {
    cr.set_line_width(2.1);
    let base_y = cy + 6.5;
    cr.move_to(cx - 6.0, base_y);
    cr.line_to(cx + 6.0, base_y);
    let _ = cr.stroke();

    let (r_in, r_out) = if bright { (7.5, 13.0) } else { (7.5, 10.5) };
    let angles = [-PI, -0.75 * PI, -0.5 * PI, -0.25 * PI, 0.0];
    for a in angles {
        cr.move_to(cx + a.cos() * r_in, base_y + a.sin() * r_in);
        cr.line_to(cx + a.cos() * r_out, base_y + a.sin() * r_out);
    }
    let _ = cr.stroke();
}

fn draw_tri_left(cr: &Context, x_tip: f64, cy: f64, w: f64, half_h: f64) {
    cr.move_to(x_tip, cy);
    cr.line_to(x_tip + w, cy - half_h);
    cr.line_to(x_tip + w, cy + half_h);
    cr.close_path();
    let _ = cr.fill();
}

fn draw_tri_right(cr: &Context, x_base: f64, cy: f64, w: f64, half_h: f64) {
    cr.move_to(x_base, cy - half_h);
    cr.line_to(x_base + w, cy);
    cr.line_to(x_base, cy + half_h);
    cr.close_path();
    let _ = cr.fill();
}

fn draw_speaker(cr: &Context, cx: f64, cy: f64) {
    cr.move_to(cx - 7.0, cy - 3.5);
    cr.line_to(cx - 2.5, cy - 3.5);
    cr.line_to(cx + 3.0, cy - 8.5);
    cr.line_to(cx + 3.0, cy + 8.5);
    cr.line_to(cx - 2.5, cy + 3.5);
    cr.line_to(cx - 7.0, cy + 3.5);
    cr.close_path();
    let _ = cr.fill();
}
