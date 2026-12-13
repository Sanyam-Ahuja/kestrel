//! Kestrel GUI - fans, power modes, GPU and keyboard lighting for HP OMEN
//! laptops. Talks to the root daemon `kestreld` over D-Bus.

mod client;
mod curve_editor;
mod dashboard;
mod dial;
mod fans_page;
mod lighting_page;
mod profiles;
mod settings_page;
mod widgets;

use adw::prelude::*;
use gtk::{gdk, glib};
use kestrel_core::config::Settings;
use kestrel_core::profile::Profile;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub const APP_ID: &str = "io.github.kestrel";

pub struct ProfileEntry {
    pub p: Profile,
    pub builtin: bool,
    pub edited: bool,
}

type StatusHook = Box<dyn Fn(&Ctx, &Value)>;
type DataHook = Box<dyn Fn(&Ctx)>;

/// Shared UI state. Hooks receive `&Ctx` instead of capturing it, so there
/// are no reference cycles through `Rc<Ctx>`.
pub struct Ctx {
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    pub banner: adw::Banner,
    pub stack: adw::ViewStack,
    pub status: RefCell<Value>,
    pub profiles: RefCell<Vec<ProfileEntry>>,
    pub settings: RefCell<Option<Settings>>,
    status_hooks: RefCell<Vec<(u64, Rc<StatusHook>)>>,
    next_hook: std::cell::Cell<u64>,
    data_hooks: RefCell<Vec<DataHook>>,
}

impl Ctx {
    pub fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(3);
        self.toasts.add_toast(t);
    }

    /// Register a status hook; returns an id for `remove_status`.
    pub fn on_status(&self, f: impl Fn(&Ctx, &Value) + 'static) -> u64 {
        let id = self.next_hook.get() + 1;
        self.next_hook.set(id);
        self.status_hooks.borrow_mut().push((id, Rc::new(Box::new(f))));
        id
    }

    pub fn remove_status(&self, id: u64) {
        self.status_hooks.borrow_mut().retain(|(i, _)| *i != id);
    }

    pub fn on_data(&self, f: impl Fn(&Ctx) + 'static) {
        self.data_hooks.borrow_mut().push(Box::new(f));
    }

    pub fn profile(&self, id: &str) -> Option<Profile> {
        self.profiles.borrow().iter().find(|e| e.p.id == id).map(|e| e.p.clone())
    }

    fn set_status(&self, v: Value) {
        *self.status.borrow_mut() = v;
        let v = self.status.borrow().clone();
        // Snapshot so hooks may add/remove hooks while running.
        let hooks: Vec<Rc<StatusHook>> = self.status_hooks.borrow().iter().map(|(_, h)| h.clone()).collect();
        for h in hooks {
            h(self, &v);
        }
    }

    fn fire_data(&self) {
        for h in self.data_hooks.borrow().iter() {
            h(self);
        }
    }
}

/// Fetch status. Uses a weak reference so a pending call never keeps the UI alive.
pub fn refresh_status(ctx: &Rc<Ctx>) {
    let weak = Rc::downgrade(ctx);
    client::call(
        |d| async move { d.status().await },
        move |r| {
            let Some(ctx) = weak.upgrade() else { return };
            match r.and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())) {
                Ok(v) => {
                    ctx.banner.set_revealed(false);
                    ctx.set_status(v);
                }
                Err(e) => {
                    ctx.banner.set_title(&format!("Can't reach the Kestrel service: {e}"));
                    ctx.banner.set_revealed(true);
                }
            }
        },
    );
}

/// Reload profiles and settings, then notify pages.
pub fn reload(ctx: &Rc<Ctx>) {
    let weak = Rc::downgrade(ctx);
    client::call(
        |d| async move { Ok((d.profiles().await?, d.settings().await?)) },
        move |r: Result<(String, String), String>| {
            let Some(ctx) = weak.upgrade() else { return };
            let Ok((p, s)) = r else { return };
            let list: Vec<Value> = serde_json::from_str(&p).unwrap_or_default();
            let entries: Vec<ProfileEntry> = list
                .into_iter()
                .filter_map(|v| {
                    let builtin = v["builtin"].as_bool().unwrap_or(false);
                    let edited = v["edited"].as_bool().unwrap_or(false);
                    serde_json::from_value::<Profile>(v).ok().map(|p| ProfileEntry { p, builtin, edited })
                })
                .collect();
            *ctx.profiles.borrow_mut() = entries;
            *ctx.settings.borrow_mut() = serde_json::from_str(&s).ok();
            ctx.fire_data();
        },
    );
}

/// Run a mutating call, toast errors, then reload everything.
pub fn act<F, Fut>(ctx: &Rc<Ctx>, ok_msg: Option<String>, f: F)
where
    F: FnOnce(kestrel_core::client::DaemonProxy<'static>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = zbus::Result<()>> + Send + 'static,
{
    let weak = Rc::downgrade(ctx);
    client::call(f, move |r| {
        let Some(ctx) = weak.upgrade() else { return };
        match r {
            Ok(()) => {
                if let Some(m) = ok_msg {
                    ctx.toast(&m);
                }
            }
            Err(e) => ctx.toast(&e),
        }
        reload(&ctx);
        refresh_status(&ctx);
    });
}

const CSS: &str = r#"
.hero-title { font-size: 26pt; font-weight: 800; letter-spacing: -0.5px; }
.big-num { font-size: 30pt; font-weight: 800; font-feature-settings: "tnum"; }
.mid-num { font-size: 15pt; font-weight: 700; font-feature-settings: "tnum"; }
.chip { padding: 3px 10px; border-radius: 99px; background: alpha(currentColor, 0.08); font-weight: 600; font-size: 9pt; }
.chip.accent { background: alpha(@accent_bg_color, 0.18); color: @accent_color; }
.chip.warn { background: alpha(@warning_bg_color, 0.2); color: @warning_color; }
.card-box { padding: 16px 18px; }
.mode-btn { padding: 10px 16px; font-weight: 700; }
.curve-editor { border-radius: 12px; background: alpha(currentColor, 0.03); }
"#;

fn build(app: &adw::Application) {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let stack = adw::ViewStack::new();
    let toasts = adw::ToastOverlay::new();
    let banner = adw::Banner::builder().button_label("Retry").build();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Kestrel")
        .default_width(1060)
        .default_height(760)
        .width_request(360)
        .height_request(400)
        .build();

    let ctx = Rc::new(Ctx {
        window: window.clone(),
        toasts: toasts.clone(),
        banner: banner.clone(),
        stack: stack.clone(),
        status: RefCell::new(Value::Null),
        profiles: RefCell::new(vec![]),
        settings: RefCell::new(None),
        status_hooks: RefCell::new(vec![]),
        next_hook: std::cell::Cell::new(0),
        data_hooks: RefCell::new(vec![]),
    });

    stack.add_titled_with_icon(&dashboard::build(&ctx), Some("dashboard"), "Dashboard", "speedometer-symbolic");
    stack.add_titled_with_icon(&profiles::build(&ctx), Some("profiles"), "Modes", "power-profile-balanced-symbolic");
    stack.add_titled_with_icon(&fans_page::build(&ctx), Some("fans"), "Fans", "weather-windy-symbolic");
    stack.add_titled_with_icon(&lighting_page::build(&ctx), Some("lighting"), "Lighting", "keyboard-brightness-symbolic");
    stack.add_titled_with_icon(&settings_page::build(&ctx), Some("settings"), "Settings", "emblem-system-symbolic");

    let header = adw::HeaderBar::new();
    let switcher = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build();
    header.set_title_widget(Some(&switcher));
    let about = gtk::Button::from_icon_name("help-about-symbolic");
    about.set_tooltip_text(Some("About Kestrel"));
    {
        let w = window.clone();
        about.connect_clicked(move |_| {
            let d = adw::AboutDialog::builder()
                .application_name("Kestrel")
                .application_icon(APP_ID)
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Fans, power modes, GPU and keyboard lighting for HP OMEN laptops on Linux.\nNot affiliated with HP.")
                .license_type(gtk::License::Gpl30)
                .build();
            d.present(Some(&w));
        });
    }
    header.pack_end(&about);

    let bottom = adw::ViewSwitcherBar::builder().stack(&stack).build();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.add_top_bar(&banner);
    tv.add_bottom_bar(&bottom);
    toasts.set_child(Some(&stack));
    tv.set_content(Some(&toasts));
    window.set_content(Some(&tv));

    // Narrow windows: move the switcher to the bottom.
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 640sp").expect("breakpoint"));
    bp.add_setter(&bottom, "reveal", Some(&true.to_value()));
    bp.add_setter(&header, "title-widget", Some(&None::<gtk::Widget>.to_value()));
    window.add_breakpoint(bp);

    {
        let weak = Rc::downgrade(&ctx);
        banner.connect_button_clicked(move |_| {
            if let Some(c) = weak.upgrade() {
                reload(&c);
                refresh_status(&c);
            }
        });
    }

    reload(&ctx);
    refresh_status(&ctx);
    // Live status every second, profile/settings every 10 s (other clients
    // such as GNOME's menu or the CLI may change them).
    let mut n: u32 = 0;
    let weak = Rc::downgrade(&ctx);
    glib::timeout_add_local(Duration::from_secs(1), move || {
        let Some(c) = weak.upgrade() else { return glib::ControlFlow::Break };
        n = n.wrapping_add(1);
        if c.window.is_visible() {
            refresh_status(&c);
            if n % 10 == 0 {
                reload(&c);
            }
        }
        glib::ControlFlow::Continue
    });

    // The window owns the context: dropped when the window closes, so
    // timers (weak refs) stop and nothing outlives the UI.
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
    window.connect_close_request(|_| {
        CTX.with(|c| c.borrow_mut().take());
        glib::Propagation::Proceed
    });
    window.present();
    if let Ok(dir) = std::env::var("KESTREL_SCREENSHOT") {
        screenshot_tour(window.clone(), stack.clone(), dir);
    }
}

/// Debug aid: render each page to `<dir>/<page>.png`, then quit.
fn screenshot_tour(window: adw::ApplicationWindow, stack: adw::ViewStack, dir: String) {
    let pages = ["dashboard", "profiles", "fans", "lighting", "settings", "editor", "editor-fans"];
    let mut i = 0usize;
    glib::timeout_add_local(Duration::from_millis(2500), move || {
        if i > 0 {
            let name = pages[i - 1];
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let (w, h) = (window.width() as f64, window.height() as f64);
            let snap = gtk::Snapshot::new();
            paintable.snapshot(&snap, w, h);
            if let (Some(node), Some(native)) = (snap.to_node(), window.native()) {
                let tex = native.renderer().expect("renderer").render_texture(node, None);
                let _ = tex.save_to_png(format!("{dir}/{name}.png"));
            }
        }
        if i == pages.len() {
            window.close();
            return glib::ControlFlow::Break;
        }
        if pages[i] == "editor-fans" {
            // Scroll the open dialog to the bottom (fan curves).
            if let Some(d) = window.visible_dialog() {
                let mut stackv = vec![d.upcast::<gtk::Widget>()];
                while let Some(w) = stackv.pop() {
                    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
                        let a = sw.vadjustment();
                        a.set_value(a.upper());
                    }
                    let mut c = w.first_child();
                    while let Some(ch) = c {
                        c = ch.next_sibling();
                        stackv.push(ch);
                    }
                }
            }
        } else if pages[i] == "editor" {
            with_ctx(|ctx| {
                if let Some(p) = ctx.profile("balanced") {
                    profiles::open_editor(ctx, p, true, false, false);
                }
            });
        } else {
            stack.set_visible_child_name(pages[i]);
        }
        i += 1;
        glib::ControlFlow::Continue
    });
}

/// Run `f` with the live context (if the window is still open).
pub fn with_ctx(f: impl FnOnce(&Rc<Ctx>)) {
    let ctx = CTX.with(|c| c.borrow().clone());
    if let Some(ctx) = ctx {
        f(&ctx);
    }
}

thread_local! {
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

fn main() -> glib::ExitCode {
    // GTK's default Vulkan renderer opens every GPU, which keeps the NVIDIA
    // dGPU awake; the GL renderer only touches the GPU driving the display.
    if std::env::var_os("GSK_RENDERER").is_none() {
        // SAFETY: first thing in main, before any other thread exists.
        unsafe { std::env::set_var("GSK_RENDERER", "ngl") };
    }
    let mut flags = gtk::gio::ApplicationFlags::empty();
    if std::env::var_os("KESTREL_SCREENSHOT").is_some() {
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE; // debug tour runs beside a normal window
    }
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_activate(|app| {
        if let Some(w) = app.active_window() {
            w.present();
            return;
        }
        build(app);
    });
    app.run()
}
