//! Fans tab: two DJ-style dials for direct, manual fan control, optionally
//! linked. Turning a dial switches to manual; the switch returns to the
//! active mode's curves. Emergency limits always win.

use crate::dial::Dial;
use crate::{Ctx, with_ctx};
use adw::prelude::*;
use gtk::glib;
use serde_json::Value;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

const CPU_C: (f64, f64, f64) = (1.0, 0.42, 0.24);
const GPU_C: (f64, f64, f64) = (0.46, 0.85, 0.36);

struct Page {
    cpu: Dial,
    gpu: Dial,
    manual: adw::SwitchRow,
    link: gtk::ToggleButton,
    /// Ignore our own programmatic changes.
    filling: Cell<bool>,
    generation: Cell<u64>,
    /// After the user touches a dial, don't let status overwrite it for a bit.
    touched: Cell<Option<std::time::Instant>>,
}

impl Page {
    /// Send the dial values ~80 ms after the last movement.
    fn push(self: &Rc<Self>) {
        let g = self.generation.get() + 1;
        self.generation.set(g);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(80), move || {
            let Some(me) = weak.upgrade() else { return };
            if me.generation.get() != g {
                return;
            }
            let (on, c, gp) = (me.manual.is_active(), me.cpu.value(), me.gpu.value());
            crate::client::call(
                move |d| async move { d.set_manual_fans(on, c, gp).await },
                |r| {
                    if let Err(e) = r {
                        with_ctx(|ctx| ctx.toast(&e));
                    }
                },
            );
        });
    }

    fn dial_moved(self: &Rc<Self>, which: usize, delta: f64) {
        self.touched.set(Some(std::time::Instant::now()));
        if self.link.is_active() {
            let other = if which == 0 { &self.gpu } else { &self.cpu };
            other.set_value(other.value() + delta);
        }
        if !self.manual.is_active() {
            self.filling.set(true);
            self.manual.set_active(true);
            self.filling.set(false);
        }
        self.cpu.set_active(true);
        self.gpu.set_active(true);
        self.push();
    }
}

fn dial_column(title: &str, d: &Dial) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let t = gtk::Label::builder().label(title).css_classes(["title-4"]).build();
    b.append(&t);
    b.append(&d.area);
    b
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Widget {
    let cpu = Dial::new(CPU_C);
    let gpu = Dial::new(GPU_C);
    let link = gtk::ToggleButton::builder()
        .icon_name("insert-link-symbolic")
        .tooltip_text("Link the dials: turning one turns both")
        .valign(gtk::Align::Center)
        .css_classes(["circular", "flat"])
        .build();
    let link_label = gtk::Label::builder().label("Link").css_classes(["caption", "dim-label"]).build();
    let link_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    link_box.set_valign(gtk::Align::Center);
    link_box.append(&link);
    link_box.append(&link_label);

    let deck = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    deck.set_halign(gtk::Align::Center);
    deck.add_css_class("card");
    deck.add_css_class("card-box");
    deck.append(&dial_column("CPU fan", &cpu));
    deck.append(&link_box);
    deck.append(&dial_column("GPU fan", &gpu));

    let page_pref = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::builder()
        .title("Manual control")
        .description("Turn a dial to take over the fans. Switch off to go back to the current mode's curves.")
        .build();
    let manual = adw::SwitchRow::builder().title("Manual fan control").build();
    group.add(&manual);
    let presets = adw::ActionRow::builder().title("Presets").build();
    let pbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    pbox.set_valign(gtk::Align::Center);
    let preset_btns: Vec<(gtk::Button, f64)> = [("Quiet", 30.0), ("Medium", 55.0), ("High", 80.0), ("Max", 100.0)]
        .iter()
        .map(|(l, v)| (gtk::Button::builder().label(*l).css_classes(["pill"]).build(), *v))
        .collect();
    for (b, _) in &preset_btns {
        pbox.append(b);
    }
    presets.add_suffix(&pbox);
    group.add(&presets);
    let safety = adw::ActionRow::builder().title("Safety").subtitle("…").build();
    safety.set_subtitle_lines(2);
    group.add(&safety);
    page_pref.add(&group);

    let page = Rc::new(Page {
        cpu: cpu.clone(),
        gpu: gpu.clone(),
        manual: manual.clone(),
        link: link.clone(),
        filling: Cell::new(false),
        generation: Cell::new(0),
        touched: Cell::new(None),
    });

    {
        let w = Rc::downgrade(&page);
        cpu.connect_changed(move |_, d| {
            if let Some(p) = w.upgrade() {
                p.dial_moved(0, d);
            }
        });
    }
    {
        let w = Rc::downgrade(&page);
        gpu.connect_changed(move |_, d| {
            if let Some(p) = w.upgrade() {
                p.dial_moved(1, d);
            }
        });
    }
    {
        let w = Rc::downgrade(&page);
        manual.connect_active_notify(move |r| {
            let Some(p) = w.upgrade() else { return };
            if p.filling.get() {
                return;
            }
            p.cpu.set_active(r.is_active());
            p.gpu.set_active(r.is_active());
            p.touched.set(Some(std::time::Instant::now()));
            p.push();
        });
    }
    for (b, v) in &preset_btns {
        let w = Rc::downgrade(&page);
        let v = *v;
        b.connect_clicked(move |_| {
            let Some(p) = w.upgrade() else { return };
            p.cpu.set_value(v);
            p.gpu.set_value(v);
            p.dial_moved(2, 0.0);
        });
    }

    // Live status: RPM under each dial; while not manual, the dials mirror
    // what the curves are doing.
    {
        let w = Rc::downgrade(&page);
        let _ = ctx.on_status(move |_, s: &Value| {
            let Some(p) = w.upgrade() else { return };
            let rpm = |i: usize| s["fan_rpm"][i].as_f64().unwrap_or(0.0);
            let cpu_t = s["cpu_c"].as_f64();
            let gpu_t = s["gpu"]["temp_c"].as_f64();
            let t = |v: Option<f64>| v.map(|t| format!(" · {t:.0}°C")).unwrap_or_default();
            p.cpu.set_sub(&format!("{:.0} RPM{}", rpm(0), t(cpu_t)));
            p.gpu.set_sub(&format!(
                "{:.0} RPM{}",
                rpm(1),
                if s["dgpu_state"] == "suspended" { " · asleep".into() } else { t(gpu_t) }
            ));
            let em = |i: usize| s["emergency_c"][i].as_u64().unwrap_or(0);
            safety.set_subtitle(&format!(
                "Both fans go to 100 % at {} °C CPU or {} °C GPU, even in manual mode.",
                em(0),
                em(1)
            ));
            let recently = p.touched.get().is_some_and(|t| t.elapsed() < Duration::from_secs(3));
            if recently {
                return;
            }
            let manual = s["manual_fans"].as_array().map(|a| (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0)));
            p.filling.set(true);
            p.manual.set_active(manual.is_some());
            p.filling.set(false);
            p.cpu.set_active(manual.is_some());
            p.gpu.set_active(manual.is_some());
            let duty = |i: usize| s["fan_duty"][i].as_f64().unwrap_or(0.0);
            // Show what the fans are actually doing (emergency included).
            p.cpu.set_value(duty(0));
            p.gpu.set_value(duty(1));
        });
    }

    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.set_margin_top(24);
    let deck_clamp = adw::Clamp::builder().maximum_size(760).child(&deck).build();
    deck_clamp.set_margin_start(12);
    deck_clamp.set_margin_end(12);
    b.append(&deck_clamp);
    b.append(&page_pref);
    let root = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&b).build();
    root.connect_destroy(move |_| {
        let _keep = &page;
    });
    root.upcast()
}
