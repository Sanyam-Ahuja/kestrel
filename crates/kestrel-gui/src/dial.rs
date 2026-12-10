//! A DJ-style rotary knob (0-100 %). Drag in a circle or up/down, scroll,
//! or use the arrow keys when focused.

use gtk::cairo;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

const START: f64 = 0.75 * PI; // 135°
const SWEEP: f64 = 1.5 * PI; // 270°

type Cb = Rc<RefCell<Option<Box<dyn Fn(f64, f64)>>>>;

#[derive(Clone)]
pub struct Dial {
    pub area: gtk::DrawingArea,
    value: Rc<Cell<f64>>,
    sub: Rc<RefCell<String>>,
    color: (f64, f64, f64),
    active: Rc<Cell<bool>>,
    drag_start: Rc<Cell<f64>>,
    /// Called with (new value, delta) on user changes.
    on_change: Cb,
}

impl Dial {
    pub fn new(color: (f64, f64, f64)) -> Dial {
        let area = gtk::DrawingArea::builder()
            .content_width(230)
            .content_height(230)
            .focusable(true)
            .can_focus(true)
            .halign(gtk::Align::Center)
            .build();
        area.set_cursor_from_name(Some("grab"));
        let d = Dial {
            area,
            value: Rc::new(Cell::new(0.0)),
            sub: Rc::new(RefCell::new(String::new())),
            color,
            active: Rc::new(Cell::new(true)),
            drag_start: Rc::new(Cell::new(0.0)),
            on_change: Rc::new(RefCell::new(None)),
        };
        d.setup();
        d
    }

    pub fn value(&self) -> f64 {
        self.value.get()
    }

    /// Set without notifying (e.g. from live status or a linked dial).
    pub fn set_value(&self, v: f64) {
        let v = v.clamp(0.0, 100.0);
        if (self.value.get() - v).abs() > 0.05 {
            self.value.set(v);
            self.area.queue_draw();
        }
    }

    pub fn set_sub(&self, s: &str) {
        if *self.sub.borrow() != s {
            *self.sub.borrow_mut() = s.to_string();
            self.area.queue_draw();
        }
    }

    /// Dimmed look when the dial only mirrors the automatic curve.
    pub fn set_active(&self, a: bool) {
        if self.active.get() != a {
            self.active.set(a);
            self.area.queue_draw();
        }
    }

    pub fn connect_changed(&self, f: impl Fn(f64, f64) + 'static) {
        *self.on_change.borrow_mut() = Some(Box::new(f));
    }

    fn user_set(&self, v: f64) {
        let v = v.clamp(0.0, 100.0).round();
        let old = self.value.get();
        if (v - old).abs() < 0.5 {
            return;
        }
        self.value.set(v);
        self.area.queue_draw();
        if let Some(f) = self.on_change.borrow().as_ref() {
            f(v, v - old);
        }
    }

    fn setup(&self) {
        let me = self.clone();
        self.area.set_draw_func(move |area, cr, w, h| me.draw(area, cr, w as f64, h as f64));

        // Drag: angle around the centre sets the value; pure vertical
        // motion near the centre also works (up = faster).
        let drag = gtk::GestureDrag::new();
        {
            let me = self.clone();
            drag.connect_drag_begin(move |_, x, y| {
                me.area.grab_focus();
                me.area.set_cursor_from_name(Some("grabbing"));
                me.drag_start.set(me.value.get());
                me.set_from_point(x, y);
            });
        }
        {
            let me = self.clone();
            drag.connect_drag_update(move |g, dx, dy| {
                let Some((x0, y0)) = g.start_point() else { return };
                let (w, h) = (me.area.width() as f64, me.area.height() as f64);
                let r = ((x0 + dx - w / 2.0).powi(2) + (y0 + dy - h / 2.0).powi(2)).sqrt();
                if r < 28.0 {
                    // Too close to the centre for a stable angle: use vertical drag.
                    me.user_set(me.drag_start.get() - dy * 0.5);
                } else {
                    me.set_from_point(x0 + dx, y0 + dy);
                }
            });
        }
        {
            let me = self.clone();
            drag.connect_drag_end(move |_, _, _| me.area.set_cursor_from_name(Some("grab")));
        }
        self.area.add_controller(drag);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let me = self.clone();
            scroll.connect_scroll(move |_, _, dy| {
                me.user_set(me.value.get() - dy * 2.0);
                gtk::glib::Propagation::Stop
            });
        }
        self.area.add_controller(scroll);

        let keys = gtk::EventControllerKey::new();
        {
            let me = self.clone();
            keys.connect_key_pressed(move |_, k, _, _| {
                use gtk::gdk::Key;
                let step = match k {
                    Key::Up | Key::Right => 1.0,
                    Key::Down | Key::Left => -1.0,
                    Key::Page_Up => 10.0,
                    Key::Page_Down => -10.0,
                    Key::Home => -100.0,
                    Key::End => 100.0,
                    _ => return gtk::glib::Propagation::Proceed,
                };
                me.user_set(me.value.get() + step);
                gtk::glib::Propagation::Stop
            });
        }
        self.area.add_controller(keys);
    }

    fn set_from_point(&self, x: f64, y: f64) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        let a = (y - h / 2.0).atan2(x - w / 2.0); // -π..π, 0 = right
        // Angle measured from START, wrapped into 0..2π.
        let rel = (a - START).rem_euclid(2.0 * PI);
        let v = if rel <= SWEEP {
            rel / SWEEP * 100.0
        } else if rel < SWEEP + (2.0 * PI - SWEEP) / 2.0 {
            100.0 // in the dead zone past the max end
        } else {
            0.0
        };
        // Don't jump across the dead zone mid-drag (0 ↔ 100).
        if (v - self.value.get()).abs() > 60.0 {
            return;
        }
        self.user_set(v);
    }

    fn draw(&self, area: &gtk::DrawingArea, cr: &cairo::Context, w: f64, h: f64) {
        let fg = area.color();
        let (fr, fgc, fb) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
        let (r, g, b) = self.color;
        let alpha = if self.active.get() { 1.0 } else { 0.45 };
        let (cx, cy) = (w / 2.0, h / 2.0);
        let rad = (w.min(h) / 2.0) - 14.0;
        let v = self.value.get() / 100.0;

        // Ticks.
        cr.set_line_width(2.0);
        for i in 0..=20 {
            let a = START + SWEEP * i as f64 / 20.0;
            let (r1, r2) = (rad + 4.0, rad + if i % 5 == 0 { 11.0 } else { 7.0 });
            let lit = (i as f64 / 20.0) <= v + 1e-6;
            if lit {
                cr.set_source_rgba(r, g, b, 0.9 * alpha);
            } else {
                cr.set_source_rgba(fr, fgc, fb, 0.18);
            }
            cr.move_to(cx + r1 * a.cos(), cy + r1 * a.sin());
            cr.line_to(cx + r2 * a.cos(), cy + r2 * a.sin());
            let _ = cr.stroke();
        }
        // Track.
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_width(10.0);
        cr.set_source_rgba(fr, fgc, fb, 0.10);
        cr.arc(cx, cy, rad - 8.0, START, START + SWEEP);
        let _ = cr.stroke();
        // Value arc.
        if v > 0.0 {
            cr.set_source_rgba(r, g, b, alpha);
            cr.arc(cx, cy, rad - 8.0, START, START + SWEEP * v);
            let _ = cr.stroke();
        }
        // Knob body.
        let kr = rad - 22.0;
        let grad = cairo::RadialGradient::new(cx - kr * 0.3, cy - kr * 0.4, kr * 0.1, cx, cy, kr);
        grad.add_color_stop_rgb(0.0, 0.30, 0.30, 0.34);
        grad.add_color_stop_rgb(1.0, 0.13, 0.13, 0.16);
        cr.new_path();
        cr.arc(cx, cy, kr, 0.0, 2.0 * PI);
        let _ = cr.set_source(&grad);
        let _ = cr.fill_preserve();
        cr.set_line_width(1.5);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
        let _ = cr.stroke();
        // Pointer.
        let a = START + SWEEP * v;
        cr.set_line_width(4.0);
        cr.set_source_rgba(r, g, b, alpha);
        cr.move_to(cx + (kr - 22.0) * a.cos(), cy + (kr - 22.0) * a.sin());
        cr.line_to(cx + (kr - 6.0) * a.cos(), cy + (kr - 6.0) * a.sin());
        let _ = cr.stroke();
        // Focus ring.
        if area.has_focus() {
            cr.set_line_width(2.0);
            cr.set_source_rgba(r, g, b, 0.35);
            cr.arc(cx, cy, kr + 3.0, 0.0, 2.0 * PI);
            let _ = cr.stroke();
        }
        // Labels.
        cr.new_path();
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95 * alpha.max(0.7));
        cr.set_font_size(30.0);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        let txt = format!("{:.0}%", self.value.get());
        if let Ok(ext) = cr.text_extents(&txt) {
            cr.move_to(cx - ext.width() / 2.0 - ext.x_bearing(), cy + 6.0);
            let _ = cr.show_text(&txt);
        }
        cr.new_path();
        cr.set_font_size(11.0);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.6);
        let sub = self.sub.borrow();
        if let Ok(ext) = cr.text_extents(&sub) {
            cr.move_to(cx - ext.width() / 2.0 - ext.x_bearing(), cy + 26.0);
            let _ = cr.show_text(&sub);
        }
        cr.new_path();
    }
}
