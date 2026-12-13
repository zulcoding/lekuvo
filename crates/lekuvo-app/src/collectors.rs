//! Sidecar collectors for the AI-quota and Google Home / Home Assistant
//! panels — the same self-contained python scripts gnome-notch uses
//! (`python3 -I app/collectors/{ai,ghome}-collector.py`), reading
//! `~/.config/ai-usage-monitor` and `~/.config/google-home-panel`.
//!
//! The scripts are invoked on a worker thread; the main loop sends
//! commands and polls results over bounded channels (C3: commands
//! cap 16 `try_send`, events cap 32 latest-wins + dropped counter),
//! so a slow collector never blocks rendering. Each script run has a
//! hard 5s timeout — the child is killed, and that collector cools
//! down for 30s before it may spawn again. Missing scripts disable
//! the worker permanently (`available == false`) instead of erroring
//! on every poll.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

use crate::ipc::{cmd_channel, event_channel};

/// Hard timeout for one collector script run.
pub const COLLECTOR_TIMEOUT: Duration = Duration::from_secs(5);
/// After a timeout, the same collector is not respawned for this long.
pub const COLLECTOR_COOLDOWN: Duration = Duration::from_secs(30);

/// One request to a collector script.
#[derive(Debug, Clone)]
pub enum CollectorCmd {
    /// AI quota status (`ai-collector.py`).
    Ai,
    /// Google Home status or device action (`ghome-collector.py`).
    /// `action`: None = status, "toggle"/"on"/"off" (with device id).
    Ghome { action: Option<String>, id: Option<String> },
    /// All-on/all-off as ONE queue slot (Dot PR#2: per-device sends
    /// could silently apply partially when the bounded queue filled).
    GhomeAll { action: String, ids: Vec<String> },
    /// Stop the worker thread (bounded join via `Collectors::shutdown`).
    Shutdown,
}

/// One collector result.
#[derive(Debug, Clone)]
pub enum CollectorMsg {
    Ai(Result<serde_json::Value, String>),
    Ghome(Result<serde_json::Value, String>),
}

pub struct Collectors {
    pub cmd_tx: SyncSender<CollectorCmd>,
    pub msg_rx: Receiver<CollectorMsg>,
    /// False when neither script exists next to the app dir.
    pub available: bool,
    dropped: Arc<AtomicU64>,
    /// Out-of-band stop (Dot PR#2): shutdown must not sit behind, or
    /// be dropped by, a full command queue. Checked before each job.
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Collectors {
    /// Events dropped because the bounded event channel was full.
    pub fn dropped_events(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Requests shutdown and joins the worker with a bound (a run in
    /// flight is killed by its 5s timeout, so 6s is enough).
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake a worker blocked in recv; if the queue is full the
        // stop flag alone ends it after the current job.
        let _ = self.cmd_tx.try_send(CollectorCmd::Shutdown);
        if let Some(handle) = self.handle.take() {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = handle.join();
                let _ = done_tx.send(());
            });
            let _ = done_rx.recv_timeout(COLLECTOR_TIMEOUT + Duration::from_secs(1));
        }
    }
}

impl Drop for Collectors {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.try_send(CollectorCmd::Shutdown);
    }
}

/// Enqueues all-on/all-off as a single batch command; Err when the
/// bounded queue cannot take even that one slot (caller surfaces it).
pub fn enqueue_ghome_all(
    tx: &SyncSender<CollectorCmd>,
    action: &str,
    ids: Vec<String>,
) -> Result<(), String> {
    tx.try_send(CollectorCmd::GhomeAll { action: action.to_owned(), ids })
        .map_err(|_| "collector busy: all-on/off not queued, try again".to_owned())
}

/// Worker loop: the stop flag is checked before every queued job, so
/// shutdown under backlog skips remaining jobs instead of draining.
fn worker_loop<F: FnMut(CollectorCmd)>(
    cmd_rx: Receiver<CollectorCmd>,
    stop: &AtomicBool,
    mut handle: F,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        if stop.load(Ordering::SeqCst) || matches!(cmd, CollectorCmd::Shutdown) {
            break;
        }
        handle(cmd);
    }
}

/// Where the collector scripts live: `app/collectors/<script>`.
fn collector_path(app_dir: &Path, script: &str) -> PathBuf {
    app_dir.join("collectors").join(script)
}

/// Spawns the collector worker thread.
pub fn spawn(app_dir: &Path) -> Collectors {
    let ai = collector_path(app_dir, "ai-collector.py");
    let ghome = collector_path(app_dir, "ghome-collector.py");
    let available = ai.exists() && ghome.exists();
    let (cmd_tx, cmd_rx) = cmd_channel::<CollectorCmd>();
    let (msg_tx, msg_rx) = event_channel::<CollectorMsg>();
    let dropped = msg_tx.dropped_counter();
    let stop = Arc::new(AtomicBool::new(false));
    if !available {
        return Collectors { cmd_tx, msg_rx, available: false, dropped, stop, handle: None };
    }
    let worker_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("lekuvo-collectors".into())
        .spawn(move || {
            let mut cooldown_until: [Option<Instant>; 2] = [None, None];
            worker_loop(cmd_rx, &worker_stop, |cmd| {
                // Batch expands to per-device runs inside the worker;
                // stop is re-checked between devices.
                let cmds: Vec<CollectorCmd> = match cmd {
                    CollectorCmd::GhomeAll { action, ids } => ids
                        .into_iter()
                        .map(|id| CollectorCmd::Ghome {
                            action: Some(action.clone()),
                            id: Some(id),
                        })
                        .collect(),
                    other => vec![other],
                };
                for cmd in cmds {
                if worker_stop.load(Ordering::SeqCst) {
                    return;
                }
                let (slot, script, args): (usize, &Path, Vec<String>) = match cmd {
                    // Shutdown/GhomeAll never reach here (worker_loop
                    // stops, batch expands above); skip defensively.
                    CollectorCmd::Shutdown | CollectorCmd::GhomeAll { .. } => continue,
                    CollectorCmd::Ai => (0, &ai, Vec::new()),
                    CollectorCmd::Ghome { action, id } => {
                        let mut args: Vec<String> = Vec::new();
                        match action.as_deref() {
                            None => {}
                            Some("launch") => args.push("--launch".into()),
                            Some(a @ ("toggle" | "on" | "off")) => match id.as_deref() {
                                Some(device) => {
                                    args.push(format!("--{a}"));
                                    args.push(device.to_owned());
                                }
                                None => {
                                    msg_tx.try_send(CollectorMsg::Ghome(Err(format!(
                                        "{a} needs a device id"
                                    ))));
                                    continue;
                                }
                            },
                            Some(other) => {
                                msg_tx.try_send(CollectorMsg::Ghome(Err(format!(
                                    "unknown ghome action {other:?}"
                                ))));
                                continue;
                            }
                        }
                        (1, &ghome, args)
                    }
                };
                if let Some(until) = cooldown_until[slot]
                    && Instant::now() < until
                {
                    let err = Err("collector cooling down after timeout".to_owned());
                    msg_tx.try_send(if slot == 0 {
                        CollectorMsg::Ai(err)
                    } else {
                        CollectorMsg::Ghome(err)
                    });
                    continue;
                }
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                let result = run_python(script, &refs, COLLECTOR_TIMEOUT);
                if matches!(&result, Err(e) if e.contains("timed out")) {
                    cooldown_until[slot] = Some(Instant::now() + COLLECTOR_COOLDOWN);
                }
                let msg = if slot == 0 {
                    CollectorMsg::Ai(result)
                } else {
                    CollectorMsg::Ghome(result)
                };
                if !msg_tx.try_send(msg) && msg_tx.dropped() > 0 {
                    // Event channel full: latest-wins drop, keep going.
                    // (Disconnected receiver also lands here; the next
                    // cmd recv ends the loop when the app goes away.)
                }
                }
            })
        })
        .expect("spawn collectors thread");
    Collectors { cmd_tx, msg_rx, available: true, dropped, stop, handle: Some(handle) }
}

/// A child process that is killed when dropped (timeout path).
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs one collector script with `python3 -I`, hard-killing it after
/// `timeout`, and parses its JSON stdout.
fn run_python(script: &Path, args: &[&str], timeout: Duration) -> Result<serde_json::Value, String> {
    let (status_ok, stdout, stderr) = run_with_timeout(
        Command::new("python3").arg("-I").arg(script).args(args),
        timeout,
    )
    .map_err(|e| format!("python3: {e}"))?;
    if !status_ok {
        return Err(format!(
            "{} failed: {}",
            script.file_name().unwrap_or_default().to_string_lossy(),
            stderr.trim()
        ));
    }
    serde_json::from_str(&stdout).map_err(|e| format!("collector json: {e}"))
}

/// Spawns `command`, drains stdout/stderr on reader threads (no pipe
/// deadlock), and kills the child if it outlives `timeout`.
/// Returns `(success, stdout, stderr)`; timeout is an `Err` whose
/// message contains "timed out" (the cooldown trigger).
fn run_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    let mut child = KillOnDrop(
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?,
    );
    let mut out_pipe = child.0.stdout.take().expect("stdout piped");
    let mut err_pipe = child.0.stderr.take().expect("stderr piped");
    let out_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = out_pipe.read_to_string(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = err_pipe.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    // KillOnDrop kills + reaps on drop.
                    return Err(format!("timed out after {timeout:?}"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((status.success(), stdout, stderr))
}

/// Maps a used percentage to the reference quota color: mint below 80,
/// butter approaching the limit, pink in the exhaust band.
pub fn used_color(pct: f64) -> &'static str {
    if pct >= 95.0 {
        "#FF9EC4"
    } else if pct >= 80.0 {
        "#F8D77B"
    } else {
        "#86E3C3"
    }
}

/// Formats the collector's reset window: `resets in 2h 14m` / `resets in 9m`.
pub fn reset_in(ms: f64) -> Option<String> {
    if ms <= 0.0 {
        return None;
    }
    let hours = (ms / 3_600_000.0).floor() as i64;
    let minutes = ((ms % 3_600_000.0) / 60_000.0).floor() as i64;
    Some(if hours > 0 {
        format!("resets in {hours}h {minutes}m")
    } else {
        format!("resets in {minutes}m")
    })
}

/// One AI quota row for the document (panel accounts, or the glm
/// fallback chain — mirrors develop's `panelAccounts`).
#[derive(Debug, Clone)]
pub struct AiAccount {
    pub name: String,
    pub short: String,
    pub used_pct: f64,
    pub reset: Option<String>,
}

/// Extracts the AI account rows from a collector payload.
pub fn ai_accounts(raw: &serde_json::Value) -> Vec<AiAccount> {
    let panel = raw
        .pointer("/summary/panel_accounts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !panel.is_empty() {
        return panel
            .iter()
            .map(|a| {
                let name = a
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("account")
                    .to_owned();
                let short = a
                    .get("short")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| short_of(&name));
                AiAccount {
                    name,
                    short,
                    used_pct: a.get("used_pct").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    reset: a.get("reset_ms").and_then(|v| v.as_f64()).and_then(reset_in),
                }
            })
            .collect();
    }
    raw.pointer("/glm/accounts")
        .and_then(|v| v.as_array())
        .map(|accounts| {
            accounts
                .iter()
                .filter(|a| {
                    a.get("status").and_then(|v| v.as_str()) == Some("ok")
                        && a.pointer("/token_quota/used_pct").and_then(|v| v.as_f64()).is_some()
                })
                .map(|a| {
                    let name = a
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("glm")
                        .to_owned();
                    let short = a
                        .get("short")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_of(&name));
                    AiAccount {
                        name,
                        short,
                        used_pct: a
                            .pointer("/token_quota/used_pct")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0),
                        reset: a
                            .pointer("/token_quota/reset_ms")
                            .and_then(|v| v.as_f64())
                            .and_then(reset_in),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The AI panel's summary line.
pub fn ai_summary(raw: &serde_json::Value) -> String {
    raw.pointer("/summary/text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// One Google Home device row for the document.
#[derive(Debug, Clone)]
pub struct GhomeDevice {
    pub id: String,
    pub name: String,
    pub room: String,
    pub kind: String,
    /// `true` when state == "on".
    pub on: bool,
    /// `true` when state == "offline" (rows render dimmed, no toggling).
    pub offline: bool,
}

/// The ghome status payload flattened into display rows, grouped by room
/// in the collector's room order.
pub struct GhomeStatus {
    pub live: bool,
    pub active: u32,
    pub total: u32,
    pub devices: Vec<GhomeDevice>,
}

/// Flattens `{ rooms: { room: [device] }, summary, live }` into rows.
pub fn ghome_status(raw: &serde_json::Value) -> GhomeStatus {
    let live = raw.get("live").and_then(|v| v.as_bool()).unwrap_or(false);
    let summary = raw.get("summary");
    let active = summary
        .and_then(|s| s.get("active_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let total = summary
        .and_then(|s| s.get("total_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let mut devices = Vec::new();
    let rooms = raw
        .get("rooms")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for (room, list) in rooms {
        for device in list.as_array().cloned().unwrap_or_default() {
            let state = device
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("off")
                .to_owned();
            devices.push(GhomeDevice {
                id: device
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                name: device
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("device")
                    .to_owned(),
                room: room.clone(),
                kind: device
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("switch")
                    .to_owned(),
                on: state == "on",
                offline: state == "offline",
            });
        }
    }
    GhomeStatus { live, active, total, devices }
}

/// A stable two-letter badge for an account row.
fn short_of(name: &str) -> String {
    let chars: Vec<char> = name.chars().filter(|c| c.is_alphanumeric()).collect();
    if chars.len() >= 2 {
        chars[..2].iter().collect::<String>().to_uppercase()
    } else {
        name.chars().take(2).collect::<String>().to_uppercase()
    }
}

#[cfg(test)]
mod workers_tests {
    use super::*;

    #[test]
    fn slow_collector_does_not_block_ui_tick() {
        // A 300ms collector run happens on the worker; the UI-side
        // tick (try_send + try_recv) must stay well under 50ms.
        let dir = std::env::temp_dir().join("lekuvo-collector-test");
        let collectors_dir = dir.join("collectors");
        std::fs::create_dir_all(&collectors_dir).unwrap();
        std::fs::write(
            collectors_dir.join("ai-collector.py"),
            "import time, json; time.sleep(0.3); print(json.dumps({'ok': True}))",
        )
        .unwrap();
        std::fs::write(collectors_dir.join("ghome-collector.py"), "print('{}')").unwrap();
        let mut collectors = spawn(&dir);
        assert!(collectors.available);
        let tick_start = Instant::now();
        collectors.cmd_tx.try_send(CollectorCmd::Ai).unwrap();
        let _ = collectors.msg_rx.try_recv();
        assert!(tick_start.elapsed() < Duration::from_millis(50));
        let msg = collectors
            .msg_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("collector result");
        assert!(matches!(msg, CollectorMsg::Ai(Ok(_))));
        collectors.shutdown();
    }

    #[test]
    fn timeout_kills_child() {
        let start = Instant::now();
        let result = run_with_timeout(
            Command::new("python3").args(["-c", "import time; time.sleep(30)"]),
            Duration::from_millis(200),
        );
        assert!(result.unwrap_err().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

#[cfg(test)]
mod dot_pr2_tests {
    use super::*;
    use crate::ipc::cmd_channel;

    #[test]
    fn ghome_all_is_one_slot_in_nearly_full_queue() {
        let (tx, rx) = cmd_channel::<CollectorCmd>();
        // Fill 15 of 16 slots; per-device sends would partially apply.
        for _ in 0..15 {
            tx.try_send(CollectorCmd::Ai).unwrap();
        }
        let ids: Vec<String> = (0..8).map(|i| format!("dev{i}")).collect();
        enqueue_ghome_all(&tx, "off", ids).expect("batch fits last slot");
        // Queue now full: next batch fails visibly instead of partial.
        assert!(enqueue_ghome_all(&tx, "on", vec!["dev0".into()]).is_err());
        let mut batches = 0;
        while let Ok(cmd) = rx.try_recv() {
            if let CollectorCmd::GhomeAll { ids, .. } = cmd {
                batches += 1;
                assert_eq!(ids.len(), 8);
            }
        }
        assert_eq!(batches, 1);
    }

    #[test]
    fn shutdown_under_backlog_skips_queued_jobs() {
        let (tx, rx) = cmd_channel::<CollectorCmd>();
        for _ in 0..16 {
            tx.try_send(CollectorCmd::Ai).unwrap();
        }
        let stop = AtomicBool::new(true); // shutdown requested, queue full
        let mut handled = 0;
        worker_loop(rx, &stop, |_| handled += 1);
        assert_eq!(handled, 0);
    }

    #[test]
    fn stop_mid_backlog_halts_remaining_jobs() {
        let (tx, rx) = cmd_channel::<CollectorCmd>();
        for _ in 0..8 {
            tx.try_send(CollectorCmd::Ai).unwrap();
        }
        drop(tx);
        let stop = AtomicBool::new(false);
        let mut handled = 0;
        worker_loop(rx, &stop, |_| {
            handled += 1;
            if handled == 3 {
                stop.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(handled, 3);
    }
}
