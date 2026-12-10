//! Lighting page: live keyboard preview, effects, per-zone colours, WASD.

use crate::widgets::KeyboardPreview;
use crate::{Ctx, act, with_ctx};
use adw::prelude::*;
use gtk::{gdk, glib};
use kestrel_core::lighting;
use kestrel_core::profile::{Effect, Lighting, Rgb, ZONE_NAMES};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

const EFFECTS: [&str; 6] = ["Static", "Breathing", "Colour cycle", "Wave", "Temperature", "Music / audio"];

fn effect_index(e: &Effect) -> u32 {
    match e {
        Effect::Static { .. } => 0,
        Effect::Breathing { .. } => 1,
        Effect::Cycle { .. } => 2,
        Effect::Wave { .. } => 3,
        Effect::Thermal { .. } => 4,
        Effect::Audio { .. } => 5,
    }
}

fn to_rgba(c: Rgb) -> gdk::RGBA {
    gdk::RGBA::new(c.0[0] as f32 / 255.0, c.0[1] as f32 / 255.0, c.0[2] as f32 / 255.0, 1.0)
}

fn from_rgba(c: &gdk::RGBA) -> Rgb {
    let f = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb([f(c.red()), f(c.green()), f(c.blue())])
}

/// Default parameters when switching to an effect.
fn default_effect(i: u32, cur: &Lighting) -> Effect {
    let base = match &cur.effect {
        Effect::Static { zones } => zones[1],
        Effect::Breathing { color, .. } => *color,
        _ => Rgb([0x71, 0x0f, 0xfa]),
    };
    match i {
        0 => Effect::Static { zones: Lighting::default().effect_zones() },
        1 => Effect::Breathing { color: base, period_ms: 3000, wasd: None },
        2 => Effect::Cycle { period_ms: 6000, wasd: None },
        3 => Effect::Wave { period_ms: 4000, wasd: None },
        4 => Effect::Thermal { cool: Rgb([0, 160, 255]), hot: Rgb([255, 16, 0]), cool_c: 45, hot_c: 85 },
        _ => Effect::Audio { low: Rgb([16, 32, 255]), high: Rgb([255, 32, 96]), wasd: None },
    }
}

trait Zones {
    fn effect_zones(&self) -> [Rgb; 4];
}
impl Zones for Lighting {
    fn effect_zones(&self) -> [Rgb; 4] {
        match &self.effect {
            Effect::Static { zones } => *zones,
            _ => [Rgb([0x0f, 0x84, 0xfa]), Rgb([0x71, 0x0f, 0xfa]), Rgb([0xf9, 0x35, 0x0f]), Rgb([0xfa, 0xac, 0x0f])],
        }
    }
}

struct Page {
    work: RefCell<Lighting>,
    /// Suppress feedback while widgets are being filled from data.
    filling: Cell<bool>,
    /// Debounce: generation of the latest edit.
    generation: Cell<u64>,
    params: adw::PreferencesGroup,
    param_rows: RefCell<Vec<gtk::Widget>>,
    on: adw::SwitchRow,
    brightness: adw::SpinRow,
    effect: adw::ComboRow,
    loaded: Cell<bool>,
}

impl Page {
    /// Send the working copy to the daemon ~150 ms after the last change.
    fn changed(self: &Rc<Self>) {
        if self.filling.get() {
            return;
        }
        let g = self.generation.get() + 1;
        self.generation.set(g);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(150), move || {
            let Some(me) = weak.upgrade() else { return };
            if me.generation.get() != g {
                return;
            }
            let Ok(json) = serde_json::to_string(&*me.work.borrow()) else { return };
            with_ctx(|ctx| act(ctx, None, move |d| async move { d.set_lighting(&json).await }));
        });
    }

    fn color_row(self: &Rc<Self>, title: &str, c: Rgb, set: impl Fn(&mut Effect, Rgb) + 'static) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title(title).build();
        let btn = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::builder().with_alpha(false).build()));
        btn.set_rgba(&to_rgba(c));
        btn.set_valign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        btn.connect_rgba_notify(move |b| {
            let Some(me) = weak.upgrade() else { return };
            set(&mut me.work.borrow_mut().effect, from_rgba(&b.rgba()));
            me.changed();
        });
        row.add_suffix(&btn);
        row.set_activatable_widget(Some(&btn));
        row
    }

    fn speed_row(self: &Rc<Self>, period: u32, set: impl Fn(&mut Effect, u32) + 'static) -> adw::SpinRow {
        let r = adw::SpinRow::with_range(0.5, 20.0, 0.5);
        r.set_title("Cycle length (seconds)");
        r.set_digits(1);
        r.set_value(period as f64 / 1000.0);
        let weak = Rc::downgrade(self);
        r.connect_value_notify(move |r| {
            let Some(me) = weak.upgrade() else { return };
            set(&mut me.work.borrow_mut().effect, (r.value() * 1000.0) as u32);
            me.changed();
        });
        r
    }

    /// Optional separate WASD colour.
    fn wasd_row(self: &Rc<Self>, wasd: Option<Rgb>, set: impl Fn(&mut Effect, Option<Rgb>) + 'static + Clone) -> adw::ExpanderRow {
        let ex = adw::ExpanderRow::builder()
            .title("Separate WASD colour")
            .subtitle("Hold WASD at its own colour while the rest animates")
            .show_enable_switch(true)
            .enable_expansion(wasd.is_some())
            .build();
        let current = Rc::new(Cell::new(wasd.unwrap_or(Rgb([255, 255, 255]))));
        let s2 = set.clone();
        let cur2 = current.clone();
        let row = self.color_row("WASD", current.get(), move |e, c| {
            cur2.set(c);
            s2(e, Some(c));
        });
        ex.add_row(&row);
        let weak = Rc::downgrade(self);
        ex.connect_enable_expansion_notify(move |ex| {
            let Some(me) = weak.upgrade() else { return };
            set(&mut me.work.borrow_mut().effect, ex.enables_expansion().then(|| current.get()));
            me.changed();
        });
        ex
    }

    /// Rebuild the effect-specific rows.
    fn build_params(self: &Rc<Self>) {
        for w in self.param_rows.borrow_mut().drain(..) {
            self.params.remove(&w);
        }
        let effect = self.work.borrow().effect.clone();
        let mut rows: Vec<gtk::Widget> = vec![];
        match effect {
            Effect::Static { zones } => {
                self.params.set_description(Some("One colour per zone. WASD has its own zone."));
                let labels = ["Right side", "Middle", "Left side", "WASD keys"];
                for i in [2usize, 1, 0, 3] {
                    let r = self.color_row(labels[i], zones[i], move |e, c| {
                        if let Effect::Static { zones } = e {
                            zones[i] = c;
                        }
                    });
                    rows.push(r.upcast());
                }
                let _ = ZONE_NAMES;
            }
            Effect::Breathing { color, period_ms, wasd } => {
                self.params.set_description(Some("The whole keyboard slowly pulses."));
                rows.push(self.color_row("Colour", color, |e, c| if let Effect::Breathing { color, .. } = e { *color = c }).upcast());
                rows.push(self.speed_row(period_ms, |e, v| if let Effect::Breathing { period_ms, .. } = e { *period_ms = v }).upcast());
                rows.push(self.wasd_row(wasd, |e, v| if let Effect::Breathing { wasd, .. } = e { *wasd = v }).upcast());
            }
            Effect::Cycle { period_ms, wasd } => {
                self.params.set_description(Some("All zones move through the rainbow together."));
                rows.push(self.speed_row(period_ms, |e, v| if let Effect::Cycle { period_ms, .. } = e { *period_ms = v }).upcast());
                rows.push(self.wasd_row(wasd, |e, v| if let Effect::Cycle { wasd, .. } = e { *wasd = v }).upcast());
            }
            Effect::Wave { period_ms, wasd } => {
                self.params.set_description(Some("A rainbow sweeps from left to right."));
                rows.push(self.speed_row(period_ms, |e, v| if let Effect::Wave { period_ms, .. } = e { *period_ms = v }).upcast());
                rows.push(self.wasd_row(wasd, |e, v| if let Effect::Wave { wasd, .. } = e { *wasd = v }).upcast());
            }
            Effect::Thermal { cool, hot, cool_c, hot_c } => {
                self.params.set_description(Some("Colour follows the hottest chip, so you can see heat at a glance."));
                rows.push(self.color_row("Cool colour", cool, |e, c| if let Effect::Thermal { cool, .. } = e { *cool = c }).upcast());
                rows.push(self.color_row("Hot colour", hot, |e, c| if let Effect::Thermal { hot, .. } = e { *hot = c }).upcast());
                for (title, v, is_hot) in [("Cool at (°C)", cool_c, false), ("Hot at (°C)", hot_c, true)] {
                    let r = adw::SpinRow::with_range(30.0, 100.0, 1.0);
                    r.set_title(title);
                    r.set_value(v as f64);
                    let weak = Rc::downgrade(self);
                    r.connect_value_notify(move |r| {
                        let Some(me) = weak.upgrade() else { return };
                        let mut w = me.work.borrow_mut();
                        if let Effect::Thermal { ref mut cool_c, ref mut hot_c, .. } = w.effect {
                            let v = r.value() as u8;
                            if is_hot { *hot_c = v } else { *cool_c = v }
                        }
                        drop(w);
                        me.changed();
                    });
                    rows.push(r.upcast());
                }
            }
            Effect::Audio { low, high, wasd } => {
                self.params.set_description(Some(
                    "Reacts to whatever is playing. Needs the Kestrel agent, which starts with your session.",
                ));
                rows.push(self.color_row("Quiet colour", low, |e, c| if let Effect::Audio { low, .. } = e { *low = c }).upcast());
                rows.push(self.color_row("Loud colour", high, |e, c| if let Effect::Audio { high, .. } = e { *high = c }).upcast());
                rows.push(self.wasd_row(wasd, |e, v| if let Effect::Audio { wasd, .. } = e { *wasd = v }).upcast());
            }
        }
        for r in &rows {
            self.params.add(r);
        }
        *self.param_rows.borrow_mut() = rows;
    }

    fn fill(self: &Rc<Self>, l: Lighting) {
        self.filling.set(true);
        *self.work.borrow_mut() = l.clone();
        self.on.set_active(l.on);
        self.brightness.set_value(l.brightness as f64);
        self.effect.set_selected(effect_index(&l.effect));
        self.build_params();
        self.filling.set(false);
    }
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Widget {
    let preview = KeyboardPreview::new();
    let preview_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    preview_box.add_css_class("card");
    preview_box.set_margin_top(24);
    preview_box.set_margin_start(12);
    preview_box.set_margin_end(12);
    preview_box.append(&preview.area);

    let pref = adw::PreferencesPage::new();
    let main = adw::PreferencesGroup::builder().title("Keyboard").build();
    let on = adw::SwitchRow::builder().title("Backlight").active(true).build();
    let brightness = adw::SpinRow::with_range(5.0, 100.0, 5.0);
    brightness.set_title("Brightness (%)");
    let effect = adw::ComboRow::builder().title("Effect").model(&gtk::StringList::new(&EFFECTS)).build();
    main.add(&on);
    main.add(&brightness);
    main.add(&effect);
    let params = adw::PreferencesGroup::builder().title("Effect settings").build();
    pref.add(&main);
    pref.add(&params);

    let page = Rc::new(Page {
        work: RefCell::new(Lighting::default()),
        filling: Cell::new(true),
        generation: Cell::new(0),
        params,
        param_rows: RefCell::new(vec![]),
        on: on.clone(),
        brightness: brightness.clone(),
        effect: effect.clone(),
        loaded: Cell::new(false),
    });

    {
        let w = Rc::downgrade(&page);
        on.connect_active_notify(move |r| {
            let Some(p) = w.upgrade() else { return };
            p.work.borrow_mut().on = r.is_active();
            p.changed();
        });
    }
    {
        let w = Rc::downgrade(&page);
        brightness.connect_value_notify(move |r| {
            let Some(p) = w.upgrade() else { return };
            p.work.borrow_mut().brightness = r.value() as u8;
            p.changed();
        });
    }
    {
        let w = Rc::downgrade(&page);
        effect.connect_selected_notify(move |r| {
            let Some(p) = w.upgrade() else { return };
            if p.filling.get() {
                return;
            }
            let cur = p.work.borrow().clone();
            if effect_index(&cur.effect) != r.selected() {
                p.work.borrow_mut().effect = default_effect(r.selected(), &cur);
                p.build_params();
                p.changed();
            }
        });
    }

    // Load once from settings; later edits are ours (others rarely change it).
    {
        let w = Rc::downgrade(&page);
        ctx.on_data(move |ctx| {
            let Some(p) = w.upgrade() else { return };
            if p.loaded.get() {
                return;
            }
            if let Some(s) = ctx.settings.borrow().as_ref() {
                p.loaded.set(true);
                p.fill(s.lighting.clone());
            }
        });
    }

    // Animate the preview (only while this page is showing).
    {
        let w = Rc::downgrade(&page);
        let start = Instant::now();
        let stack = ctx.stack.clone();
        let preview = preview.clone();
        glib::timeout_add_local(Duration::from_millis(lighting::FRAME_MS), move || {
            let Some(p) = w.upgrade() else { return glib::ControlFlow::Break };
            if stack.visible_child_name().as_deref() != Some("lighting") || !preview.area.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            let l = p.work.borrow().clone();
            let t = start.elapsed().as_millis() as u64;
            let hot = with_hot();
            // Simulated beat for the audio preview.
            let level = ((t as f32 / 1000.0 * 2.2 * std::f32::consts::PI).sin().max(0.0)).powi(3);
            preview.set(lighting::render(&l, t, hot, level), l.on);
            glib::ControlFlow::Continue
        });
    }

    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.append(&preview_box);
    b.append(&pref);
    pref.set_vexpand(true);
    let clamp = adw::Clamp::builder().maximum_size(900).child(&b).build();
    let root = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    // The page state lives exactly as long as the page widget (every other
    // closure holds only a weak reference, so there is no cycle).
    root.connect_destroy(move |_| {
        let _keep = &page;
    });
    root.upcast()
}

fn with_hot() -> f32 {
    let mut hot = 45.0;
    with_ctx(|ctx| {
        let s = ctx.status.borrow();
        let c = s["cpu_c"].as_f64().unwrap_or(45.0);
        let g = s["gpu"]["temp_c"].as_f64().unwrap_or(0.0);
        hot = c.max(g) as f32;
    });
    hot
}
