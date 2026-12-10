//! Modes page: list of profiles and the full profile editor.

use crate::curve_editor::CurveEditor;
use crate::{Ctx, act, with_ctx};
use adw::prelude::*;
use kestrel_core::curve::FanCurve;
use kestrel_core::profile::{Dgpu, Epp, FanMode, Platform, PowerLimit, Profile, Source};
use std::cell::RefCell;
use std::rc::Rc;

const PLATFORMS: [(Platform, &str); 3] =
    [(Platform::LowPower, "Low power"), (Platform::Balanced, "Balanced"), (Platform::Performance, "Performance")];
const EPPS: [(Epp, &str); 4] = [
    (Epp::Performance, "Maximum performance"),
    (Epp::BalancePerformance, "Balanced, favour speed"),
    (Epp::BalancePower, "Balanced, favour efficiency"),
    (Epp::Power, "Maximum efficiency"),
];
const SOURCES: [(Source, &str); 3] = [(Source::Ac, "AC power"), (Source::Battery, "Battery"), (Source::Any, "Either")];
const REFRESH: [(Option<u32>, &str); 3] = [(None, "Don't change"), (Some(60), "60 Hz"), (Some(165), "165 Hz")];

fn combo(title: &str, subtitle: &str, items: &[&str], selected: usize) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(items))
        .selected(selected as u32)
        .build();
    if !subtitle.is_empty() {
        row.set_subtitle(subtitle);
    }
    row
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Widget {
    let page = adw::PreferencesPage::new();
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.set_vexpand(true);

    // Rebuild the list when data or the active profile changes.
    let groups: Rc<RefCell<Vec<adw::PreferencesGroup>>> = Rc::default();
    let last_active: Rc<RefCell<String>> = Rc::default();
    let rebuild = {
        let page = page.clone();
        let groups = groups.clone();
        Rc::new(move |ctx: &Ctx| {
            for g in groups.borrow_mut().drain(..) {
                page.remove(&g);
            }
            let active = ctx.status.borrow()["active"].as_str().unwrap_or("").to_string();
            let sections = [
                ("On AC power", "Used while plugged in.", Source::Ac),
                ("On battery", "Used after the battery delay, or chosen by hand.", Source::Battery),
                ("Custom", "Modes you made.", Source::Any),
            ];
            for (i, (title, desc, src)) in sections.iter().enumerate() {
                let g = adw::PreferencesGroup::builder().title(*title).description(*desc).build();
                if i == 0 {
                    let new_btn = gtk::Button::builder().label("New mode").css_classes(["suggested-action"]).valign(gtk::Align::Center).build();
                    new_btn.connect_clicked(|_| with_ctx(|ctx| new_profile(ctx)));
                    g.set_header_suffix(Some(&new_btn));
                }
                let mut any = false;
                for e in ctx.profiles.borrow().iter() {
                    let section = if e.builtin { e.p.source } else { Source::Any };
                    if section != *src {
                        continue;
                    }
                    any = true;
                    let row = adw::ActionRow::builder().title(&e.p.name).subtitle(&e.p.description).build();
                    if e.edited && e.builtin {
                        row.set_title(&format!("{} · edited", e.p.name));
                    }
                    if e.p.id == active {
                        let chip = gtk::Label::builder().label("Active").css_classes(["chip", "accent"]).valign(gtk::Align::Center).build();
                        row.add_suffix(&chip);
                    } else {
                        let use_btn = gtk::Button::builder().label("Use").valign(gtk::Align::Center).css_classes(["flat"]).build();
                        let id = e.p.id.clone();
                        use_btn.connect_clicked(move |_| {
                            let id = id.clone();
                            with_ctx(|ctx| act(ctx, None, move |d| async move { d.set_profile(&id).await }));
                        });
                        row.add_suffix(&use_btn);
                    }
                    let edit = gtk::Button::builder().icon_name("document-edit-symbolic").valign(gtk::Align::Center).tooltip_text("Edit").css_classes(["flat"]).build();
                    let p = e.p.clone();
                    let (builtin, edited) = (e.builtin, e.edited);
                    edit.connect_clicked(move |_| {
                        let p = p.clone();
                        with_ctx(|ctx| open_editor(ctx, p, builtin, edited, false));
                    });
                    row.add_suffix(&edit);
                    let dup = gtk::Button::builder().icon_name("edit-copy-symbolic").valign(gtk::Align::Center).tooltip_text("Duplicate as a custom mode").css_classes(["flat"]).build();
                    let p = e.p.clone();
                    dup.connect_clicked(move |_| {
                        let p = p.clone();
                        with_ctx(|ctx| {
                            let copy = as_new(ctx, &p, &format!("{} copy", p.name));
                            open_editor(ctx, copy, false, false, true);
                        });
                    });
                    row.add_suffix(&dup);
                    g.add(&row);
                }
                if *src == Source::Any && !any {
                    let row = adw::ActionRow::builder()
                        .title("No custom modes yet")
                        .subtitle("Duplicate a mode or press “New mode” to make your own.")
                        .build();
                    g.add(&row);
                }
                page.add(&g);
                groups.borrow_mut().push(g);
            }
        })
    };
    {
        let r = rebuild.clone();
        ctx.on_data(move |ctx| r(ctx));
    }
    {
        let r = rebuild.clone();
        let la = last_active.clone();
        let _ = ctx.on_status(move |ctx, s| {
            let a = s["active"].as_str().unwrap_or("").to_string();
            if *la.borrow() != a {
                *la.borrow_mut() = a;
                r(ctx);
            }
        });
    }
    holder.append(&page);
    holder.upcast()
}

fn slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "mode".into() } else { s }
}

/// A copy of `base` with a fresh, unique id.
fn as_new(ctx: &Ctx, base: &Profile, name: &str) -> Profile {
    let mut p = base.clone();
    p.name = name.to_string();
    let root = format!("custom-{}", slug(name));
    let mut id = root.clone();
    let mut n = 2;
    while ctx.profile(&id).is_some() {
        id = format!("{root}-{n}");
        n += 1;
    }
    p.id = id;
    p.source = Source::Any;
    p
}

fn new_profile(ctx: &Rc<Ctx>) {
    let active = ctx.status.borrow()["active"].as_str().unwrap_or("balanced").to_string();
    let base = ctx.profile(&active).or_else(|| ctx.profile("balanced"));
    if let Some(base) = base {
        let p = as_new(ctx, &base, "My mode");
        open_editor(ctx, p, false, false, true);
    }
}

fn curve_tab(stack: &adw::ViewStack, name: &str, title: &str, help: &str, curve: FanCurve, color: (f64, f64, f64)) -> CurveEditor {
    let ed = CurveEditor::new(curve, color);
    let b = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let l = gtk::Label::builder().label(help).xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
    b.append(&l);
    b.append(&ed.area);
    stack.add_titled(&b, Some(name), title);
    ed
}

pub fn open_editor(ctx: &Rc<Ctx>, p: Profile, builtin: bool, edited: bool, is_new: bool) {
    let work = Rc::new(RefCell::new(p.clone()));
    let caps = ctx.status.borrow()["capabilities"].clone();
    let cpu_max = caps["cpu_max_mhz"].as_f64().unwrap_or(5200.0);

    let page = adw::PreferencesPage::new();

    // --- General ---------------------------------------------------------
    let general = adw::PreferencesGroup::builder().title("General").build();
    let name = adw::EntryRow::builder().title("Name").text(&p.name).build();
    let desc = adw::EntryRow::builder().title("Description").text(&p.description).build();
    general.add(&name);
    general.add(&desc);
    let source = combo(
        "Meant for",
        "Groups the mode; any mode can be used on either power source.",
        &SOURCES.map(|s| s.1),
        SOURCES.iter().position(|s| s.0 == p.source).unwrap_or(2),
    );
    general.add(&source);
    page.add(&general);

    // --- CPU -------------------------------------------------------------
    let cpu = adw::PreferencesGroup::builder().title("Processor").build();
    let platform = combo(
        "Firmware profile",
        "Performance also unlocks the GPU's full 120 W Dynamic Boost.",
        &PLATFORMS.map(|x| x.1),
        PLATFORMS.iter().position(|x| x.0 == p.platform).unwrap_or(1),
    );
    let boost = adw::SwitchRow::builder().title("Boost").subtitle("Lets cores run above base clock. Off = cooler and quieter.").active(p.cpu.boost).build();
    let epp = combo("Energy preference", "How eagerly the CPU ramps up.", &EPPS.map(|x| x.1), EPPS.iter().position(|x| x.0 == p.cpu.epp).unwrap_or(1));
    let min = adw::SpinRow::with_range(0.0, cpu_max, 100.0);
    min.set_title("Minimum frequency (MHz)");
    min.set_subtitle("0 = let it idle as low as possible");
    min.set_value(p.cpu.min_mhz.unwrap_or(0) as f64);
    let max = adw::SpinRow::with_range(0.0, cpu_max, 100.0);
    max.set_title("Maximum frequency (MHz)");
    max.set_subtitle("0 = no cap");
    max.set_value(p.cpu.max_mhz.unwrap_or(0) as f64);
    for w in [platform.upcast_ref::<gtk::Widget>(), boost.upcast_ref(), epp.upcast_ref(), min.upcast_ref(), max.upcast_ref()] {
        cpu.add(w);
    }
    page.add(&cpu);

    // --- Power limits ------------------------------------------------------
    let pl_group = adw::PreferencesGroup::builder()
        .title("CPU power limits")
        .description("Set through HP's firmware. Temperature limits are never changed.")
        .build();
    let pl_rows = |title: &str, sub: &str, v: Option<PowerLimit>, def: (u8, u8)| {
        let ex = adw::ExpanderRow::builder().title(title).subtitle(sub).show_enable_switch(true).enable_expansion(v.is_some()).build();
        let (a, b) = v.map(|l| (l.pl1_w, l.pl2_w)).unwrap_or(def);
        let pl1 = adw::SpinRow::with_range(5.0, 90.0, 1.0);
        pl1.set_title("Sustained (PL1, W)");
        pl1.set_value(a as f64);
        let pl2 = adw::SpinRow::with_range(5.0, 90.0, 1.0);
        pl2.set_title("Burst (PL2, W)");
        pl2.set_value(b as f64);
        ex.add_row(&pl1);
        ex.add_row(&pl2);
        (ex, pl1, pl2)
    };
    let (pl_ac, ac1, ac2) = pl_rows("Custom limits on AC", "Off = firmware default", p.cpu.pl_ac, (54, 65));
    let (pl_bat, bat1, bat2) = pl_rows(
        "Custom limits on battery",
        "Firmware default is 25 W. Higher drains the battery much faster.",
        p.cpu.pl_battery,
        (45, 54),
    );
    pl_group.add(&pl_ac);
    pl_group.add(&pl_bat);
    if caps["power_limits"].as_bool() == Some(true) {
        page.add(&pl_group);
    }

    // --- Graphics & display ----------------------------------------------
    let gfx = adw::PreferencesGroup::builder().title("Graphics and display").build();
    let dgpu = combo(
        "NVIDIA GPU",
        "Keep asleep: Kestrel never wakes it, so it powers off when nothing uses it.",
        &["Available", "Keep asleep"],
        if p.dgpu == Dgpu::Sleep { 1 } else { 0 },
    );
    let mut refresh_items: Vec<(Option<u32>, String)> = REFRESH.iter().map(|(v, l)| (*v, l.to_string())).collect();
    if let Some(hz) = p.refresh_hz {
        if !refresh_items.iter().any(|(v, _)| *v == Some(hz)) {
            refresh_items.push((Some(hz), format!("{hz} Hz")));
        }
    }
    let labels: Vec<&str> = refresh_items.iter().map(|(_, l)| l.as_str()).collect();
    let refresh = combo("Screen refresh rate", "Lower saves power on battery.", &labels, refresh_items.iter().position(|(v, _)| *v == p.refresh_hz).unwrap_or(0));
    gfx.add(&dgpu);
    gfx.add(&refresh);
    page.add(&gfx);

    // --- Fans --------------------------------------------------------------
    let fans = adw::PreferencesGroup::builder()
        .title("Fans")
        .description("Each fan follows its chip, and the assist curves let the hotter chip pull the other fan up too, since the heatpipes are shared. Above the emergency limits both fans always run at 100 %.")
        .build();
    let fan_mode = combo("Fan control", "", &["Temperature curves", "Always full speed"], if p.fans.mode == FanMode::Max { 1 } else { 0 });
    fans.add(&fan_mode);
    let tabs = adw::ViewStack::new();
    let ed_cpu = curve_tab(&tabs, "cpu", "CPU fan", "CPU temperature → CPU fan.", p.fans.cpu.clone(), (1.0, 0.42, 0.24));
    let ed_gpu = curve_tab(&tabs, "gpu", "GPU fan", "GPU temperature → GPU fan.", p.fans.gpu.clone(), (0.46, 0.85, 0.36));
    let ed_ca = curve_tab(&tabs, "cassist", "CPU → GPU fan", "When the CPU is hot, the GPU fan runs at least this fast.", p.fans.cpu_assist.clone(), (0.95, 0.65, 0.2));
    let ed_ga = curve_tab(&tabs, "gassist", "GPU → CPU fan", "When the GPU is hot, the CPU fan runs at least this fast.", p.fans.gpu_assist.clone(), (0.2, 0.75, 0.7));
    let switcher = adw::InlineViewSwitcher::builder().stack(&tabs).build();
    let fan_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    fan_box.set_margin_top(12);
    fan_box.append(&switcher);
    fan_box.append(&tabs);
    fans.add(&fan_box);
    let hint = gtk::Label::builder()
        .label("Drag points to move them · click to add · right-click to remove. The dashed line is the live temperature.")
        .wrap(true)
        .xalign(0.0)
        .css_classes(["caption", "dim-label"])
        .margin_top(6)
        .build();
    fans.add(&hint);
    page.add(&fans);

    // --- Danger zone -------------------------------------------------------
    let reset_group = adw::PreferencesGroup::new();
    let id = p.id.clone();
    if builtin && edited {
        let b = gtk::Button::builder().label("Reset to defaults").css_classes(["pill"]).halign(gtk::Align::Center).build();
        reset_group.add(&b);
        let id = id.clone();
        b.connect_clicked(move |b| {
            let id = id.clone();
            with_ctx(|ctx| act(ctx, Some("Mode reset to defaults".into()), move |d| async move { d.delete_profile(&id).await }));
            if let Some(d) = b.ancestor(adw::Dialog::static_type()).and_downcast::<adw::Dialog>() {
                d.close();
            }
        });
        page.add(&reset_group);
    } else if !builtin && !is_new {
        let b = gtk::Button::builder().label("Delete mode").css_classes(["pill", "destructive-action"]).halign(gtk::Align::Center).build();
        reset_group.add(&b);
        let id = id.clone();
        b.connect_clicked(move |b| {
            let dlg = b.ancestor(adw::Dialog::static_type()).and_downcast::<adw::Dialog>();
            let confirm = adw::AlertDialog::new(Some("Delete this mode?"), Some("This can't be undone."));
            confirm.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
            confirm.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            let id = id.clone();
            confirm.connect_response(None, move |_, r| {
                if r == "delete" {
                    let id = id.clone();
                    with_ctx(|ctx| act(ctx, Some("Mode deleted".into()), move |d| async move { d.delete_profile(&id).await }));
                    if let Some(d) = &dlg {
                        d.close();
                    }
                }
            });
            confirm.present(Some(b));
        });
        page.add(&reset_group);
    }

    // --- Dialog chrome -----------------------------------------------------
    let header = adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build();
    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::builder().label(if is_new { "Create" } else { "Save" }).css_classes(["suggested-action"]).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&page));
    let title = if is_new { "New mode".to_string() } else { format!("Edit {}", p.name) };
    let dialog = adw::Dialog::builder().title(&title).content_width(760).content_height(860).child(&tv).build();

    {
        let d = dialog.clone();
        cancel.connect_clicked(move |_| {
            d.close();
        });
    }

    // Live temperature markers on the curves (hook removed when closed).
    let hook = {
        let (c, g, ca, ga) = (ed_cpu.clone(), ed_gpu.clone(), ed_ca.clone(), ed_ga.clone());
        ctx.on_status(move |_, s| {
            let cpu_t = s["cpu_c"].as_f64().map(|v| v as f32);
            let gpu_t = s["gpu"]["temp_c"].as_f64().map(|v| v as f32);
            c.set_live(cpu_t);
            ca.set_live(cpu_t);
            g.set_live(gpu_t);
            ga.set_live(gpu_t);
        })
    };
    dialog.connect_closed(move |_| with_ctx(|ctx| ctx.remove_status(hook)));

    {
        let d = dialog.clone();
        save.connect_clicked(move |_| {
            let mut p = work.borrow().clone();
            p.name = name.text().trim().to_string();
            p.description = desc.text().trim().to_string();
            if p.name.is_empty() {
                with_ctx(|ctx| ctx.toast("Give the mode a name"));
                return;
            }
            p.source = SOURCES[(source.selected() as usize).min(2)].0;
            p.platform = PLATFORMS[(platform.selected() as usize).min(2)].0;
            p.cpu.boost = boost.is_active();
            p.cpu.epp = EPPS[(epp.selected() as usize).min(3)].0;
            p.cpu.min_mhz = Some(min.value() as u32).filter(|v| *v > 0);
            p.cpu.max_mhz = Some(max.value() as u32).filter(|v| *v > 0);
            let pl = |on: bool, a: &adw::SpinRow, b: &adw::SpinRow| {
                on.then(|| PowerLimit { pl1_w: a.value() as u8, pl2_w: (b.value() as u8).max(a.value() as u8) })
            };
            p.cpu.pl_ac = pl(pl_ac.enables_expansion(), &ac1, &ac2);
            p.cpu.pl_battery = pl(pl_bat.enables_expansion(), &bat1, &bat2);
            p.dgpu = if dgpu.selected() == 1 { Dgpu::Sleep } else { Dgpu::On };
            p.refresh_hz = refresh_items.get(refresh.selected() as usize).and_then(|(v, _)| *v);
            p.fans.mode = if fan_mode.selected() == 1 { FanMode::Max } else { FanMode::Curve };
            p.fans.cpu = ed_cpu.curve();
            p.fans.gpu = ed_gpu.curve();
            p.fans.cpu_assist = ed_ca.curve();
            p.fans.gpu_assist = ed_ga.curve();
            if let Err(e) = p.validate() {
                with_ctx(|ctx| ctx.toast(&e));
                return;
            }
            let json = match serde_json::to_string(&p) {
                Ok(j) => j,
                Err(e) => {
                    with_ctx(|ctx| ctx.toast(&e.to_string()));
                    return;
                }
            };
            let msg = format!("Saved “{}”", p.name);
            with_ctx(|ctx| act(ctx, Some(msg), move |d| async move { d.save_profile(&json).await }));
            d.close();
        });
    }
    dialog.present(Some(&ctx.window));
}
