//! GitHub is the release authority. Never follow URLs supplied in release metadata,
//! pass secrets on the command line, or run the downloaded program here.
mod install;

use crate::ui::Model;
use serde::Deserialize;
use std::{
    env, fs,
    io::{self, Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;
type Version = [u16; 3];
const REPO: &str = "repositories/1515679954/releases"; // synx7/synxclip-recorder
const INVALID: &str = "Missing or invalid release files. Try again later.";
const ACCESS: &str = "Check your connection and GitHub CLI access to synx7/synxclip-recorder.";
const CANCELLED: &str = "Update cancelled.";
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Default, Debug, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    Downloading(String),
    Current,
    Ready(String, bool),
    Failed(&'static str),
}
impl Status {
    pub fn message(&self, enabled: bool) -> String {
        match self {
            Self::Idle if enabled => "Checks GitHub after launch and every six hours.".into(),
            Self::Idle => {
                "Automatic checks are off. Check now to install the latest release.".into()
            }
            Self::Checking => "Checking GitHub for updates…".into(),
            Self::Downloading(v) => format!("Downloading and verifying {v}…"),
            Self::Current => "You're up to date.".into(),
            Self::Ready(v, true) => {
                format!("{v} installed. Quit and reopen synxclip when you're ready.")
            }
            Self::Ready(v, false) => {
                format!("{v} installed. Relaunch to use it. The second copy could not be updated.")
            }
            Self::Failed(message) => (*message).into(),
        }
    }
    pub fn can_check(&self) -> bool {
        matches!(self, Self::Idle | Self::Current | Self::Failed(_))
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    id: u64,
    state: String,
    size: u64,
    digest: Option<String>,
}

fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let part = parts.next()?;
        *n = part.parse().ok()?;
        if n.to_string() != part {
            return None;
        }
    }
    parts.next().is_none().then_some(result)
}
impl Release {
    fn newer(&self, current: Version) -> Result<Option<(Version, &Asset, &str)>> {
        if self.draft || self.prerelease {
            return Ok(None);
        }
        let v = self
            .tag_name
            .strip_prefix('v')
            .and_then(version)
            .ok_or(INVALID)?;
        if v <= current {
            return Ok(None);
        }
        let mut matches = self.assets.iter().filter(|a| a.name == "synxclip.exe");
        let asset = matches.next().ok_or(INVALID)?;
        let hash = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .ok_or(INVALID)?;
        if matches.next().is_some()
            || asset.id == 0
            || asset.state != "uploaded"
            || !(1..=128 * 1024 * 1024).contains(&asset.size)
            || hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(INVALID);
        }
        Ok(Some((v, asset, hash)))
    }
}

// Use installed copies only. Never resolve gh.exe relative to the recorder,
// a downloaded game's working directory or a writable PATH entry.
fn cli() -> Result<PathBuf> {
    [
        ("ProgramFiles", "GitHub CLI/gh.exe"),
        ("LOCALAPPDATA", "Programs/GitHub CLI/gh.exe"),
    ]
    .into_iter()
    .filter_map(|(var, suffix)| env::var_os(var).map(|p| PathBuf::from(p).join(suffix)))
    .find(|p| p.is_absolute() && p.is_file())
    .ok_or("Install GitHub CLI and sign in with access to synx7/synxclip-recorder.")
}

fn api<W: Write + Send + 'static>(
    asset: Option<u64>,
    limit: u64,
    mut output: W,
    cancelled: &dyn Fn() -> bool,
) -> Result<W> {
    if cancelled() {
        return Err(CANCELLED);
    }
    let gh = cli()?;
    let mut cmd = Command::new(&gh);
    cmd.current_dir(gh.parent().unwrap())
        .args(["api", "--hostname", "github.com"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env_remove("GH_DEBUG")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .creation_flags(0x08000000);
    if let Some(id) = asset {
        cmd.args(["-H", "Accept: application/octet-stream"])
            .arg(format!("{REPO}/assets/{id}"));
    } else {
        cmd.arg(format!("{REPO}/latest"));
    }
    let mut child = cmd.spawn().map_err(|_| ACCESS)?;
    let mut pipe = child.stdout.take().unwrap().take(limit + 1);
    let reader = thread::spawn(move || {
        let n = io::copy(&mut pipe, &mut output)?;
        Ok::<_, io::Error>((n, output))
    });
    let deadline = Instant::now() + Duration::from_secs(if asset.is_some() { 180 } else { 30 });
    let status = loop {
        if cancelled() || Instant::now() >= deadline {
            break Err(if cancelled() {
                CANCELLED
            } else {
                "GitHub timed out. Try again later."
            });
        }
        match child.try_wait() {
            Ok(Some(exit)) if exit.success() => break Ok(()),
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            _ => break Err(ACCESS),
        }
    };
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let result = reader.join();
    status?;
    let (n, output) = result
        .map_err(|_| ACCESS)?
        .map_err(|_| "Could not write the update. Check free disk space.")?;
    if n > limit || (asset.is_some() && n != limit) {
        return Err(INVALID);
    }
    Ok(output)
}

fn check(cancelled: &dyn Fn() -> bool, report: &dyn Fn(Status)) -> Result<Status> {
    let bytes = api(None, 1024 * 1024, Vec::new(), cancelled)?;
    let release: Release = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let current = version(env!("CARGO_PKG_VERSION")).ok_or(INVALID)?;
    let Some((next, asset, hash)) = release.newer(current)? else {
        return Ok(Status::Current);
    };
    let exe = env::current_exe().map_err(|_| install::WRITE)?;
    if install::identity(&exe) != Some(current) {
        return Err("The app on disk changed. Relaunch synxclip before updating.");
    }
    report(Status::Downloading(release.tag_name.clone()));
    let (stage, file) = install::Stage::new(&exe)?;
    api(Some(asset.id), asset.size, file, cancelled)?
        .sync_all()
        .map_err(|_| install::WRITE)?;
    stage.verify(next, hash)?;
    if cancelled() {
        return Err(CANCELLED);
    }
    let mirror = install::matching_copy(&exe);
    let backup_dir = synxclip::settings::root().join("updates");
    fs::create_dir_all(&backup_dir).map_err(|_| install::WRITE)?;
    if cancelled() {
        return Err(CANCELLED);
    }
    let synced = stage.install(&exe, current, &backup_dir, mirror.as_deref(), hash)?;
    Ok(Status::Ready(release.tag_name, synced))
}

enum Request {
    Changed,
    Manual,
    Stop,
}
pub struct Control {
    tx: mpsc::Sender<Request>,
    enabled: Arc<AtomicBool>,
}
impl Control {
    pub fn set(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        let _ = self.tx.send(Request::Changed);
    }
    pub fn manual(&self) {
        let _ = self.tx.send(Request::Manual);
    }
}

pub struct Scheduler {
    rx: mpsc::Receiver<Request>,
    tx: mpsc::Sender<Request>,
    enabled: Arc<AtomicBool>,
}
pub fn channel(enabled: bool) -> (Control, Scheduler) {
    let (tx, rx) = mpsc::channel();
    let enabled = Arc::new(AtomicBool::new(enabled));
    (
        Control {
            tx: tx.clone(),
            enabled: enabled.clone(),
        },
        Scheduler { rx, tx, enabled },
    )
}
pub struct Guard {
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<Request>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.tx.send(Request::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Scheduler {
    pub fn run(self, ui: rune::AppHandle<Model>) -> Guard {
        self.spawn(
            Duration::from_secs(15),
            move |s| ui.update(move |m, _| m.update_status = s),
            check,
        )
    }
    fn spawn(
        self,
        first: Duration,
        report: impl Fn(Status) + Send + 'static,
        fetch: impl Fn(&dyn Fn() -> bool, &dyn Fn(Status)) -> Result<Status> + Send + 'static,
    ) -> Guard {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let tx = self.tx;
        let worker = thread::spawn(move || {
            let enabled = || self.enabled.load(Ordering::Acquire);
            let mut delay = first;
            loop {
                let request = if enabled() {
                    self.rx.recv_timeout(delay)
                } else {
                    self.rx
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                };
                let manual = match request {
                    Ok(Request::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Ok(Request::Changed) if !enabled() => {
                        report(Status::Idle);
                        continue;
                    }
                    Ok(Request::Manual) => true,
                    _ => false,
                };
                if stopping.load(Ordering::Acquire) {
                    return;
                }
                let cancelled = || stopping.load(Ordering::Acquire) || (!manual && !enabled());
                report(Status::Checking);
                let result = fetch(&cancelled, &report).unwrap_or_else(Status::Failed);
                delay = if matches!(result, Status::Failed(_)) {
                    Duration::from_secs(3600)
                } else {
                    INTERVAL
                };
                let ready = matches!(result, Status::Ready(..));
                report(result);
                if ready {
                    return;
                }
            }
        });
        Guard {
            stop,
            tx,
            worker: Some(worker),
        }
    }
}

#[cfg(test)]
mod tests;
