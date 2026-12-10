//! Dashboard: active mode, quick switching, live sensors and history.

use crate::widgets::HistoryChart;
use crate::{Ctx, act};
use adw::prelude::*;
use serde_json::Value;
use std::rc::Rc;

const CPU_C: (f64, f64, f64) = (1.0, 0.42, 0.24);
const GPU_C: (f64, f64, f64) = (0.46, 0.85, 0.36);
const FAN1_C: (f64, f64, f64) = (0.21, 0.52, 0.89);
const FAN2_C: (f64, f64, f64) = (0.75, 0.42, 0.95);

fn label(css: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().xalign(0.0).build();
    for c in css {
        l.add_css_class(c);
    }
    l
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

struct Card {
    root: gtk::Box,
    big: gtk::Label,
    sub: gtk::Label,
    rows: gtk::Label,
}

fn card(title: &str) -> Card {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
    root.add_css_class("card");
    root.add_css_class("card-box");
    root.set_hexpand(true);
    let t = label(&["heading", "dim-label"]);
    t.set_label(title);
    let big = label(&["big-num"]);
    let sub = label(&["mid-num"]);
    let rows = label(&["dim-label"]);
    rows.set_wrap(true);
    root.append(&t);
    root.append(&big);
    root.append(&sub);
    root.append(&rows);
    Card { root, big, sub, rows }
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(24);
    outer.set_margin_bottom(24);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    // --- Hero ------------------------------------------------------------
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = label(&["hero-title"]);
    title.set_label("…");
    let reason = label(&["dim-label"]);
    let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let src_chip = label(&["chip", "accent"]);
    let bat_chip = label(&["chip"]);
    let switch_chip = label(&["chip", "warn"]);
    switch_chip.set_visible(false);
    chips.append(&src_chip);
    chips.append(&bat_chip);
    chips.append(&switch_chip);
    hero.append(&title);
    hero.append(&reason);
    hero.append(&chips);
    outer.append(&hero);

    // --- Quick modes: the 3 slots for the current power source + all -----
    let modes = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    modes.add_css_class("linked");
    let slot_btns: Vec<gtk::ToggleButton> = (0..3)
        .map(|_| {
            let b = gtk::ToggleButton::new();
            b.add_css_class("mode-btn");
            b.set_hexpand(true);
            modes.append(&b);
            b
        })
        .collect();
    let more = gtk::MenuButton::builder().label("All modes").css_classes(["mode-btn"]).build();
    let more_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let pop = gtk::Popover::builder().child(&more_box).build();
    more.set_popover(Some(&pop));
    modes.append(&more);
    outer.append(&modes);

    // --- Cards -----------------------------------------------------------
    let grid = gtk::Grid::builder().column_spacing(12).row_spacing(12).column_homogeneous(true).build();
    let cpu = card("CPU");
    let gpu = card("GPU");
    let fans = card("Fans");
    let bat = card("Battery");
    grid.attach(&cpu.root, 0, 0, 1, 1);
    grid.attach(&gpu.root, 1, 0, 1, 1);
    grid.attach(&fans.root, 0, 1, 1, 1);
    grid.attach(&bat.root, 1, 1, 1, 1);
    outer.append(&grid);

    // --- History ---------------------------------------------------------
    let temps = HistoryChart::new(vec![("CPU", CPU_C), ("GPU", GPU_C)], (30.0, 100.0), "°", 180);
    let duty = HistoryChart::new(vec![("CPU fan", FAN1_C), ("GPU fan", FAN2_C)], (0.0, 100.0), "%", 180);
    for (name, w) in [("Temperatures · last 3 min", &temps.area), ("Fan speed", &duty.area)] {
        let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
        b.add_css_class("card");
        b.add_css_class("card-box");
        let t = label(&["heading", "dim-label"]);
        t.set_label(name);
        b.append(&t);
        b.append(w);
        outer.append(&b);
    }

    // --- Wiring ----------------------------------------------------------
    // Slot buttons: set by status; clicks switch profile.
    let slot_ids: Rc<std::cell::RefCell<[String; 3]>> = Rc::default();
    let updating = Rc::new(std::cell::Cell::new(false));
    for (i, b) in slot_btns.iter().enumerate() {
        let ids = slot_ids.clone();
        let upd = updating.clone();
        let weak = Rc::downgrade(ctx);
        b.connect_toggled(move |b| {
            if upd.get() || !b.is_active() {
                return;
            }
            let Some(ctx) = weak.upgrade() else { return };
            let id = ids.borrow()[i].clone();
            act(&ctx, None, move |d| async move { d.set_profile(&id).await });
        });
    }

    {
        let more_box = more_box.clone();
        let pop = pop.clone();
        ctx.on_data(move |ctx| {
            while let Some(c) = more_box.first_child() {
                more_box.remove(&c);
            }
            for e in ctx.profiles.borrow().iter() {
                let b = gtk::Button::builder().label(&e.p.name).css_classes(["flat"]).build();
                b.set_tooltip_text(Some(&e.p.description));
                let id = e.p.id.clone();
                let pop = pop.clone();
                b.connect_clicked(move |_| {
                    pop.popdown();
                    let id = id.clone();
                    crate::with_ctx(|ctx| act(ctx, None, move |d| async move { d.set_profile(&id).await }));
                });
                more_box.append(&b);
            }
        });
    }

    let temps_c = temps.clone();
    let duty_c = duty.clone();
    let _ = ctx.on_status(move |ctx, s| {
        let active = s["active"].as_str().unwrap_or("");
        let pname = ctx.profile(active).map(|p| p.name).unwrap_or_else(|| active.to_string());
        title.set_label(&pname);
        let mut r = s["reason"].as_str().unwrap_or("").to_string();
        if let Some(m) = s["manual"].as_str() {
            if m == active {
                r += " · temporary until the power source changes";
            }
        }
        reason.set_label(&r);
        let on_ac = s["on_ac"].as_bool().unwrap_or(true);
        src_chip.set_label(if on_ac { "On AC power" } else { "On battery" });
        let b = &s["battery"];
        bat_chip.set_label(&format!("{}%", num(&b["percent"]).unwrap_or(0.0)));
        match s["battery_switch_in_s"].as_u64() {
            Some(t) => {
                switch_chip.set_label(&format!("Battery mode in {t}s"));
                switch_chip.set_visible(true);
            }
            None => switch_chip.set_visible(false),
        }

        // Slots.
        let slots: Vec<String> = s["slots"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        updating.set(true);
        for (i, btn) in slot_btns.iter().enumerate() {
            let id = slots.get(i).cloned().unwrap_or_default();
            btn.set_label(&ctx.profile(&id).map(|p| p.name).unwrap_or_else(|| id.clone()));
            btn.set_active(id == active);
            slot_ids.borrow_mut()[i] = id;
        }
        updating.set(false);

        // CPU.
        let cpu_t = num(&s["cpu_c"]);
        cpu.big.set_label(&cpu_t.map(|t| format!("{t:.0}°C")).unwrap_or("—".into()));
        cpu.sub.set_label(&format!("{} MHz avg · {} max", num(&s["cpu_mhz_avg"]).unwrap_or(0.0), num(&s["cpu_mhz_max"]).unwrap_or(0.0)));
        let c = &s["cpu"];
        let pl = s["cpu_power_limit"].as_str().map(|v| if v == "default" { "firmware".to_string() } else { v.replace(' ', "/") + " W" });
        cpu.rows.set_label(&format!(
            "Boost {} · {} · {}–{} MHz{}",
            if c["boost"].as_bool() == Some(true) { "on" } else { "off" },
            c["epp"].as_str().unwrap_or("").replace('_', " "),
            num(&c["min_mhz"]).unwrap_or(0.0),
            num(&c["max_mhz"]).unwrap_or(0.0),
            pl.map(|p| format!(" · power limit {p}")).unwrap_or_default()
        ));

        // GPU.
        let g = &s["gpu"];
        let state = s["dgpu_state"].as_str().unwrap_or("");
        let gpu_t = num(&g["temp_c"]);
        if g.is_null() {
            gpu.big.set_label(if state == "suspended" { "Asleep" } else { "Idle" });
            gpu.sub.set_label(if state == "suspended" { "Powered off — saving battery" } else { "Awake, not queried" });
            gpu.rows.set_label("");
        } else {
            gpu.big.set_label(&gpu_t.map(|t| format!("{t:.0}°C")).unwrap_or("—".into()));
            gpu.sub.set_label(&format!("{:.0} W of {:.0} W", num(&g["power_w"]).unwrap_or(0.0), num(&g["power_limit_w"]).unwrap_or(0.0)));
            gpu.rows.set_label(&format!("{:.0} MHz · {:.0}% busy", num(&g["clock_mhz"]).unwrap_or(0.0), num(&g["util_pct"]).unwrap_or(0.0)));
        }
        let mux = match s["gpu_mux"].as_str() {
            Some("1") => " · discrete mode",
            Some("0") => " · hybrid mode",
            _ => "",
        };
        if !mux.is_empty() {
            gpu.rows.set_label(&format!("{}{mux}", gpu.rows.label()));
        }

        // Fans.
        let rpm: Vec<f64> = s["fan_rpm"].as_array().map(|a| a.iter().filter_map(num).collect()).unwrap_or_default();
        let du: Vec<f64> = s["fan_duty"].as_array().map(|a| a.iter().filter_map(num).collect()).unwrap_or_default();
        let at = |v: &Vec<f64>, i: usize| v.get(i).copied().unwrap_or(0.0);
        fans.big.set_label(&format!("{:.0} / {:.0}", at(&rpm, 0), at(&rpm, 1)));
        fans.sub.set_label("RPM · CPU / GPU");
        fans.rows.set_label(&format!(
            "CPU fan {:.0}% · GPU fan {:.0}%{}",
            at(&du, 0),
            at(&du, 1),
            if s["fan_mode_raw"].as_str() == Some("0") { " · full speed" } else { "" }
        ));

        // Battery.
        let pct = num(&b["percent"]).unwrap_or(0.0);
        let w = num(&b["power_w"]).unwrap_or(0.0);
        bat.big.set_label(&format!("{pct:.0}%"));
        let status = b["status"].as_str().unwrap_or("");
        bat.sub.set_label(&if w > 0.1 { format!("{w:.1} W · {}", status.to_lowercase()) } else { status.to_lowercase() });
        let e = num(&b["energy_wh"]).unwrap_or(0.0);
        let full = num(&b["energy_full_wh"]).unwrap_or(0.0);
        bat.rows.set_label(&if !on_ac && w > 0.5 {
            let h = e / w;
            format!("About {}h {:02}m left · {e:.0} of {full:.0} Wh", h as u32, ((h.fract()) * 60.0) as u32)
        } else {
            format!("{e:.0} of {full:.0} Wh")
        });

        // History.
        let gt = if state == "suspended" { f32::NAN } else { gpu_t.map(|t| t as f32).unwrap_or(f32::NAN) };
        temps_c.push(&[cpu_t.map(|t| t as f32).unwrap_or(f32::NAN), gt]);
        duty_c.push(&[at(&du, 0) as f32, at(&du, 1) as f32]);
    });

    let clamp = adw::Clamp::builder().maximum_size(1000).child(&outer).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build().upcast()
}
