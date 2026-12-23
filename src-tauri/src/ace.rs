//! ACE Music V1 Flash, the second music engine, beside YuE2.
//!
//! Its `acemusic` program downloads the weights, prepares a private Python
//! environment and serves an HTTP API. Everything it writes stays inside
//! Cadenza's own folders. The model is one set of weights whose language model
//! comes in several precisions; the audio models are shared by all of them.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::downloads::Progress;
use crate::system::Gpu;

pub const PORT: u16 = 18089;
pub const VERSION: &str = "0.4.0";
/// The description and the lyrics together, in characters.
pub const MAX_TEXT: usize = 4096;
pub const MAX_SECONDS: f32 = 600.0;
/// Codes the language model writes per second of music.
const TOKENS_PER_SECOND: f64 = 25.0;
const EXECUTABLE: &str = if cfg!(windows) { "acemusic.exe" } else { "acemusic" };

// ------------------------------------------------------------------ hardware

/// Which programs run the model here; it decides which files are needed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Runtime {
    /// Apple silicon, with the memory the whole Mac shares.
    Mlx { ram: f64, large: bool },
    Nvidia { vram: f64, series: u32 },
    Amd { vram: f64 },
    /// No graphics card ACE can use was found.
    Unknown,
}

pub fn runtime_of(gpu: &Gpu, ram: f64) -> Runtime {
    match gpu.vendor {
        "apple" => Runtime::Mlx { ram, large: gpu.name.contains("Max") || gpu.name.contains("Ultra") },
        "nvidia" => Runtime::Nvidia { vram: gpu.vram_gb, series: rtx_series(&gpu.name) },
        "amd" => Runtime::Amd { vram: gpu.vram_gb },
        _ => Runtime::Unknown,
    }
}

/// 40 for an RTX 4090, 50 for an RTX 5060 Laptop, 0 for anything else.
fn rtx_series(name: &str) -> u32 {
    if !name.contains("GeForce RTX") {
        return 0;
    }
    name.split_whitespace().filter_map(|word| word.parse::<u32>().ok()).find(|n| (1000..10000).contains(n)).map_or(0, |n| n / 1000 * 10)
}

/// ACE publishes its program for these systems only.
pub fn supported() -> bool {
    cfg!(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"), all(windows, target_arch = "x86_64")))
}

/// Precisions from smallest to largest.
pub const IDS: [&str; 5] = ["ace-4bit", "ace-fp8", "ace-mxfp8", "ace-8bit", "ace-16bit"];

fn precision(id: &str) -> &'static str {
    match id {
        "ace-fp8" => "fp8",
        "ace-mxfp8" => "mxfp8",
        "ace-8bit" => "int8",
        "ace-16bit" => "bf16",
        _ => "int4",
    }
}

fn bits(id: &str) -> &'static str {
    match id {
        "ace-16bit" => "16",
        "ace-4bit" => "4",
        _ => "8",
    }
}

/// The memory (GB) a precision needs here, or why it cannot run at all.
/// NVIDIA figures follow ACE's own table, except that the larger precisions are
/// allowed below its rows, where the models take turns; those are estimates.
fn needs(id: &str, runtime: Runtime) -> Result<f64, &'static str> {
    match (runtime, id) {
        (Runtime::Mlx { .. }, "ace-4bit") => Ok(8.0),
        (Runtime::Mlx { .. }, "ace-8bit") => Ok(16.0),
        (Runtime::Mlx { .. }, "ace-16bit") => Ok(24.0),
        (Runtime::Nvidia { series, .. }, "ace-fp8") if series < 40 => Err("Needs an NVIDIA RTX 40 or 50 card"),
        (Runtime::Nvidia { series, .. }, "ace-mxfp8") if series < 50 => Err("Needs an NVIDIA RTX 50 card"),
        (Runtime::Nvidia { .. } | Runtime::Amd { .. }, "ace-4bit") => Ok(4.0),
        (Runtime::Nvidia { .. }, "ace-fp8" | "ace-mxfp8") => Ok(6.0),
        (Runtime::Nvidia { .. } | Runtime::Amd { .. }, "ace-8bit") => Ok(8.0),
        (Runtime::Nvidia { .. } | Runtime::Amd { .. }, "ace-16bit") => Ok(12.0),
        (Runtime::Unknown, "ace-4bit" | "ace-8bit" | "ace-16bit") => Ok(0.0),
        (_, "ace-mxfp8") => Err("Needs an NVIDIA RTX 50 card"),
        _ => Err("Needs an NVIDIA RTX 40 or 50 card"),
    }
}

fn memory(runtime: Runtime) -> f64 {
    match runtime {
        Runtime::Mlx { ram, .. } => ram,
        Runtime::Nvidia { vram, .. } | Runtime::Amd { vram } => vram,
        Runtime::Unknown => 0.0,
    }
}

/// The precision that suits this machine best. `None` when nothing fits.
pub fn best(runtime: Runtime) -> Option<&'static str> {
    // A card sold as 8 GB reports a little more or less.
    let id = match runtime {
        Runtime::Mlx { ram, large } if large && ram >= 47.0 => "ace-16bit",
        Runtime::Mlx { ram, .. } if ram >= 23.0 => "ace-8bit",
        Runtime::Mlx { .. } => "ace-4bit",
        Runtime::Nvidia { vram, .. } | Runtime::Amd { vram } if vram > 22.0 => "ace-16bit",
        Runtime::Nvidia { vram, .. } | Runtime::Amd { vram } if vram > 8.5 => "ace-8bit",
        Runtime::Nvidia { vram, series } if vram > 6.5 && series >= 50 => "ace-mxfp8",
        Runtime::Nvidia { vram, series } if vram > 6.5 && series >= 40 => "ace-fp8",
        Runtime::Nvidia { .. } | Runtime::Amd { .. } => "ace-4bit",
        Runtime::Unknown => return None,
    };
    fits(id, runtime).then_some(id)
}

/// The largest precision this machine can run.
pub fn largest(runtime: Runtime) -> Option<&'static str> {
    if runtime == Runtime::Unknown {
        return None;
    }
    IDS.into_iter().rev().find(|id| fits(id, runtime))
}

fn fits(id: &str, runtime: Runtime) -> bool {
    needs(id, runtime).is_ok_and(|need| memory(runtime) + 0.6 >= need)
}

/// Why this precision is a poor choice here, or `None` when it fits.
pub fn problem(id: &str, runtime: Runtime) -> Option<(bool, String)> {
    match needs(id, runtime) {
        Err(reason) => Some((true, reason.into())),
        Ok(_) if runtime == Runtime::Unknown => Some((false, "No graphics card ACE can use was found".into())),
        Ok(need) if !fits(id, runtime) => {
            let what = if matches!(runtime, Runtime::Mlx { .. }) { "memory" } else { "graphics memory" };
            Some((false, format!("Needs about {need:.0} GB of {what}; this computer has {:.0} GB", memory(runtime))))
        }
        Ok(_) => None,
    }
}

// --------------------------------------------------------------------- files

pub fn models_root(models_dir: &Path) -> PathBuf {
    models_dir.join("ace")
}

fn home(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("ace")
}

/// The folder a precision's language model lives in.
fn lm_folder(id: &str, runtime: Runtime) -> &'static str {
    match (runtime, id) {
        (Runtime::Mlx { .. }, "ace-4bit") => "lm-mlx-4bit",
        (Runtime::Mlx { .. }, "ace-8bit") => "lm-mlx-8bit",
        // The Windows AMD runtime packs the full weights as it loads them.
        (Runtime::Amd { .. }, _) if cfg!(windows) => "lm",
        (_, "ace-4bit") => "lm-int4",
        (_, "ace-8bit") => "lm-int8",
        (_, "ace-fp8") => "lm-fp8",
        (_, "ace-mxfp8") => "lm-mxfp8",
        _ => "lm",
    }
}

const LM_MLX4: u64 = 1_131_368_530;
const LM_MLX8: u64 = 2_105_313_254;
const LM_INT4: u64 = 1_979_654_567;
const LM_INT8: u64 = 2_644_538_870;
const LM_FP8: u64 = 2_561_005_174;
const LM_MXFP8: u64 = 2_601_616_513;
const LM_FULL: u64 = 3_931_408_909;
const DIT: u64 = 5_898_865_865;
const DECODER: u64 = 724_342_072;
/// The draft model, which speeds up the language model on a Mac.
const DRAFTER: u64 = 3_112_622_683;
const SHARED: [&str; 3] = ["dit", "decoder", "drafter"];

/// What a precision downloads on a clean machine; the shared part comes once.
pub fn bytes(id: &str, runtime: Runtime) -> u64 {
    let lm: u64 = match lm_folder(id, runtime) {
        "lm-mlx-4bit" => LM_MLX4,
        "lm-mlx-8bit" => LM_MLX8,
        "lm-int4" => LM_INT4,
        "lm-int8" => LM_INT8,
        "lm-fp8" => LM_FP8,
        "lm-mxfp8" => LM_MXFP8,
        _ => LM_FULL,
    };
    lm + DIT + DECODER + if matches!(runtime, Runtime::Mlx { .. }) { DRAFTER } else { 0 }
}

/// Written once `acemusic` has fetched and checked every file of a precision.
fn marker(id: &str, root: &Path) -> PathBuf {
    root.join(format!(".cadenza-{id}"))
}

fn prepared(runtime_dir: &Path) -> PathBuf {
    home(runtime_dir).join(format!("prepared-{VERSION}"))
}

pub fn program(runtime_dir: &Path) -> Option<PathBuf> {
    let path = home(runtime_dir).join("bin").join(VERSION).join(EXECUTABLE);
    path.is_file().then_some(path)
}

pub fn installed(id: &str, models_dir: &Path, runtime_dir: &Path, runtime: Runtime) -> bool {
    let root = models_root(models_dir);
    program(runtime_dir).is_some()
        && prepared(runtime_dir).is_file()
        && marker(id, &root).is_file()
        && [lm_folder(id, runtime), "dit", "decoder"].iter().all(|folder| root.join(folder).join("config.json").is_file())
}

/// Bytes of this precision already on disk.
pub fn held(id: &str, models_dir: &Path, runtime: Runtime) -> u64 {
    let root = models_root(models_dir);
    std::iter::once(lm_folder(id, runtime)).chain(SHARED).map(|folder| crate::dir_size(&root.join(folder))).sum()
}

/// Deletes one precision, and what all of them share once none is left.
pub fn delete(id: &str, models_dir: &Path, runtime: Runtime) -> Result<()> {
    let root = models_root(models_dir);
    let remove = |path: PathBuf| -> Result<()> {
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    };
    remove(marker(id, &root))?;
    let folder = lm_folder(id, runtime);
    let others: Vec<_> = IDS.into_iter().filter(|other| *other != id && marker(other, &root).is_file()).collect();
    if others.iter().all(|other| lm_folder(other, runtime) != folder) {
        remove(root.join(folder))?;
    }
    if others.is_empty() {
        for folder in SHARED {
            remove(root.join(folder))?;
        }
    }
    Ok(())
}

/// Removes the program, its Python environment and its build cache.
pub fn delete_runtime(runtime_dir: &Path, cache_dir: &Path) -> Result<()> {
    for path in [home(runtime_dir), cache_dir.join("ace-uv")] {
        if path.exists() {
            std::fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

/// Keeps everything ACE writes inside Cadenza's folders. The build cache sits in
/// the system cache folder, whose path has no spaces: packages compile there.
fn environment(runtime_dir: &Path, cache_dir: &Path) -> HashMap<&'static str, PathBuf> {
    let home = home(runtime_dir);
    HashMap::from([
        ("XDG_DATA_HOME", home.join("data")),
        ("XDG_CONFIG_HOME", home.join("config")),
        ("ACEMUSIC_RUNTIME_DIR", home.join("python")),
        ("UV_PYTHON_INSTALL_DIR", home.join("uv-python")),
        ("HF_HOME", home.join("hf")),
        ("UV_CACHE_DIR", cache_dir.join("ace-uv")),
    ])
}

// ------------------------------------------------------------------- install

fn progress(id: &str, state: &'static str, downloaded: u64, total: u64, rate: f64) -> Progress {
    Progress { id: id.into(), state, downloaded, total, bytes_per_sec: rate, error: None }
}

/// Fetches the program, then the weights, then prepares the Python environment.
#[allow(clippy::too_many_arguments)]
pub async fn install(report: impl Fn(Progress), id: &str, runtime: Runtime, models_dir: &Path, runtime_dir: &Path, cache_dir: &Path, cancel: &AtomicBool) -> Result<()> {
    if !supported() {
        bail!("ACE Music runs on Apple silicon Macs, and on 64-bit Windows and Linux PCs");
    }
    let root = models_root(models_dir);
    std::fs::create_dir_all(&root)?;
    let total = bytes(id, runtime);
    report(progress(id, "running", held(id, models_dir, runtime), total, 0.0));

    if program(runtime_dir).is_none() {
        let item = crate::catalog::ace_program();
        crate::downloads::fetch(&item, &home(runtime_dir), cancel, |_, _, _| {}).await?;
        let archive = home(runtime_dir).join(item.filename);
        let target = home(runtime_dir).join("bin").join(VERSION);
        tokio::task::spawn_blocking(move || {
            let result = crate::downloads::unpack(&archive, &target);
            let _ = std::fs::remove_file(&archive);
            result
        })
        .await??;
    }
    let program = program(runtime_dir).context("the ACE Music archive holds no acemusic program")?;
    let environment = environment(runtime_dir, cache_dir);

    // Weights: acemusic resumes and checks each file itself; the folder's
    // growth is the progress.
    let started = Instant::now();
    let before = held(id, models_dir, runtime);
    let mut command = tokio::process::Command::new(&program);
    command.args(["download", "--quiet", "--precision", precision(id), "--models"]).arg(&root);
    step(command, &environment, cancel, || {
        let have = held(id, models_dir, runtime);
        let rate = have.saturating_sub(before) as f64 / started.elapsed().as_secs_f64().max(0.001);
        report(progress(id, "running", have.min(total), total, rate));
    })
    .await
    .context("downloading ACE Music")?;

    let mut command = tokio::process::Command::new(&program);
    command.args(["setup", "--quiet", "--precision", precision(id), "--models"]).arg(&root);
    step(command, &environment, cancel, || report(progress(id, "preparing", total, total, 0.0))).await.context("preparing ACE Music")?;

    std::fs::write(prepared(runtime_dir), b"")?;
    std::fs::write(marker(id, &root), b"")?;
    Ok(())
}

/// Runs one acemusic command to its end, calling `tick` while it works.
async fn step(mut command: tokio::process::Command, environment: &HashMap<&'static str, PathBuf>, cancel: &AtomicBool, tick: impl Fn()) -> Result<()> {
    use tokio::io::AsyncReadExt;
    command.envs(environment).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn()?;
    let pid = child.id();
    let mut stderr = child.stderr.take().context("no error output")?;
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.load(Ordering::SeqCst) {
            // The compilers it starts belong to its group.
            #[cfg(unix)]
            if let Some(pid) = pid {
                unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
            }
            let _ = pid;
            let _ = child.kill().await;
            bail!("cancelled");
        }
        tick();
        tokio::time::sleep(Duration::from_millis(700)).await;
    };
    if !status.success() {
        let text = errors.await.unwrap_or_default();
        let lines: Vec<_> = text.split(['\n', '\r']).map(str::trim).filter(|line| !line.is_empty()).collect();
        bail!("{}", lines[lines.len().saturating_sub(4)..].join("\n"));
    }
    Ok(())
}

// ------------------------------------------------------------------- service

/// The command that serves one precision.
pub fn serve(id: &str, runtime: Runtime, models_dir: &Path, runtime_dir: &Path, cache_dir: &Path) -> Result<Command> {
    let program = program(runtime_dir).ok_or_else(|| anyhow!("ACE Music is not installed yet: open Models"))?;
    let mut command = Command::new(program);
    command
        .args(["serve", "--port", &PORT.to_string(), "--models"])
        .arg(models_root(models_dir))
        .arg("--out")
        .arg(home(runtime_dir).join("songs"))
        .envs(environment(runtime_dir, cache_dir));
    match runtime {
        Runtime::Mlx { .. } => command.args(["--bits", bits(id)]),
        Runtime::Amd { .. } if cfg!(windows) => command.args(["--bits", bits(id)]),
        _ => command.args(["--precision", precision(id)]),
    };
    // Above the suggested precision, the models take turns in memory. ACE
    // decides by itself otherwise.
    let rank = |id: &str| IDS.iter().position(|other| *other == id);
    if best(runtime).is_some_and(|best| rank(id) > rank(best)) {
        command.arg("--staged");
    }
    Ok(command)
}

/// Asks the service to end, so its workers free the GPU before it exits.
pub fn request_shutdown() {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], PORT));
    if let Ok(mut stream) = std::net::TcpStream::connect_timeout(&address, Duration::from_millis(500)) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = write!(stream, "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = stream.read(&mut [0u8; 256]);
    }
}

pub struct Song {
    pub audio: Vec<u8>,
    pub format: &'static str,
    pub abc: String,
    pub seconds: f64,
}

/// What a running song has told so far, as one line for the job card.
#[derive(Default)]
pub struct Follow {
    since: u64,
    total: f64,
    abc: String,
    samples: u64,
    error: String,
    pub stage: &'static str,
    pub detail: String,
}

impl Follow {
    fn read(&mut self, event: &Value) {
        let number = |key: &str| event.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        self.since = self.since.max(number("seq") as u64);
        match event["event"].as_str().unwrap_or_default() {
            "metadata" => {
                let plan = &event["metadata"];
                self.total = plan["duration"].as_f64().unwrap_or(self.total);
                self.stage = "Composing";
                self.detail = [plan["bpm"].as_f64().map(|bpm| format!("{bpm:.0} BPM")), plan["keyscale"].as_str().map(String::from)].into_iter().flatten().collect::<Vec<_>>().join(", ");
            }
            "lm_progress" => match event["stage"].as_str().unwrap_or_default() {
                "music" => {
                    self.stage = "Composing";
                    self.detail = format!("{} of music written", clock(number("tokens") / TOKENS_PER_SECOND));
                }
                "abc" => (self.stage, self.detail) = ("Writing the score", String::new()),
                _ => (self.stage, self.detail) = ("Planning the song", String::new()),
            },
            "stage_end" if event["stage"] == "music" => self.total = number("tokens") / TOKENS_PER_SECOND,
            // Each one carries the whole score so far; the final one is not always sent.
            "abc" | "abc_final" => {
                if let Some(text) = event["text"].as_str().filter(|text| !text.trim().is_empty()) {
                    self.abc = text.into();
                }
            }
            "dit" => {
                self.stage = "Singing & playing";
                let done = number("end") / TOKENS_PER_SECOND;
                self.detail = if self.total > 0.0 { format!("{} of {}", clock(done.min(self.total)), clock(self.total)) } else { clock(done) };
            }
            "error" => self.error = event["message"].as_str().unwrap_or_default().into(),
            "status" => {
                if let Some(samples) = event["samples"].as_u64() {
                    self.samples = samples;
                }
            }
            _ => {}
        }
    }
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Default for Client {
    fn default() -> Self {
        Self { http: reqwest::Client::builder().pool_max_idle_per_host(0).build().expect("http client"), base: format!("http://127.0.0.1:{PORT}") }
    }
}

impl Client {
    async fn json(response: reqwest::Response) -> Result<Value> {
        let status = response.status();
        let body = response.text().await?;
        let value = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
        if !status.is_success() {
            let message = value["error"].as_str().or(value["error"]["message"].as_str()).map(String::from).unwrap_or(body);
            bail!("ACE Music: {status}: {message}");
        }
        Ok(value)
    }

    /// Waits until the models are loaded and warm, a minute or more.
    pub async fn wait_ready(&self, timeout: Duration, mut alive: impl FnMut() -> bool) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(response) = self.http.get(format!("{}/api/info", self.base)).timeout(Duration::from_secs(3)).send().await {
                match Self::json(response).await.unwrap_or(Value::Null)["readiness"].as_str() {
                    Some("ready") => return Ok(()),
                    Some("failed") => bail!("ACE Music could not load its models"),
                    _ => {}
                }
            }
            if !alive() {
                bail!("ACE Music exited while starting");
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        bail!("ACE Music did not become ready within {} s", timeout.as_secs())
    }

    /// Makes one song. `Ok(None)` when it was cancelled.
    pub async fn sing(&self, body: &Value, wav: bool, mut cancelled: impl FnMut() -> bool, mut report: impl FnMut(&Follow)) -> Result<Option<Song>> {
        let created = Self::json(self.http.post(format!("{}/api/sessions", self.base)).json(body).send().await?).await?;
        let id = created["id"].as_str().context("ACE Music returned no song id")?.to_string();
        let session = format!("{}/api/sessions/{id}", self.base);
        let mut follow = Follow::default();
        let mut misses = 0;
        let status = loop {
            if cancelled() {
                let _ = self.http.post(format!("{session}/stop")).send().await;
                self.forget(&id).await;
                return Ok(None);
            }
            let page = async { Self::json(self.http.get(format!("{session}/events?since={}", follow.since)).timeout(Duration::from_secs(20)).send().await?).await }.await;
            match page {
                Ok(page) => {
                    misses = 0;
                    let events = page["events"].as_array().cloned().unwrap_or_default();
                    events.iter().for_each(|event| follow.read(event));
                    if !events.is_empty() {
                        report(&follow);
                        continue;
                    }
                    let status = page["status"].as_str().unwrap_or_default();
                    if matches!(status, "complete" | "failed" | "stopped") {
                        break status.to_string();
                    }
                }
                Err(error) => {
                    misses += 1;
                    if misses > 10 {
                        return Err(error);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
        };
        if status != "complete" {
            self.forget(&id).await;
            bail!("ACE Music could not finish this song{}", if follow.error.is_empty() { " (see the engine log)".into() } else { format!(": {}", follow.error) });
        }
        let format = if wav { "wav" } else { "mp3" };
        let response = self.http.get(format!("{session}/{format}")).send().await?;
        if !response.status().is_success() {
            bail!("ACE Music could not export the song: {}", response.text().await.unwrap_or_default());
        }
        let audio = response.bytes().await?.to_vec();
        // Cadenza's library keeps the song; a second copy only takes space.
        self.forget(&id).await;
        Ok(Some(Song { audio, format, abc: follow.abc, seconds: follow.samples as f64 / 48_000.0 }))
    }

    /// A song that is still stopping cannot be deleted yet, so try for a while.
    async fn forget(&self, id: &str) {
        for _ in 0..10 {
            let sent = self.http.post(format!("{}/api/library", self.base)).json(&json!({ "action": "delete_song", "id": id })).send().await;
            if sent.is_ok_and(|response| response.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub supported: bool,
    /// running, starting, stopped, no_models
    pub state: &'static str,
    pub model: String,
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(runtime: Runtime) -> (Option<&'static str>, Option<&'static str>) {
        (best(runtime), largest(runtime))
    }

    #[test]
    fn suggestions_follow_the_hardware() {
        let mac = |ram, large| Runtime::Mlx { ram, large };
        let rtx = |vram, series| Runtime::Nvidia { vram, series };
        assert_eq!(pick(mac(16.0, false)), (Some("ace-4bit"), Some("ace-8bit")));
        assert_eq!(pick(mac(24.0, false)), (Some("ace-8bit"), Some("ace-16bit")));
        assert_eq!(pick(mac(64.0, true)), (Some("ace-16bit"), Some("ace-16bit")));
        assert_eq!(pick(rtx(8.0, 30)), (Some("ace-4bit"), Some("ace-8bit")));
        assert_eq!(pick(rtx(8.0, 40)), (Some("ace-fp8"), Some("ace-8bit")));
        assert_eq!(pick(rtx(8.0, 50)), (Some("ace-mxfp8"), Some("ace-8bit")));
        assert_eq!(pick(rtx(12.0, 40)), (Some("ace-8bit"), Some("ace-16bit")));
        assert_eq!(pick(rtx(24.0, 40)), (Some("ace-16bit"), Some("ace-16bit")));
        assert_eq!(pick(rtx(2.0, 0)), (None, None));
        assert_eq!(pick(Runtime::Unknown), (None, None));
        assert!(problem("ace-fp8", mac(64.0, true)).unwrap().0);
        assert!(!problem("ace-16bit", mac(16.0, false)).unwrap().0);
        assert_eq!(rtx_series("NVIDIA GeForce RTX 5060 Laptop GPU"), 50);
        assert_eq!(rtx_series("NVIDIA RTX 4000 Ada Generation"), 0);
    }

    #[test]
    fn deleting_one_precision_keeps_what_the_other_needs() {
        let dir = std::env::temp_dir().join(format!("cadenza-ace-{}", std::process::id()));
        let mac = Runtime::Mlx { ram: 32.0, large: false };
        let root = models_root(&dir);
        for folder in ["lm-mlx-4bit", "lm-mlx-8bit", "dit", "decoder", "drafter"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for id in ["ace-4bit", "ace-8bit"] {
            std::fs::write(marker(id, &root), b"").unwrap();
        }
        delete("ace-4bit", &dir, mac).unwrap();
        assert!(!root.join("lm-mlx-4bit").exists() && root.join("lm-mlx-8bit").exists() && root.join("dit").exists());
        delete("ace-8bit", &dir, mac).unwrap();
        assert!(!root.join("lm-mlx-8bit").exists() && !root.join("dit").exists() && !root.join("drafter").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    /// CADENZA_ACE_DIR holds `data` and `cache` folders to install into (its
    /// `data/models/ace` may already hold the weights).
    #[tokio::test]
    #[ignore = "downloads and runs the real model"]
    async fn installs_and_sings() {
        let dir = PathBuf::from(std::env::var("CADENZA_ACE_DIR").unwrap());
        let (models, tools, cache) = (dir.join("data/models"), dir.join("data/runtime"), std::env::var("CADENZA_ACE_CACHE").map_or(dir.join("cache"), PathBuf::from));
        let runtime = crate::system::ace_runtime();
        let id = std::env::var("CADENZA_ACE_MODEL").unwrap_or("ace-4bit".into());
        let started = Instant::now();
        let last = std::cell::Cell::new("");
        install(|p| if last.replace(p.state) != p.state { println!("{:>4}s {} {}/{}", started.elapsed().as_secs(), p.state, p.downloaded, p.total) }, &id, runtime, &models, &tools, &cache, &AtomicBool::new(false)).await.unwrap();
        assert!(installed(&id, &models, &tools, runtime));
        println!("{:>4}s installed", started.elapsed().as_secs());
        let mut child = serve(&id, runtime, &models, &tools, &cache).unwrap().stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let client = Client::default();
        client.wait_ready(Duration::from_secs(600), || matches!(child.try_wait(), Ok(None))).await.unwrap();
        println!("{:>4}s ready", started.elapsed().as_secs());
        let body = json!({ "caption": "Warm acoustic folk, female voice, fingerpicked guitar", "lyrics": "[Verse]\nMorning light on the garden wall\nCoffee steam and a robin's call", "duration": 20, "abc": true, "seed": 7 });
        // Cancelling must leave the service able to sing the next one.
        let polls = std::cell::Cell::new(0);
        let cancelled = client.sing(&body, false, || polls.replace(polls.get() + 1) > 8, |_| {}).await.unwrap();
        assert!(cancelled.is_none());
        println!("{:>4}s cancelled", started.elapsed().as_secs());
        let song = client.sing(&body, false, || false, |follow| println!("{:>4}s {} | {}", started.elapsed().as_secs(), follow.stage, follow.detail)).await.unwrap().unwrap();
        println!("{:>4}s song {:.1}s, {} bytes, score {} chars", started.elapsed().as_secs(), song.seconds, song.audio.len(), song.abc.len());
        std::fs::write(dir.join("song.mp3"), &song.audio).unwrap();
        assert!((15.0..25.0).contains(&song.seconds) && !song.abc.is_empty());
        let left = Client::json(client.http.get(format!("{}/api/sessions", client.base)).send().await.unwrap()).await.unwrap();
        assert_eq!(left["sessions"].as_array().unwrap().len(), 0);
        let stopping = Instant::now();
        request_shutdown();
        while matches!(child.try_wait(), Ok(None)) && stopping.elapsed() < Duration::from_secs(30) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("stopped in {:.1}s", stopping.elapsed().as_secs_f64());
        assert!(matches!(child.try_wait(), Ok(Some(_))));
    }

    #[test]
    fn follows_the_events_of_a_song() {
        let mut follow = Follow::default();
        for event in [
            json!({"event": "lm_progress", "stage": "plan", "tokens": 1, "seq": 3}),
            json!({"event": "metadata", "metadata": {"bpm": 176, "keyscale": "D major", "duration": 136}, "seq": 21}),
        ] {
            follow.read(&event);
        }
        assert_eq!((follow.stage, follow.detail.as_str()), ("Composing", "176 BPM, D major"));
        // The score grows message by message and may end without a final one.
        follow.read(&json!({"event": "abc", "text": "X:1\nK:D", "seq": 50}));
        follow.read(&json!({"event": "abc", "text": "X:1\nK:D\nD4|", "seq": 51}));
        assert_eq!(follow.abc, "X:1\nK:D\nD4|");
        follow.read(&json!({"event": "lm_progress", "stage": "music", "tokens": 1500, "seq": 60}));
        assert_eq!(follow.detail, "1:00 of music written");
        follow.read(&json!({"event": "stage_end", "stage": "music", "tokens": 3400, "seq": 90}));
        follow.read(&json!({"event": "dit", "start": 512, "end": 1280, "seq": 97}));
        assert_eq!((follow.stage, follow.detail.as_str()), ("Singing & playing", "0:51 of 2:16"));
        follow.read(&json!({"event": "status", "status": "complete", "samples": 6545280, "seq": 115}));
        assert_eq!((follow.samples, follow.since), (6545280, 115));
    }
}
