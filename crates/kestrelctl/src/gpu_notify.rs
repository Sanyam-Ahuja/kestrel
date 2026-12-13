//! Desktop notifications for the GPU watchdog: "<App> woke the NVIDIA GPU"
//! with Allow / Keep on iGPU buttons.

use kestrel_core::apps;
use kestrel_core::client::DaemonProxy;
use std::collections::HashMap;
use zbus::zvariant::Value;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
pub trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;
    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;
    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

/// Notification id → app key, for routing button presses.
#[derive(Default)]
pub struct Pending(HashMap<u32, String>);

impl Pending {
    pub async fn show(&mut self, n: &NotificationsProxy<'_>, key: &str, comm: &str) {
        let name = apps::display_name(key);
        let name = if name.is_empty() { comm.to_string() } else { name };
        let movable = apps::can_force_igpu(key);
        let body = if movable {
            format!("{name} woke the NVIDIA GPU while your mode keeps it asleep. Allow it, or keep {name} on the integrated GPU from its next start.")
        } else {
            format!("{name} ({comm}) woke the NVIDIA GPU while your mode keeps it asleep. It isn't started from an app launcher, so Kestrel can't move it automatically.")
        };
        let mut actions = vec!["allow", "Allow"];
        if movable {
            actions.extend(["igpu", "Keep on iGPU"]);
        }
        let mut hints = HashMap::new();
        hints.insert("desktop-entry", Value::from("io.github.kestrel"));
        hints.insert("urgency", Value::from(1u8));
        match n.notify("Kestrel", 0, "io.github.kestrel", &format!("{name} is using the NVIDIA GPU"), &body, &actions, hints, 0).await {
            Ok(id) => {
                if self.0.len() > 32 {
                    self.0.clear();
                }
                self.0.insert(id, key.to_string());
            }
            Err(e) => eprintln!("agent: notification: {e}"),
        }
    }

    pub async fn action(&mut self, n: &NotificationsProxy<'_>, d: &DaemonProxy<'_>, id: u32, action: &str) {
        let Some(key) = self.0.remove(&id) else { return };
        let name = apps::display_name(&key);
        let (summary, body) = match action {
            "allow" => {
                let _ = d.gpu_app_decision(&key, "allow").await;
                (format!("{name} may use the NVIDIA GPU"), "Kestrel won't ask about it again. Change this in Kestrel → Settings.".to_string())
            }
            "igpu" => match apps::force_igpu(&key) {
                Ok(()) => {
                    let _ = d.gpu_app_decision(&key, "igpu").await;
                    (format!("{name} will use the integrated GPU"), format!("Restart {name} to apply. Undo in Kestrel → Settings."))
                }
                Err(e) => (format!("Couldn't move {name}"), e.to_string()),
            },
            _ => return,
        };
        let _ = n.notify("Kestrel", 0, "io.github.kestrel", &summary, &body, &[], HashMap::new(), 6000).await;
    }

    pub fn closed(&mut self, id: u32) {
        self.0.remove(&id);
    }
}
