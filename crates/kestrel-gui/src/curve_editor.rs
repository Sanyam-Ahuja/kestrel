//! Draggable fan-curve editor.
//!   drag a point to move it · click empty space to add a point ·
//!   right-click (or long-press) a point to remove it.
//! A vertical marker shows the live temperature and the duty it maps to.

use gtk::prelude::*;
use gtk::cairo;
use kestrel_core::curve::{FanCurve, Point};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const T_MIN: f64 = 20.0;
const T_MAX: f64 = 100.0;
const PAD_L: f64 = 40.0;
const PAD_R: f64 = 14.0;
const PAD_T: f64 = 14.0;
const PAD_B: f64 = 28.0;
const HIT: f64 = 14.0;

#[derive(Clone)]
pub struct CurveEditor {
    pub area: gtk::DrawingArea,
    curve: Rc<RefCell<FanCurve>>,
    live: Rc<Cell<Option<f32>>>,
    hover: Rc<Cell<Option<usize>>>,
    drag: Rc<Cell<Option<(usize, f64, f64)>>>,
    start: Rc<Cell<(f64, f64)>>,
    color: (f64, f64, f64),
}

struct Geo {
    w: f64,
    h: f64,
}

impl Geo {
    fn x(&self, t: f64) -> f64 {
        PAD_L + (t - T_MIN) / (T_MAX - T_MIN) * (self.w - PAD_L - PAD_R)
    }
    fn y(&self, d: f64) -> f64 {
        PAD_T + (1.0 - d / 100.0) * (self.h - PAD_T - PAD_B)
    }
    fn t(&self, x: f64) -> f64 {
        T_MIN + (x - PAD_L) / (self.w - PAD_L - PAD_R) * (T_MAX - T_MIN)
    }
    fn d(&self, y: f64) -> f64 {
        (1.0 - (y - PAD_T) / (self.h - PAD_T - PAD_B)) * 100.0
    }
}

impl CurveEditor {
    pub fn new(curve: FanCurve, color: (f64, f64, f64)) -> CurveEditor {
        let area = gtk::DrawingArea::builder().content_height(220).hexpand(true).build();
        area.add_css_class("curve-editor");
        let ed = CurveEditor {
            area,
            curve: Rc::new(RefCell::new(curve)),
            live: Rc::new(Cell::new(None)),
            hover: Rc::new(Cell::new(None)),
            drag: Rc::new(Cell::new(None)),
            start: Rc::new(Cell::new((0.0, 0.0))),
            color,
        };
        ed.setup_draw();
        ed.setup_input();
        ed
    }

    pub fn curve(&self) -> FanCurve {
        self.curve.borrow().clone()
    }

    pub fn set_live(&self, t: Option<f32>) {
        if self.live.get() != t {
            self.live.set(t);
            self.area.queue_draw();
        }
    }

    fn geo(&self) -> Geo {
        Geo { w: self.area.width() as f64, h: self.area.height() as f64 }
    }

    fn hit(&self, x: f64, y: f64) -> Option<usize> {
        let g = self.geo();
        self.curve
            .borrow()
            .points
            .iter()
            .enumerate()
            .map(|(i, p)| (i, (g.x(p.temp as f64) - x).hypot(g.y(p.duty as f64) - y)))
            .filter(|(_, d)| *d <= HIT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    fn setup_draw(&self) {
        let me = self.clone();
        self.area.set_draw_func(move |area, cr, w, h| {
            let g = Geo { w: w as f64, h: h as f64 };
            let fg = area.color();
            let (fr, fgc, fb) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
            let (r, gr, b) = me.color;
            cr.set_font_size(10.0);

            // Grid + labels.
            cr.set_line_width(1.0);
            for d in (0..=100).step_by(25) {
                let y = g.y(d as f64).round() + 0.5;
                cr.set_source_rgba(fr, fgc, fb, if d == 0 { 0.25 } else { 0.08 });
                cr.move_to(PAD_L, y);
                cr.line_to(g.w - PAD_R, y);
                let _ = cr.stroke();
                cr.set_source_rgba(fr, fgc, fb, 0.55);
                cr.move_to(4.0, y + 3.5);
                let _ = cr.show_text(&format!("{d}%"));
                cr.new_path();
            }
            for t in (20..=100).step_by(10) {
                let x = g.x(t as f64).round() + 0.5;
                cr.set_source_rgba(fr, fgc, fb, 0.08);
                cr.move_to(x, PAD_T);
                cr.line_to(x, g.h - PAD_B);
                let _ = cr.stroke();
                cr.set_source_rgba(fr, fgc, fb, 0.55);
                cr.move_to(x - 9.0, g.h - PAD_B + 16.0);
                let _ = cr.show_text(&format!("{t}°"));
                cr.new_path();
            }

            let c = me.curve.borrow();
            let pts: Vec<(f64, f64)> = c.points.iter().map(|p| (g.x(p.temp as f64), g.y(p.duty as f64))).collect();
            if pts.is_empty() {
                return;
            }
            // Path: flat before first point and after last point.
            let path = |cr: &cairo::Context| {
                cr.move_to(PAD_L, pts[0].1);
                for (x, y) in &pts {
                    cr.line_to(*x, *y);
                }
                cr.line_to(g.w - PAD_R, pts[pts.len() - 1].1);
            };
            // Fill under the curve.
            path(cr);
            cr.line_to(g.w - PAD_R, g.y(0.0));
            cr.line_to(PAD_L, g.y(0.0));
            cr.close_path();
            let grad = cairo::LinearGradient::new(0.0, PAD_T, 0.0, g.h - PAD_B);
            grad.add_color_stop_rgba(0.0, r, gr, b, 0.35);
            grad.add_color_stop_rgba(1.0, r, gr, b, 0.03);
            let _ = cr.set_source(&grad);
            let _ = cr.fill();
            // Line.
            path(cr);
            cr.set_source_rgb(r, gr, b);
            cr.set_line_width(2.5);
            cr.set_line_join(cairo::LineJoin::Round);
            let _ = cr.stroke();

            // Live temperature marker.
            if let Some(t) = me.live.get() {
                let t = (t as f64).clamp(T_MIN, T_MAX);
                let x = g.x(t);
                let d = c.duty_at(t as f32) as f64;
                cr.set_source_rgba(fr, fgc, fb, 0.5);
                cr.set_line_width(1.0);
                cr.set_dash(&[3.0, 3.0], 0.0);
                cr.move_to(x, PAD_T);
                cr.line_to(x, g.h - PAD_B);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
                cr.arc(x, g.y(d), 4.5, 0.0, std::f64::consts::TAU);
                cr.set_source_rgb(fr, fgc, fb);
                let _ = cr.fill();
                let label = format!("{t:.0}°C: {d:.0}%");
                let tx = if x > g.w - 110.0 { x - 98.0 } else { x + 8.0 };
                cr.move_to(tx, PAD_T + 12.0);
                let _ = cr.show_text(&label);
                cr.new_path(); // show_text leaves a current point
            }

            // Points.
            let hover = me.hover.get();
            let dragging = me.drag.get().map(|d| d.0);
            for (i, (x, y)) in pts.iter().enumerate() {
                let active = hover == Some(i) || dragging == Some(i);
                cr.new_path();
                cr.arc(*x, *y, if active { 7.5 } else { 5.5 }, 0.0, std::f64::consts::TAU);
                cr.set_source_rgb(r, gr, b);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
                cr.set_line_width(2.0);
                let _ = cr.stroke();
                if active {
                    let p = c.points[i];
                    cr.set_source_rgb(fr, fgc, fb);
                    let tx = if *x > g.w - 80.0 { x - 70.0 } else { x + 10.0 };
                    cr.move_to(tx, (y - 10.0).max(PAD_T + 10.0));
                    let _ = cr.show_text(&format!("{}°C · {}%", p.temp, p.duty));
                }
            }
        });
    }

    fn setup_input(&self) {
        // Hover feedback.
        let motion = gtk::EventControllerMotion::new();
        {
            let me = self.clone();
            motion.connect_motion(move |_, x, y| {
                let h = me.hit(x, y);
                if h != me.hover.get() {
                    me.hover.set(h);
                    me.area.set_cursor_from_name(Some(if h.is_some() { "grab" } else { "crosshair" }));
                    me.area.queue_draw();
                }
            });
        }
        {
            let me = self.clone();
            motion.connect_leave(move |_| {
                me.hover.set(None);
                me.area.queue_draw();
            });
        }
        self.area.add_controller(motion);

        // Drag to move; a click without movement on empty space adds a point.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        {
            let me = self.clone();
            drag.connect_drag_begin(move |_, x, y| {
                me.start.set((x, y));
                me.drag.set(me.hit(x, y).map(|i| (i, x, y)));
                me.area.queue_draw();
            });
        }
        {
            let me = self.clone();
            drag.connect_drag_update(move |_, dx, dy| {
                let Some((i, x0, y0)) = me.drag.get() else { return };
                let g = me.geo();
                let mut c = me.curve.borrow_mut();
                let n = c.points.len();
                let lo = if i > 0 { c.points[i - 1].temp as f64 + 1.0 } else { T_MIN };
                let hi = if i + 1 < n { c.points[i + 1].temp as f64 - 1.0 } else { T_MAX };
                let t = g.t(x0 + dx).clamp(lo, hi).round() as u8;
                let d = g.d(y0 + dy).clamp(0.0, 100.0).round() as u8;
                c.points[i] = Point { temp: t, duty: d };
                drop(c);
                me.area.queue_draw();
            });
        }
        {
            let me = self.clone();
            drag.connect_drag_end(move |_, dx, dy| {
                let was = me.drag.take();
                let moved = dx.abs() > 2.0 || dy.abs() > 2.0;
                match was {
                    Some(_) if moved => {
                        // Keep the curve monotonic (hotter never gets less air).
                        me.curve.borrow_mut().normalize();
                        me.area.queue_draw();
                    }
                    None if !moved => {
                        // Click on empty space: add a point.
                        let (x, y) = me.start.get();
                        {
                            let g = me.geo();
                            let t = g.t(x).clamp(T_MIN, T_MAX).round() as u8;
                            let d = g.d(y).clamp(0.0, 100.0).round() as u8;
                            let mut c = me.curve.borrow_mut();
                            if !c.points.iter().any(|p| p.temp == t) && c.points.len() < 12 {
                                c.points.push(Point { temp: t, duty: d });
                                c.normalize();
                                drop(c);
                                me.area.queue_draw();
                            }
                        }
                    }
                    _ => {}
                }
                me.area.queue_draw();
            });
        }
        self.area.add_controller(drag);

        // Right-click removes a point (curves keep at least 2).
        let click = gtk::GestureClick::new();
        click.set_button(3);
        {
            let me = self.clone();
            click.connect_pressed(move |_, _, x, y| {
                if let Some(i) = me.hit(x, y) {
                    let mut c = me.curve.borrow_mut();
                    if c.points.len() > 2 {
                        c.points.remove(i);
                        drop(c);
                        me.hover.set(None);
                        me.area.queue_draw();
                        me.area.queue_draw();
                    }
                }
            });
        }
        self.area.add_controller(click);
        self.area.set_cursor_from_name(Some("crosshair"));
        self.area.set_tooltip_text(Some("Drag points · click to add · right-click to remove"));
    }
}
