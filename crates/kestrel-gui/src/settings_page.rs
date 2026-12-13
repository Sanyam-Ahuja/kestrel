//! Settings: automatic switching, GNOME power-menu slots, safety, graphics.

use crate::{Ctx, act, with_ctx};
use adw::prelude::*;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn patch(key: &'static str, v: Value) {
    let body = json!({ key: v }).to_string();
    with_ctx(|ctx| act(ctx, None, move |d| async move { d.update_settings(&body).await }));
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Widget {
    let page = adw::PreferencesPage::new();
    let filling = Rc::new(Cell::new(true));
    // Profile ids in combo order.
    let ids: Rc<RefCell<Vec<String>>> = Rc::default();

    let mk_combo = |title: &str, subtitle: &str| {
        adw::ComboRow::builder().title(title).subtitle(subtitle).model(&gtk::StringList::new(&[])).build()
    };

    // --- Automatic switching -----------------------------------------------
    let auto = adw::PreferencesGroup::builder()
        .title("Automatic switching")
        .description("Kestrel picks a mode when you plug in or unplug. Choosing a mode yourself always wins until the power source changes.")
        .build();
    let auto_sw = adw::SwitchRow::builder().title("Switch modes with the power source").build();
    let ac_def = mk_combo("Mode on AC", "Used when you plug in");
    let bat_def = mk_combo("Mode on battery", "Used after the delay below");
    let delay = adw::SpinRow::with_range(0.0, 600.0, 5.0);
    delay.set_title("Battery delay (seconds)");
    delay.set_subtitle("How long to stay in the AC mode after unplugging");
    for w in [auto_sw.upcast_ref::<gtk::Widget>(), ac_def.upcast_ref(), bat_def.upcast_ref(), delay.upcast_ref()] {
        auto.add(w);
    }
    page.add(&auto);

    // --- GNOME power menu ----------------------------------------------------
    let menu = adw::PreferencesGroup::builder()
        .title("System power menu")
        .description("GNOME's quick settings show three buttons. Choose which Kestrel mode each one picks, separately on AC and on battery.")
        .build();
    let slot_names = ["Power Saver", "Balanced", "Performance"];
    let ac_slots: Vec<adw::ComboRow> = slot_names.iter().map(|n| mk_combo(&format!("{n} on AC"), "")).collect();
    let bat_slots: Vec<adw::ComboRow> = slot_names.iter().map(|n| mk_combo(&format!("{n} on battery"), "")).collect();
    for r in ac_slots.iter().chain(&bat_slots) {
        menu.add(r);
    }
    page.add(&menu);

    // --- Safety ----------------------------------------------------------------
    let safety = adw::PreferencesGroup::builder()
        .title("Safety")
        .description("At these temperatures both fans run at 100 % regardless of the mode. Firmware thermal protection always stays on.")
        .build();
    let em_cpu = adw::SpinRow::with_range(70.0, 100.0, 1.0);
    em_cpu.set_title("CPU emergency temperature (°C)");
    let em_gpu = adw::SpinRow::with_range(65.0, 95.0, 1.0);
    em_gpu.set_title("GPU emergency temperature (°C)");
    let pl_min = adw::SpinRow::with_range(0.0, 100.0, 5.0);
    pl_min.set_title("Drop custom battery power limits below (%)");
    pl_min.set_subtitle("Protects you from a sudden shutdown at low charge");
    let floor_sw = adw::SwitchRow::builder()
        .title("Safe manual fan speed")
        .subtitle("A manual speed (Fn+Alt+↑/↓, quick settings) is a minimum: the mode's curve can still raise the fans when a chip heats up")
        .build();
    safety.add(&em_cpu);
    safety.add(&em_gpu);
    safety.add(&floor_sw);
    safety.add(&pl_min);
    page.add(&safety);

    // --- Graphics -----------------------------------------------------------------
    let gfx = adw::PreferencesGroup::builder().title("Graphics").build();
    let hdmi = adw::SwitchRow::builder()
        .title("Allow HDMI output")
        .subtitle("HDMI is wired to the NVIDIA GPU, so allowing it keeps that GPU awake. Takes effect after you log out.")
        .build();
    let mux = adw::ComboRow::builder()
        .title("GPU mode")
        .subtitle("Hybrid saves power. Discrete sends everything through the NVIDIA GPU. Needs a reboot.")
        .model(&gtk::StringList::new(&["Hybrid", "Discrete"]))
        .build();
    gfx.add(&hdmi);
    gfx.add(&mux);
    page.add(&gfx);

    // --- Fill from data ------------------------------------------------------------
    {
        let (filling, ids) = (filling.clone(), ids.clone());
        let (auto_sw, ac_def, bat_def, delay) = (auto_sw.clone(), ac_def.clone(), bat_def.clone(), delay.clone());
        let (ac_slots, bat_slots) = (ac_slots.clone(), bat_slots.clone());
        let (em_cpu, em_gpu, pl_min) = (em_cpu.clone(), em_gpu.clone(), pl_min.clone());
        let floor_sw = floor_sw.clone();
        ctx.on_data(move |ctx| {
            let Some(s) = ctx.settings.borrow().clone() else { return };
            filling.set(true);
            let list: Vec<(String, String)> = ctx.profiles.borrow().iter().map(|e| (e.p.id.clone(), e.p.name.clone())).collect();
            let names: Vec<&str> = list.iter().map(|(_, n)| n.as_str()).collect();
            *ids.borrow_mut() = list.iter().map(|(i, _)| i.clone()).collect();
            let pos = |id: &str| list.iter().position(|(i, _)| i == id).unwrap_or(0) as u32;
            for (row, id) in [(&ac_def, &s.ac_profile), (&bat_def, &s.battery_profile)]
                .into_iter()
                .chain(ac_slots.iter().zip(s.ac_slots.iter()))
                .chain(bat_slots.iter().zip(s.battery_slots.iter()))
            {
                row.set_model(Some(&gtk::StringList::new(&names)));
                row.set_selected(pos(id));
            }
            auto_sw.set_active(s.auto_switch);
            delay.set_value(s.battery_delay_s as f64);
            em_cpu.set_value(s.emergency_cpu_c as f64);
            em_gpu.set_value(s.emergency_gpu_c as f64);
            pl_min.set_value(s.pl_min_battery_percent as f64);
            floor_sw.set_active(s.manual_fans_floor);
            filling.set(false);
        });
    }
    {
        let filling = filling.clone();
        let (hdmi, mux) = (hdmi.clone(), mux.clone());
        let last: Rc<RefCell<(Option<bool>, Option<String>)>> = Rc::default();
        let _ = ctx.on_status(move |_, s| {
            let h = s["hdmi_allowed"].as_bool();
            let m = s["gpu_mux"].as_str().map(String::from);
            if *last.borrow() == (h, m.clone()) {
                return;
            }
            *last.borrow_mut() = (h, m.clone());
            let was = filling.replace(true);
            if let Some(h) = h {
                hdmi.set_active(h);
            }
            mux.set_selected(if m.as_deref() == Some("1") { 1 } else { 0 });
            mux.set_sensitive(m.is_some());
            filling.set(was);
        });
    }

    // --- Changes -------------------------------------------------------------------
    {
        let f = filling.clone();
        auto_sw.connect_active_notify(move |r| {
            if !f.get() {
                patch("auto_switch", json!(r.is_active()));
            }
        });
    }
    {
        let f = filling.clone();
        floor_sw.connect_active_notify(move |r| {
            if !f.get() {
                patch("manual_fans_floor", json!(r.is_active()));
            }
        });
    }
    for (row, key) in [(&ac_def, "ac_profile"), (&bat_def, "battery_profile")] {
        let (f, ids) = (filling.clone(), ids.clone());
        row.connect_selected_notify(move |r| {
            if f.get() {
                return;
            }
            if let Some(id) = ids.borrow().get(r.selected() as usize) {
                patch(key, json!(id));
            }
        });
    }
    for (rows, key) in [(&ac_slots, "ac_slots"), (&bat_slots, "battery_slots")] {
        for r in rows.iter() {
            let (f, ids, all) = (filling.clone(), ids.clone(), rows.clone());
            r.connect_selected_notify(move |_| {
                if f.get() {
                    return;
                }
                let ids = ids.borrow();
                let v: Vec<String> = all.iter().filter_map(|c| ids.get(c.selected() as usize).cloned()).collect();
                if v.len() == 3 {
                    patch(key, json!(v));
                }
            });
        }
    }
    for (row, key) in [(&delay, "battery_delay_s"), (&em_cpu, "emergency_cpu_c"), (&em_gpu, "emergency_gpu_c"), (&pl_min, "pl_min_battery_percent")] {
        let f = filling.clone();
        row.connect_value_notify(move |r| {
            if !f.get() {
                patch(key, json!(r.value() as u64));
            }
        });
    }
    {
        let f = filling.clone();
        hdmi.connect_active_notify(move |r| {
            if f.get() {
                return;
            }
            let allow = r.is_active();
            with_ctx(|ctx| {
                let weak = Rc::downgrade(ctx);
                crate::client::call(
                    move |d| async move { d.set_hdmi(allow).await },
                    move |res| {
                        if let Some(ctx) = weak.upgrade() {
                            ctx.toast(&res.unwrap_or_else(|e| e));
                        }
                    },
                );
            });
        });
    }
    {
        let f = filling.clone();
        mux.connect_selected_notify(move |r| {
            if f.get() {
                return;
            }
            let v = if r.selected() == 1 { "1" } else { "0" };
            let row = r.clone();
            let f2 = f.clone();
            let confirm = adw::AlertDialog::new(
                Some("Change GPU mode?"),
                Some("The new mode takes effect after a reboot. Save your work first."),
            );
            confirm.add_responses(&[("cancel", "Cancel"), ("ok", "Change")]);
            confirm.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
            confirm.connect_response(None, move |_, resp| {
                if resp == "ok" {
                    with_ctx(|ctx| {
                        let weak = Rc::downgrade(ctx);
                        crate::client::call(
                            move |d| async move { d.set_gpu_mux(v).await },
                            move |res| {
                                if let Some(ctx) = weak.upgrade() {
                                    ctx.toast(&res.unwrap_or_else(|e| e));
                                }
                            },
                        );
                    });
                } else {
                    // Put the selector back.
                    f2.set(true);
                    row.set_selected(if v == "1" { 0 } else { 1 });
                    f2.set(false);
                }
            });
            confirm.present(Some(r));
        });
    }

    page.add(&gpu_watch_group(ctx));
    page.upcast()
}

/// GPU watchdog: on/off plus the apps you allowed or moved to the iGPU.
fn gpu_watch_group(ctx: &Rc<Ctx>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("GPU watchdog")
        .description("In modes that keep the NVIDIA GPU asleep, Kestrel tells you which app wakes it, so you can allow it or keep it on the integrated GPU.")
        .build();
    let sw = adw::SwitchRow::builder().title("Notify when an app wakes the NVIDIA GPU").build();
    group.add(&sw);
    let filling = Rc::new(Cell::new(true));
    {
        let f = filling.clone();
        sw.connect_active_notify(move |r| {
            if !f.get() {
                patch("gpu_watch", json!(r.is_active()));
            }
        });
    }
    let rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::default();
    let last: Rc<RefCell<(Vec<String>, Vec<String>)>> = Rc::default();
    let g = group.clone();
    ctx.on_data(move |ctx| {
        let Some(s) = ctx.settings.borrow().clone() else { return };
        filling.set(true);
        sw.set_active(s.gpu_watch);
        filling.set(false);
        let now = (s.gpu_allowed.clone(), s.gpu_igpu_apps.clone());
        if *last.borrow() == now {
            return;
        }
        *last.borrow_mut() = now;
        for r in rows.borrow_mut().drain(..) {
            g.remove(&r);
        }
        let entries = s
            .gpu_allowed
            .iter()
            .map(|k| (k.clone(), false))
            .chain(s.gpu_igpu_apps.iter().map(|k| (k.clone(), true)));
        for (key, igpu) in entries {
            let name = kestrel_core::apps::display_name(&key);
            let row = adw::ActionRow::builder()
                .title(&name)
                .subtitle(if igpu { "Kept on the integrated GPU" } else { "Allowed to use the NVIDIA GPU" })
                .build();
            let undo = gtk::Button::builder()
                .icon_name("edit-undo-symbolic")
                .tooltip_text(if igpu { "Let it use the NVIDIA GPU again" } else { "Ask again next time" })
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            undo.connect_clicked(move |_| {
                if igpu {
                    if let Err(e) = kestrel_core::apps::unforce_igpu(&key) {
                        with_ctx(|ctx| ctx.toast(&e.to_string()));
                        return;
                    }
                }
                let key = key.clone();
                with_ctx(|ctx| act(ctx, Some("Removed".into()), move |d| async move { d.gpu_app_decision(&key, "forget").await }));
            });
            row.add_suffix(&undo);
            g.add(&row);
            rows.borrow_mut().push(row);
        }
    });
    group
}
