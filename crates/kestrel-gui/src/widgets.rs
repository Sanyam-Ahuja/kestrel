//! Custom-drawn widgets: keyboard zone preview and live history chart.

use gtk::cairo;
use gtk::prelude::*;
use kestrel_core::profile::Rgb;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

// ---------------------------------------------------------------------------
// Keyboard preview

/// Rows of key widths (units). Total 15 u per row. Keys flagged WASD by
/// (row, index).
const ROWS: [&[f64]; 6] = [
    &[1.0; 15],
    &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0],
    &[1.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.5],
    &[1.75, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.25],
    &[2.25, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.75],
    &[1.25, 1.0, 1.25, 1.25, 5.25, 1.0, 1.0, 1.0, 1.0, 1.0],
];
const WASD: [(usize, usize); 4] = [(2, 2), (3, 1), (3, 2), (3, 3)];

#[derive(Clone)]
pub struct KeyboardPreview {
    pub area: gtk::DrawingArea,
    zones: Rc<RefCell<[Rgb; 4]>>,
    on: Rc<std::cell::Cell<bool>>,
}

impl KeyboardPreview {
    pub fn new() -> KeyboardPreview {
        let area = gtk::DrawingArea::builder().content_height(190).hexpand(true).build();
        let kp = KeyboardPreview {
            area,
            zones: Rc::new(RefCell::new([Rgb([40, 40, 40]); 4])),
            on: Rc::new(std::cell::Cell::new(true)),
        };
        let z = kp.zones.clone();
        let on = kp.on.clone();
        kp.area.set_draw_func(move |_, cr, w, h| draw_keyboard(cr, w as f64, h as f64, &z.borrow(), on.get()));
        kp
    }

    pub fn set(&self, zones: [Rgb; 4], on: bool) {
        if *self.zones.borrow() != zones || self.on.get() != on {
            *self.zones.borrow_mut() = zones;
            self.on.set(on);
            self.area.queue_draw();
        }
    }
}

fn draw_keyboard(cr: &cairo::Context, w: f64, h: f64, zones: &[Rgb; 4], on: bool) {
    let unit = (w / 15.6).min(h / 6.6);
    let kw = unit * 15.0;
    let ox = (w - kw) / 2.0;
    let oy = (h - unit * 6.3) / 2.0;
    // Deck.
    rounded(cr, ox - unit * 0.3, oy - unit * 0.25, kw + unit * 0.6, unit * 6.8, unit * 0.35);
    cr.set_source_rgb(0.09, 0.09, 0.11);
    let _ = cr.fill();
    let gap = unit * 0.1;
    for (r, row) in ROWS.iter().enumerate() {
        let mut x = ox;
        let y = oy + r as f64 * unit * 1.05;
        for (i, kwu) in row.iter().enumerate() {
            let kx = x;
            let kwid = kwu * unit;
            x += kwid;
            let cx = (kx + kwid / 2.0 - ox) / kw;
            // Firmware zone order: 0 right, 1 middle, 2 left, 3 wasd.
            let zone = if WASD.contains(&(r, i)) {
                3
            } else if cx < 0.33 {
                2
            } else if cx < 0.66 {
                1
            } else {
                0
            };
            let c = zones[zone];
            let (cr_, cg, cb) = (c.0[0] as f64 / 255.0, c.0[1] as f64 / 255.0, c.0[2] as f64 / 255.0);
            // Glow under the key.
            if on {
                rounded(cr, kx + gap * 0.2, y + gap * 0.2, kwid - gap * 0.4, unit - gap * 0.4, unit * 0.18);
                cr.set_source_rgba(cr_, cg, cb, 0.55);
                let _ = cr.fill();
            }
            // Key cap.
            rounded(cr, kx + gap, y + gap, kwid - 2.0 * gap, unit - 2.0 * gap, unit * 0.14);
            cr.set_source_rgb(0.13, 0.13, 0.15);
            let _ = cr.fill_preserve();
            if on {
                cr.set_source_rgba(cr_, cg, cb, 0.22);
                let _ = cr.fill_preserve();
            }
            cr.set_line_width(1.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.05);
            let _ = cr.stroke();
            // Legend glyph: a small lit bar.
            if on {
                let lw = (kwid - 2.0 * gap) * 0.32;
                rounded(cr, kx + kwid / 2.0 - lw / 2.0, y + unit * 0.42, lw, unit * 0.12, unit * 0.06);
                cr.set_source_rgb(cr_, cg, cb);
                let _ = cr.fill();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// History chart

pub struct Series {
    pub name: &'static str,
    pub color: (f64, f64, f64),
    pub data: VecDeque<f32>,
}

#[derive(Clone)]
pub struct HistoryChart {
    pub area: gtk::DrawingArea,
    series: Rc<RefCell<Vec<Series>>>,
    cap: usize,
    range: (f32, f32),
    unit: &'static str,
}

impl HistoryChart {
    pub fn new(series: Vec<(&'static str, (f64, f64, f64))>, range: (f32, f32), unit: &'static str, cap: usize) -> Self {
        let area = gtk::DrawingArea::builder().content_height(150).hexpand(true).build();
        let s = Rc::new(RefCell::new(
            series.into_iter().map(|(name, color)| Series { name, color, data: VecDeque::with_capacity(cap) }).collect(),
        ));
        let chart = HistoryChart { area, series: s, cap, range, unit };
        let me = chart.clone();
        chart.area.set_draw_func(move |area, cr, w, h| me.draw(area, cr, w as f64, h as f64));
        chart
    }

    /// Push one sample per series (NaN = gap). Bounded to `cap` samples.
    pub fn push(&self, values: &[f32]) {
        let mut s = self.series.borrow_mut();
        for (ser, v) in s.iter_mut().zip(values) {
            if ser.data.len() == self.cap {
                ser.data.pop_front();
            }
            ser.data.push_back(*v);
        }
        drop(s);
        self.area.queue_draw();
    }

    fn draw(&self, area: &gtk::DrawingArea, cr: &cairo::Context, w: f64, h: f64) {
        let fg = area.color();
        let (fr, fgc, fb) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
        let (lo, hi) = self.range;
        let (pl, pr, pt, pb) = (34.0, 8.0, 22.0, 6.0);
        let y_of = |v: f32| pt + (1.0 - ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f64) * (h - pt - pb);
        cr.set_font_size(10.0);
        cr.set_line_width(1.0);
        let steps = 4;
        for i in 0..=steps {
            let v = lo + (hi - lo) * i as f32 / steps as f32;
            let y = y_of(v).round() + 0.5;
            cr.set_source_rgba(fr, fgc, fb, 0.08);
            cr.move_to(pl, y);
            cr.line_to(w - pr, y);
            let _ = cr.stroke();
            cr.set_source_rgba(fr, fgc, fb, 0.5);
            cr.move_to(2.0, y + 3.5);
            let _ = cr.show_text(&format!("{v:.0}{}", self.unit));
            cr.new_path();
        }
        let series = self.series.borrow();
        // Legend.
        let mut lx = pl;
        for s in series.iter() {
            let (r, g, b) = s.color;
            cr.set_source_rgb(r, g, b);
            rounded(cr, lx, 6.0, 10.0, 10.0, 3.0);
            let _ = cr.fill();
            cr.set_source_rgba(fr, fgc, fb, 0.8);
            cr.move_to(lx + 14.0, 15.0);
            let last = s.data.back().filter(|v| v.is_finite()).map(|v| format!(" {v:.0}{}", self.unit)).unwrap_or_default();
            let label = format!("{}{last}", s.name);
            let _ = cr.show_text(&label);
            cr.new_path();
            lx += 22.0 + label.len() as f64 * 6.2;
        }
        let dx = (w - pl - pr) / (self.cap.max(2) - 1) as f64;
        for s in series.iter() {
            let (r, g, b) = s.color;
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(2.0);
            cr.set_line_join(cairo::LineJoin::Round);
            let offset = self.cap - s.data.len();
            let mut pen = false;
            for (i, v) in s.data.iter().enumerate() {
                let x = pl + (offset + i) as f64 * dx;
                if !v.is_finite() {
                    pen = false;
                    continue;
                }
                if pen {
                    cr.line_to(x, y_of(*v));
                } else {
                    cr.move_to(x, y_of(*v));
                    pen = true;
                }
            }
            let _ = cr.stroke();
        }
    }
}
