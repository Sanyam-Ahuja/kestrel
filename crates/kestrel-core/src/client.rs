//! D-Bus client proxy for kestreld (used by the CLI, agent and GUI).

#[zbus::proxy(
    interface = "io.github.kestrel.Daemon",
    default_service = "io.github.kestrel.Daemon",
    default_path = "/io/github/kestrel/Daemon"
)]
pub trait Daemon {
    fn status(&self) -> zbus::Result<String>;
    fn profiles(&self) -> zbus::Result<String>;
    fn settings(&self) -> zbus::Result<String>;
    fn set_profile(&self, id: &str) -> zbus::Result<()>;
    fn save_profile(&self, json: &str) -> zbus::Result<()>;
    fn delete_profile(&self, id: &str) -> zbus::Result<()>;
    fn update_settings(&self, json: &str) -> zbus::Result<()>;
    fn set_lighting(&self, json: &str) -> zbus::Result<()>;
    fn stream_zones(&self, zones: &[&str]) -> zbus::Result<()>;
    fn set_audio_level(&self, level: f64) -> zbus::Result<()>;
    fn set_gpu_mux(&self, value: &str) -> zbus::Result<String>;
    fn set_hdmi(&self, allow: bool) -> zbus::Result<String>;
    fn set_manual_fans(&self, enabled: bool, cpu: f64, gpu: f64) -> zbus::Result<()>;
    fn gpu_app_decision(&self, key: &str, decision: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    fn gpu_wake(&self, key: String, comm: String, pid: i32) -> zbus::Result<()>;
    #[zbus(signal)]
    fn profile_changed(&self, id: String, refresh_hz: u32, on_ac: bool) -> zbus::Result<()>;
}
