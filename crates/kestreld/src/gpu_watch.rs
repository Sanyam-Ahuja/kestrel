//! GPU watchdog: report which app wakes the NVIDIA dGPU.
//!
//! Primary detector: the kernel's runtime-PM tracepoint `rpm:rpm_resume`,
//! filtered to the dGPU. It fires on every power-up and records the task
//! that caused it, whatever the route (driver open, DRM render node, PCI
//! config read). It costs nothing until the GPU actually wakes.
//!
//! Fallback (kernels without tracefs): fanotify on
//!   * /dev/nvidia*  - opened by anything that loads the NVIDIA driver
//!     (GL/EGL/Vulkan/CUDA/NVML);
//!   * the dGPU's PCI config files (/sys/bus/pci/devices/<addr>/config,
//!     /proc/bus/pci/<bus>/<dev.fn>) - reading these powers a sleeping GPU
//!     up too; Chromium/Electron apps do it at start-up to identify GPUs.
//! Each open by a regular (non-root) process becomes a `GpuWake` event,
//! deduplicated per app. The session agent turns it into a notification.

use crate::state::{Event, Shared};
use kestrel_core::profile::Dgpu;
use log::{info, warn};
use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Don't report the same app again within this window.
const REPEAT_AFTER: Duration = Duration::from_secs(20 * 60);

fn watched_paths(dgpu_pci: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/dev")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("nvidia")))
                .collect()
        })
        .unwrap_or_default();
    v.push(dgpu_pci.join("config"));
    // /proc/bus/pci/01/00.0 for 0000:01:00.0
    if let Some(addr) = dgpu_pci.file_name().map(|f| f.to_string_lossy().into_owned()) {
        let parts: Vec<&str> = addr.split(':').collect();
        if parts.len() == 3 {
            v.push(PathBuf::from(format!("/proc/bus/pci/{}/{}", parts[1], parts[2])));
        }
    }
    v.retain(|p| p.exists());
    v
}

const TRACE_INSTANCE: &str = "/sys/kernel/tracing/instances/kestrel";

/// Arm `rpm_resume` for the dGPU in a private tracefs instance.
fn trace_setup(addr: &str) -> std::io::Result<()> {
    let t = Path::new(TRACE_INSTANCE);
    if !t.exists() {
        std::fs::create_dir(t)?;
    }
    let ev = t.join("events/rpm/rpm_resume");
    std::fs::write(ev.join("filter"), format!("name == \"{addr}\""))?;
    std::fs::write(ev.join("enable"), "1")?;
    std::fs::write(t.join("trace"), "")?;
    Ok(())
}

/// Parse "  comm-PID  [cpu] flags ts: rpm_resume: ..." → (pid, comm).
fn parse_trace_line(line: &str) -> Option<(i32, String)> {
    if !line.contains("rpm_resume:") {
        return None;
    }
    let head = line[..line.find(" [")?].trim();
    let (comm, pid) = head.rsplit_once('-')?;
    Some((pid.parse().ok()?, comm.to_string()))
}

/// Blocking tracefs reader (own thread).
fn trace_thread(tx: tokio::sync::mpsc::UnboundedSender<(i32, String)>) {
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(Path::new(TRACE_INSTANCE).join("trace_pipe")) else { return };
    for line in std::io::BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        if let Some(ev) = parse_trace_line(&line) {
            if tx.send(ev).is_err() {
                return;
            }
        }
    }
}

/// Blocking fanotify reader (own thread). Sends opener PIDs.
fn fanotify_thread(paths: Vec<PathBuf>, tx: tokio::sync::mpsc::UnboundedSender<(i32, String)>) {
    // SAFETY: plain syscalls; the fd is owned by this thread only.
    let fd = unsafe { libc::fanotify_init(libc::FAN_CLASS_NOTIF | libc::FAN_CLOEXEC, (libc::O_RDONLY | libc::O_LARGEFILE) as u32) };
    if fd < 0 {
        warn!("GPU watchdog: fanotify unavailable ({})", std::io::Error::last_os_error());
        return;
    }
    let mut marked = 0;
    for p in &paths {
        let Ok(c) = CString::new(p.as_os_str().as_encoded_bytes()) else { continue };
        let r = unsafe { libc::fanotify_mark(fd, libc::FAN_MARK_ADD, libc::FAN_OPEN, libc::AT_FDCWD, c.as_ptr()) };
        if r == 0 {
            marked += 1;
        } else {
            warn!("GPU watchdog: cannot watch {}: {}", p.display(), std::io::Error::last_os_error());
        }
    }
    info!("GPU watchdog: watching {marked} paths");
    let mut buf = vec![0u8; 8192];
    let meta_len = std::mem::size_of::<libc::fanotify_event_metadata>();
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            warn!("GPU watchdog: read failed: {e}");
            break;
        }
        let n = n as usize;
        let mut off = 0;
        while off + meta_len <= n {
            // SAFETY: bounds checked; read_unaligned copes with packing.
            let m: libc::fanotify_event_metadata = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const _) };
            if m.event_len < meta_len as u32 {
                break;
            }
            if m.fd >= 0 {
                unsafe { libc::close(m.fd) };
            }
            if tx.send((m.pid, String::new())).is_err() {
                unsafe { libc::close(fd) };
                return;
            }
            off += m.event_len as usize;
        }
    }
    unsafe { libc::close(fd) };
}

fn uid_of(pid: i32) -> Option<u32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find_map(|l| l.strip_prefix("Uid:")).and_then(|r| r.split_whitespace().next()).and_then(|u| u.parse().ok())
}

fn comm_of(pid: i32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

pub async fn run(sh: Arc<Shared>) {
    let Some(pci) = sh.lock().hw.dgpu_pci.clone() else { return };
    let addr = pci.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    match trace_setup(&addr) {
        Ok(()) => {
            info!("GPU watchdog: tracing runtime power-ups of {addr}");
            std::thread::Builder::new().name("gpu-watch".into()).spawn(move || trace_thread(tx)).ok();
        }
        Err(e) => {
            warn!("GPU watchdog: tracefs unavailable ({e}); falling back to file watching");
            let paths = watched_paths(&pci);
            std::thread::Builder::new().name("gpu-watch".into()).spawn(move || fanotify_thread(paths, tx)).ok();
        }
    }
    let me = std::process::id() as i32;
    let mut last: HashMap<String, Instant> = HashMap::new();
    while let Some((pid, trace_comm)) = rx.recv().await {
        if pid == me || pid <= 0 {
            continue;
        }
        // Root/system processes (kernel workers, our own nvidia-smi) are not
        // apps. A process that already exited is judged by its name only.
        let alive = Path::new(&format!("/proc/{pid}")).exists();
        if alive && uid_of(pid).unwrap_or(0) == 0 {
            continue;
        }
        if !alive && (trace_comm.is_empty() || trace_comm.starts_with("kworker")) {
            continue;
        }
        // Kestrel's own telemetry query (runs as root, but may have exited
        // before we look) is not an app.
        let own_query = sh.lock().gpu_query_at.is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        if own_query && (trace_comm == "nvidia-smi" || (alive && comm_of(pid) == "nvidia-smi")) {
            continue;
        }
        let watching = {
            let st = sh.lock();
            st.settings.gpu_watch && sh.active_profile(&st).is_some_and(|p| p.dgpu == Dgpu::Sleep)
        };
        if !watching {
            continue;
        }
        let comm = if alive { comm_of(pid) } else { trace_comm.clone() };
        let key = kestrel_core::apps::key_for_pid(pid).unwrap_or_else(|| format!("proc:{comm}"));
        let allowed = sh.lock().settings.gpu_allowed.contains(&key);
        if allowed {
            continue;
        }
        if last.get(&key).is_some_and(|t| t.elapsed() < REPEAT_AFTER) {
            continue;
        }
        last.insert(key.clone(), Instant::now());
        if last.len() > 256 {
            last.retain(|_, t| t.elapsed() < REPEAT_AFTER);
        }
        info!("GPU watchdog: {key} ({comm}, pid {pid}) is waking the NVIDIA GPU");
        let _ = sh.events.send(Event::GpuWake { key, comm, pid });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_trace_lines() {
        let l = "      nvidia-smi-160336  [012] d..1.  8386.662645: rpm_resume: 0000:01:00.0 flags-0 cnt-1";
        assert_eq!(super::parse_trace_line(l), Some((160336, "nvidia-smi".into())));
        let l = "   kworker/u64:2-71974   [002] d..1.  8387.735547: rpm_resume: 0000:01:00.0 flags-2";
        assert_eq!(super::parse_trace_line(l), Some((71974, "kworker/u64:2".into())));
        assert_eq!(super::parse_trace_line("# tracer: nop"), None);
    }
}
