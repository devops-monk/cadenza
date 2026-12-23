//! ACE-Step 1.5, an optional music engine (MIT, songs may be sold).
//!
//! It runs through acestep.cpp's `ace-server`. Nothing of it ships with
//! Cadenza: the program and the models arrive only when the user asks for
//! them in Models. Each size is a set of files, and sizes share files.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::catalog::{Item, Kind};
use crate::downloads::{self, Progress};

pub const PORT: u16 = 18091;
pub const MAX_SECONDS: f32 = 600.0;

const REPO: &str = "Serveurperso/ACE-Step-1.5-GGUF";
const REV: &str = "666ac70204440867d8c01ba4b119cc79c95b370a";
const EXECUTABLE: &str = if cfg!(windows) { "ace-server.exe" } else { "ace-server" };

struct File {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

const EMBEDDING: File = File { name: "Qwen3-Embedding-0.6B-Q8_0.gguf", bytes: 784_144_960, sha256: "972f23255e46adfe744a0eb9a0039f3c63988f65753b0968d776e8b27168c321" };
const VAE: File = File { name: "vae-BF16.gguf", bytes: 337_420_928, sha256: "0599862ac5d15cd308e1d2e368373aea6c02e25ebd1737ad4a4562a0901b0ef8" };
const LM_SMALL: File = File { name: "acestep-5Hz-lm-0.6B-Q8_0.gguf", bytes: 709_846_656, sha256: "bdaf9e292d4470f31c19cafeaca1b74936a114667e3a85e5d33b65247e9908ec" };
const LM_LARGE: File = File { name: "acestep-5Hz-lm-4B-Q8_0.gguf", bytes: 4_457_323_648, sha256: "972f91147a167f0c041f1b158d67985a82c0f6a852e68cdf70e46030cf08b1bc" };
const LM_FULL: File = File { name: "acestep-5Hz-lm-4B-BF16.gguf", bytes: 8_384_454_592, sha256: "9fca9915919a1108da33d8d98fbe6c1a07bfee101d27098416650dcbde037b72" };
const TURBO: File = File { name: "acestep-v15-turbo-Q8_0.gguf", bytes: 2_549_528_000, sha256: "288f708a61cfc241013a98a62f98ba331f83fe34d0d3559acdd9b0f6a2f7cd6b" };
const XL: File = File { name: "acestep-v15-xl-turbo-Q8_0.gguf", bytes: 5_305_828_736, sha256: "4f1044fb646374fb5730e10f64325766883eb2fc02a643c1b403f2d61f39dc19" };
const XL_FULL: File = File { name: "acestep-v15-xl-turbo-BF16.gguf", bytes: 9_978_530_816, sha256: "10d445a71653a8fef9a16a8457d9fb66da432ac500b357cce028f36c489c1b63" };

/// From the lightest to the heaviest.
pub const IDS: [&str; 4] = ["step-light", "step-standard", "step-xl", "step-xl-full"];

/// Memory each size asks for: its largest file works alone, beside the system.
pub fn ram_gb(id: &str) -> u32 {
    match id {
        "step-light" => 8,
        "step-standard" => 16,
        "step-xl" => 24,
        _ => 32,
    }
}

/// The size to suggest for this much memory, on the card when there is one.
pub fn best(ram: f64, vram: f64) -> &'static str {
    let have = if vram > 0.0 { vram * 2.0 } else { ram };
    IDS.iter().rev().find(|id| ram_gb(id) as f64 <= have + 1.0).copied().unwrap_or(IDS[0])
}

/// The planner and the renderer of one size.
fn pair(id: &str) -> Option<(&'static File, &'static File)> {
    Some(match id {
        "step-light" => (&LM_SMALL, &TURBO),
        "step-standard" => (&LM_LARGE, &TURBO),
        "step-xl" => (&LM_LARGE, &XL),
        "step-xl-full" => (&LM_FULL, &XL_FULL),
        _ => return None,
    })
}

fn files(id: &str) -> Vec<&'static File> {
    pair(id).map(|(lm, dit)| vec![lm, dit, &EMBEDDING, &VAE]).unwrap_or_default()
}

pub fn bytes(id: &str) -> u64 {
    files(id).iter().map(|file| file.bytes).sum()
}

pub fn root(models_dir: &Path) -> PathBuf {
    models_dir.join("step")
}

fn home(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("step")
}

fn whole(file: &File, root: &Path) -> bool {
    std::fs::metadata(root.join(file.name)).is_ok_and(|meta| meta.len() == file.bytes)
}

pub fn program(runtime_dir: &Path) -> Option<PathBuf> {
    let path = home(runtime_dir).join(EXECUTABLE);
    path.is_file().then_some(path)
}

pub fn installed(id: &str, models_dir: &Path, runtime_dir: &Path) -> bool {
    let files = files(id);
    !files.is_empty() && program(runtime_dir).is_some() && files.iter().all(|file| whole(file, &root(models_dir)))
}

/// Bytes of this size already on disk, finished or not.
pub fn held(id: &str, models_dir: &Path) -> u64 {
    let root = root(models_dir);
    let size = |name: &str| std::fs::metadata(root.join(name)).map(|meta| meta.len()).unwrap_or(0);
    files(id).iter().map(|file| size(file.name).max(size(&format!("{}.part", file.name))).min(file.bytes)).sum()
}

/// Deletes one size, keeping the files another complete size still needs.
pub fn delete(id: &str, models_dir: &Path) -> Result<()> {
    let root = root(models_dir);
    let kept: Vec<&str> = IDS.iter().filter(|other| **other != id).map(|other| files(other)).filter(|files| files.iter().all(|file| whole(file, &root))).flatten().map(|file| file.name).collect();
    for file in files(id).into_iter().filter(|file| !kept.contains(&file.name)) {
        for name in [file.name.to_string(), format!("{}.part", file.name)] {
            let path = root.join(name);
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

pub fn delete_runtime(runtime_dir: &Path) -> Result<()> {
    let home = home(runtime_dir);
    if home.exists() {
        std::fs::remove_dir_all(home)?;
    }
    Ok(())
}

/// Fetches the program, then each missing file, as one download.
pub async fn install(report: impl Fn(Progress), item: &Item, engine: Option<Item>, models_dir: &Path, runtime_dir: &Path, cancel: &AtomicBool) -> Result<()> {
    let tell = |state: &'static str, downloaded: u64, rate: f64| report(Progress { id: item.id.into(), state, downloaded, total: item.bytes, bytes_per_sec: rate, error: None });
    if program(runtime_dir).is_none() {
        let engine = engine.context("the ACE-Step program is not available for this computer yet")?;
        downloads::fetch(&engine, runtime_dir, cancel, |_, _, rate| tell("running", 0, rate.unwrap_or(0.0))).await?;
        let (archive, target) = (runtime_dir.join(engine.filename), home(runtime_dir));
        let packed = archive.clone();
        tokio::task::spawn_blocking(move || downloads::unpack(&packed, &target)).await??;
        let _ = tokio::fs::remove_file(&archive).await;
        if program(runtime_dir).is_none() {
            bail!("the ACE-Step archive holds no {EXECUTABLE}");
        }
    }
    let root = root(models_dir);
    let mut before = 0;
    for file in files(item.id) {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        if !whole(file, &root) {
            let part = Item {
                kind: Kind::Step,
                filename: file.name,
                url: format!("https://huggingface.co/{REPO}/resolve/{REV}/{}?download=true", file.name),
                bytes: file.bytes,
                sha256: Some(file.sha256),
                ..item.clone()
            };
            downloads::fetch(&part, &root, cancel, |done, _, rate| match rate {
                Some(rate) => tell("running", before + done, rate),
                None => tell("verifying", before + done, 0.0),
            })
            .await?;
        }
        before += file.bytes;
    }
    Ok(())
}

pub fn serve(models_dir: &Path, runtime_dir: &Path) -> Result<Command> {
    let program = program(runtime_dir).ok_or_else(|| anyhow!("ACE-Step is not installed yet: open Models"))?;
    let mut command = Command::new(program);
    command.args(["--host", "127.0.0.1", "--port", &PORT.to_string(), "--models"]).arg(root(models_dir)).current_dir(home(runtime_dir));
    Ok(command)
}

/// The language code ACE-Step knows, or nothing to let it listen for itself.
pub fn language(name: &str) -> &'static str {
    match name.trim().to_lowercase().as_str() {
        "english" => "en",
        "hindi" | "hinglish" => "hi",
        "punjabi" => "pa",
        "urdu" => "ur",
        "bengali" | "bangla" => "bn",
        "tamil" => "ta",
        "telugu" => "te",
        "nepali" => "ne",
        "sanskrit" => "sa",
        "spanish" => "es",
        "french" => "fr",
        "german" => "de",
        "italian" => "it",
        "portuguese" => "pt",
        "japanese" => "ja",
        "korean" => "ko",
        "chinese" | "mandarin" => "zh",
        "cantonese" => "yue",
        "arabic" => "ar",
        "russian" => "ru",
        "turkish" => "tr",
        _ => "",
    }
}

pub struct Song {
    pub audio: Vec<u8>,
    pub format: &'static str,
    /// The request with everything the planner filled in, for a variation.
    pub plan: Value,
}

/// The first audio part of a multipart reply. The rest is raw latents, so the
/// end is the first boundary after the audio.
fn first_audio(body: &[u8], content_type: &str) -> Option<Vec<u8>> {
    let boundary = content_type.split("boundary=").nth(1)?.split(';').next()?.trim().trim_matches('"');
    let find = |from: usize, what: &[u8]| body.get(from..)?.windows(what.len()).position(|window| window == what).map(|at| at + from);
    let start = find(0, format!("--{boundary}\r\n").as_bytes())?;
    let head = find(start, b"\r\n\r\n")?;
    if !String::from_utf8_lossy(&body[start..head]).to_lowercase().contains("content-type: audio/") {
        return None;
    }
    let end = find(head + 4, format!("\r\n--{boundary}").as_bytes())?;
    Some(body[head + 4..end].to_vec())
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
            bail!("ACE-Step: {status}: {}", value["error"].as_str().unwrap_or(&body));
        }
        Ok(value)
    }

    pub async fn wait_ready(&self, timeout: Duration, mut alive: impl FnMut() -> bool) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !alive() {
                bail!("ACE-Step exited while starting");
            }
            if self.http.get(format!("{}/health", self.base)).timeout(Duration::from_secs(3)).send().await.is_ok_and(|response| response.status().is_success()) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        bail!("ACE-Step did not become ready within {} s", timeout.as_secs())
    }

    /// Runs one job to its end. `Ok(None)` when it was cancelled.
    async fn job(&self, path: &str, body: &Value, cancelled: &mut impl FnMut() -> bool) -> Result<Option<reqwest::Response>> {
        let created = Self::json(self.http.post(format!("{}{path}", self.base)).json(body).send().await?).await?;
        let id = created["id"].as_str().context("ACE-Step returned no job id")?;
        let job = format!("{}/job?id={id}", self.base);
        let mut misses = 0;
        loop {
            if cancelled() {
                let _ = self.http.post(format!("{job}&cancel=1")).timeout(Duration::from_secs(5)).send().await;
                return Ok(None);
            }
            match async { Self::json(self.http.get(&job).timeout(Duration::from_secs(20)).send().await?).await }.await {
                Ok(state) => {
                    misses = 0;
                    match state["status"].as_str().unwrap_or_default() {
                        "done" => break,
                        "failed" => bail!("ACE-Step could not finish this song (see the engine log)"),
                        "cancelled" => return Ok(None),
                        _ => {}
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
        }
        let response = self.http.get(format!("{job}&result=1")).send().await?;
        if !response.status().is_success() {
            bail!("ACE-Step could not hand over its result: {}", response.text().await.unwrap_or_default());
        }
        Ok(Some(response))
    }

    /// Plans the song, unless `body` already carries a plan, then renders it.
    pub async fn sing(&self, id: &str, body: &Value, mut cancelled: impl FnMut() -> bool, mut report: impl FnMut(&'static str)) -> Result<Option<Song>> {
        let (lm, dit) = pair(id).context("unknown ACE-Step size")?;
        let mut plan = body.clone();
        plan["lm_model"] = json!(lm.name);
        plan["synth_model"] = json!(dit.name);
        if plan["audio_codes"].as_str().unwrap_or_default().is_empty() {
            report("Composing");
            let Some(response) = self.job("/lm", &plan, &mut cancelled).await? else { return Ok(None) };
            plan = Self::json(response).await?.get(0).cloned().context("ACE-Step planned no song")?;
            // The planner decides neither of these.
            for key in ["seed", "output_format", "mp3_bitrate", "lm_model", "synth_model"] {
                if let Some(value) = body.get(key) {
                    plan[key] = value.clone();
                }
            }
            plan["synth_model"] = json!(dit.name);
        }
        report("Singing & playing");
        let Some(response) = self.job("/synth", &plan, &mut cancelled).await? else { return Ok(None) };
        let kind = response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or_default().to_string();
        let audio = first_audio(&response.bytes().await?, &kind).context("ACE-Step returned no audio")?;
        let format = if body["output_format"].as_str().unwrap_or_default().starts_with("wav") { "wav" } else { "mp3" };
        Ok(Some(Song { audio, format, plan }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path, id: &str) {
        std::fs::create_dir_all(root).unwrap();
        for file in files(id) {
            std::fs::File::create(root.join(file.name)).unwrap().set_len(file.bytes).unwrap();
        }
    }

    #[test]
    fn deleting_a_size_keeps_shared_files() {
        let models = std::env::temp_dir().join(format!("cadenza-step-{}", uuid::Uuid::new_v4()));
        fake(&root(&models), "step-light");
        fake(&root(&models), "step-standard");
        delete("step-standard", &models).unwrap();
        assert_eq!(held("step-light", &models), bytes("step-light"));
        assert!(!root(&models).join(LM_LARGE.name).exists());
        delete("step-light", &models).unwrap();
        assert_eq!(held("step-light", &models), 0);
        std::fs::remove_dir_all(models).unwrap();
    }

    #[test]
    fn takes_the_audio_out_of_a_reply() {
        let body = b"--b\r\nContent-Type: audio/mpeg\r\n\r\nID3\r\n\x00song\r\n--b\r\nContent-Type: application/octet-stream\r\n\r\n\x01\x02\r\n--b--\r\n";
        assert_eq!(first_audio(body, "multipart/mixed; boundary=b").unwrap(), b"ID3\r\n\x00song");
        assert!(first_audio(body, "audio/mpeg").is_none());
        assert!(first_audio(b"--b\r\nContent-Type: application/json\r\n\r\n{}\r\n--b--", "multipart/mixed; boundary=b").is_none());
    }

    /// Real songs with a downloaded size. CADENZA_STEP names a folder with
    /// `runtime/step/ace-server` and `models/step`.
    #[tokio::test]
    #[ignore = "needs the ACE-Step program and models"]
    async fn sings_varies_and_cancels() {
        let base = PathBuf::from(std::env::var("CADENZA_STEP").unwrap());
        let (models, runtime) = (base.join("models"), base.join("runtime"));
        assert!(installed("step-standard", &models, &runtime));
        let mut server = serve(&models, &runtime).unwrap().spawn().unwrap();
        let client = Client::default();
        let result = async {
            client.wait_ready(Duration::from_secs(60), || true).await?;
            let body = json!({ "caption": "bright pop, female vocals, piano", "lyrics": "[Verse]\nMorning light on the window\nI am coming home", "duration": 20, "vocal_language": "en", "seed": 5, "output_format": "mp3", "mp3_bitrate": 192 });
            let mut stages = Vec::new();
            let song = client.sing("step-standard", &body, || false, |stage| stages.push(stage)).await?.context("cancelled")?;
            anyhow::ensure!(song.audio.len() > 200_000 && stages == ["Composing", "Singing & playing"], "{} bytes, {stages:?}", song.audio.len());
            let mut again = song.plan.clone();
            again["seed"] = json!(6);
            stages.clear();
            let other = client.sing("step-standard", &again, || false, |stage| stages.push(stage)).await?.context("cancelled")?;
            anyhow::ensure!(other.audio != song.audio && stages == ["Singing & playing"], "a variation keeps the plan");
            let began = Instant::now();
            let none = client.sing("step-standard", &body, || began.elapsed().as_secs() > 8, |_| {}).await?;
            anyhow::ensure!(none.is_none() && began.elapsed().as_secs() < 15, "cancel took {:?}", began.elapsed());
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let _ = server.kill();
        let _ = server.wait();
        result.unwrap();
    }

    /// The real download of the program, unpacked and started. The models are
    /// taken from CADENZA_STEP, so only the program is fetched.
    #[tokio::test]
    #[ignore = "downloads the ACE-Step program"]
    async fn downloads_its_program() {
        let runtime = std::env::temp_dir().join(format!("cadenza step {}", uuid::Uuid::new_v4()));
        let models = PathBuf::from(std::env::var("CADENZA_STEP").unwrap()).join("models");
        let item = crate::catalog::find("step-standard").unwrap();
        install(|_| {}, &item, crate::catalog::step_program(), &models, &runtime, &AtomicBool::new(false)).await.unwrap();
        assert!(installed("step-standard", &models, &runtime));
        let help = Command::new(program(&runtime).unwrap()).arg("--help").output().unwrap();
        assert!(String::from_utf8_lossy(&[help.stdout, help.stderr].concat()).contains("--models"));
        std::fs::remove_dir_all(runtime).unwrap();
    }
}
