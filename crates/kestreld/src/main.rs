//! kestreld - root daemon: profiles, fan curves, keyboard lighting, and a
//! power-profiles-daemon compatible API for the desktop's power menu.

mod control;
mod dbus;
mod gpu_sleep;
mod gpu_watch;
mod notify;
mod state;

use anyhow::{Context, Result};
use dbus::{Daemon, PPD_HADESS_PATH, PPD_UPOWER_PATH, PpdHadess, PpdUpower};
use kestrel_core::config::{CONFIG_PATH, Settings};
use kestrel_core::hw::Hardware;
use kestrel_core::{BUS_NAME, OBJECT_PATH};
use log::{error, info, warn};
use state::{Event, Shared};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().collect();
    let hw = Hardware::probe();

    if args.iter().any(|a| a == "--probe") {
        println!("{}", serde_json::to_string_pretty(&hw.capabilities())?);
        return Ok(());
    }
    let config = args
        .iter()
        .position(|a| a == "--config")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(CONFIG_PATH));
    let ppd = !args.iter().any(|a| a == "--no-ppd");

    let settings = Settings::load(&config).unwrap_or_else(|e| {
        error!("{e:#}; using defaults");
        Settings::default()
    });
    info!("capabilities: {}", serde_json::to_string(&hw.capabilities())?);
    let sh = Shared::new(hw, settings, config);

    // Start in the right profile for the current power source (no delay at boot).
    let initial = {
        let st = sh.lock();
        sh.desired(&st)
    };
    sh.apply_id(&initial, "startup");

    let conn = zbus::connection::Builder::system()?
        .serve_at(OBJECT_PATH, Daemon { sh: sh.clone(), cache: Default::default() })?
        .serve_at(PPD_HADESS_PATH, PpdHadess { sh: sh.clone() })?
        .serve_at(PPD_UPOWER_PATH, PpdUpower { sh: sh.clone() })?
        .build()
        .await
        .context("connecting to the system bus")?;
    conn.request_name(BUS_NAME).await.context("claiming bus name")?;
    if ppd {
        for name in ["net.hadess.PowerProfiles", "org.freedesktop.UPower.PowerProfiles"] {
            if let Err(e) = conn.request_name(name).await {
                warn!("could not claim {name} ({e}); is power-profiles-daemon/tuned-ppd running?");
            }
        }
    }

    // The fan loop is supervised: if it ever ends (it never should), the
    // daemon exits so systemd restarts it and ExecStopPost sets max fans.
    let control = tokio::spawn(control::control_loop(sh.clone()));
    tokio::spawn(control::lighting_loop(sh.clone()));
    tokio::spawn(emit_signals(conn.clone(), sh.clone()));
    tokio::spawn(watch_holders(conn.clone(), sh.clone()));
    tokio::spawn(gpu_watch::run(sh.clone()));

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut failed = false;
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
        r = control => {
            error!("fan control loop ended unexpectedly: {r:?}");
            failed = true;
        }
    }
    // Firmware auto mode is unreliable on 8BCD, so leave the fans at max:
    // safe until the daemon (or anything else) takes over again.
    info!("stopping: fans to max");
    if let Err(e) = sh.lock().hw.set_fans_max() {
        error!("could not set fans to max on exit: {e:#}");
    }
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

/// Release power-profile holds whose owners disconnected (e.g. a game that
/// crashed while holding Performance).
async fn watch_holders(conn: zbus::Connection, sh: Arc<Shared>) {
    use futures_util::StreamExt;
    let Ok(dbus) = zbus::fdo::DBusProxy::new(&conn).await else { return };
    let Ok(mut changes) = dbus.receive_name_owner_changed().await else { return };
    while let Some(sig) = changes.next().await {
        let Ok(a) = sig.args() else { continue };
        if a.new_owner().is_none() {
            let gone = a.name().to_string();
            sh.release(None, Some(&gone));
        }
    }
}

async fn emit_signals(conn: zbus::Connection, sh: Arc<Shared>) {
    let mut rx = sh.events.subscribe();
    loop {
        let ev = match rx.recv().await {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        let (id, refresh_hz, on_ac) = match ev {
            Event::ProfileChanged { id, refresh_hz, on_ac } => (id, refresh_hz, on_ac),
            Event::GpuWake { key, comm, pid } => {
                if let Ok(r) = conn.object_server().interface::<_, Daemon>(OBJECT_PATH).await {
                    let _ = Daemon::gpu_wake(r.signal_emitter(), &key, &comm, pid).await;
                }
                continue;
            }
        };
        let os = conn.object_server();
        if let Ok(r) = os.interface::<_, Daemon>(OBJECT_PATH).await {
            let _ = Daemon::profile_changed(r.signal_emitter(), &id, refresh_hz, on_ac).await;
        }
        if let Ok(r) = os.interface::<_, PpdHadess>(PPD_HADESS_PATH).await {
            let _ = r.get().await.active_profile_changed(r.signal_emitter()).await;
        }
        if let Ok(r) = os.interface::<_, PpdUpower>(PPD_UPOWER_PATH).await {
            let _ = r.get().await.active_profile_changed(r.signal_emitter()).await;
        }
    }
}
