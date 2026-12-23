//! The generation pipeline: write → start engine → compose & sing → save.
//!
//! Jobs run one at a time (the engine has one worker and the language model
//! and the engine share memory); later jobs wait as "queued". Every change
//! of a job is sent to the UI as a `job` event.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::choose::{self, Choice, Engine, Ready};
use crate::library::{self, Track};
use crate::settings::{LlmProvider, Settings};
use crate::songwriter::{self, Brief, Written};
use crate::styles;
use crate::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    /// queued, running, done, error, cancelled
    pub state: String,
    pub stage: String,
    pub detail: String,
    pub started_at: i64,
    pub error: Option<String>,
    pub track_ids: Vec<String>,
    /// The engine's name once it is chosen.
    pub engine: String,
    /// The other computer that makes it, or "".
    #[serde(default)]
    pub place: String,
    /// It came from another computer.
    #[serde(default)]
    pub remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongRequest {
    pub description: String,
    #[serde(default)]
    pub lyrics: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub style: String,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub language: String,
    #[serde(default = "default_duration")]
    pub duration: f32,
    #[serde(default = "default_cot")]
    pub cot: String,
    #[serde(default = "default_steps")]
    pub steps: u32,
    #[serde(default)]
    pub lm_seed: Option<i64>,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default = "one")]
    pub variations: u32,
    #[serde(default)]
    pub temperature: Option<f32>,
    /// A genre preset (styles.rs), "" for none.
    #[serde(default)]
    pub preset: String,
    /// Text guidance on the semantic stage; None keeps the protocol value.
    #[serde(default)]
    pub cfg_scale: Option<f32>,
    /// Steer a planned score: varied chords, sections in lyric order.
    #[serde(default = "yes")]
    pub guide_score: bool,
    /// Remakes: the recording the new version is made from.
    #[serde(default)]
    pub cover_audio: Option<String>,
    /// "cover": its melody sung again in a new style and words.
    /// "continue": the new song starts with a section of it and goes on.
    #[serde(default = "default_remake")]
    pub remake: String,
    #[serde(default)]
    pub melody_only: bool,
    /// The section a "continue" remake starts with, in seconds; -1 is the end.
    #[serde(default)]
    pub source_start: f32,
    #[serde(default = "minus_one")]
    pub source_end: f32,
    /// Variations: the track whose composition is re-rendered.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// "auto", "ace", "step", "yue2", or "" for the one in Settings.
    #[serde(default)]
    pub engine: String,
    /// For commercial use; without it, what Settings says.
    #[serde(default)]
    pub commercial: Option<bool>,
    /// "here", "remote", or "" for the one in Settings.
    #[serde(default)]
    pub place: String,
    /// The track of a variation, when it lives on another computer.
    #[serde(default)]
    pub parent: Option<Box<Track>>,
    /// The other computer's choice of file.
    #[serde(default)]
    pub output_format: Option<String>,
    #[serde(default)]
    pub mp3_bitrate: Option<u32>,
    #[serde(default)]
    pub remote: bool,
}

fn default_duration() -> f32 { 180.0 }
fn default_cot() -> String { "full".into() }
fn default_steps() -> u32 { 32 }
fn one() -> u32 { 1 }
fn yes() -> bool { true }
fn default_remake() -> String { "cover".into() }
fn minus_one() -> f32 { -1.0 }

impl SongRequest {
    pub fn continues(&self) -> bool {
        self.cover_audio.is_some() && self.remake == "continue"
    }

    fn kind(&self) -> &'static str {
        if self.parent_id.is_some() {
            "variation"
        } else if self.continues() {
            "remix"
        } else if self.cover_audio.is_some() {
            "cover"
        } else {
            "song"
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn random_seed() -> i64 {
    (uuid::Uuid::new_v4().as_u128() as u64 >> 33) as i64
}

fn update(app: &AppHandle, id: &str, change: impl FnOnce(&mut Job)) {
    let state = app.state::<AppState>();
    let mut jobs = state.jobs.lock().unwrap();
    if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
        change(job);
        let _ = app.emit("job", job.clone());
    }
}

fn stage(app: &AppHandle, id: &str, stage: &str, detail: &str) {
    update(app, id, |job| {
        // A job cancelled before its first stage stays cancelled; it stops at its next check.
        if job.state == "cancelled" {
            return;
        }
        job.state = "running".into();
        job.stage = stage.into();
        job.detail = detail.into();
    });
}

pub fn submit(app: AppHandle, request: SongRequest) -> Job {
    let kind = request.kind();
    let job = Job {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.into(),
        title: if request.title.trim().is_empty() { songwriter::fallback_title(&request.description) } else { request.title.trim().into() },
        description: request.description.clone(),
        state: "queued".into(),
        stage: "Waiting for the previous song".into(),
        detail: String::new(),
        started_at: now_ms(),
        error: None,
        track_ids: Vec::new(),
        engine: String::new(),
        place: if goes_remote(&app.state::<AppState>().settings(), &request) { app.state::<AppState>().settings().remote_name } else { String::new() },
        remote: request.remote,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let state = app.state::<AppState>();
        state.jobs.lock().unwrap().insert(0, job.clone());
        state.cancels.lock().unwrap().insert(job.id.clone(), cancel.clone());
    }
    let _ = app.emit("job", job.clone());
    let id = job.id.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        // The other computer has a queue of its own.
        let away = goes_remote(&state.settings(), &request);
        let _turn = if away { None } else { Some(state.pipeline.lock().await) };
        if cancel.load(Ordering::SeqCst) {
            update(&app, &id, |job| job.state = "cancelled".into());
            return;
        }
        update(&app, &id, |job| job.started_at = now_ms());
        let result = if away { run_remote(&app, &id, request, &cancel).await } else { run(&app, &id, request, &cancel).await };
        match result {
            Ok(track_ids) => update(&app, &id, |job| {
                job.state = "done".into();
                job.stage = "Done".into();
                job.detail.clear();
                job.track_ids = track_ids;
            }),
            Err(_) if cancel.load(Ordering::SeqCst) => update(&app, &id, |job| {
                job.state = "cancelled".into();
                job.stage = "Cancelled".into();
            }),
            Err(error) => update(&app, &id, |job| {
                job.state = "error".into();
                job.stage = "Failed".into();
                job.error = Some(format!("{error:#}"));
            }),
        }
        state.cancels.lock().unwrap().remove(&id);
    });
    job
}

/// Flags the job and answers with its state as it now stands, so the UI never
/// keeps a stale card: a queued job is cancelled on the spot, a running one
/// stops at its next poll, a finished one is returned as it is.
pub fn cancel(app: &AppHandle, id: &str) -> Option<Job> {
    let state = app.state::<AppState>();
    let flag = state.cancels.lock().unwrap().get(id).cloned();
    if let Some(flag) = flag {
        flag.store(true, Ordering::SeqCst);
    }
    update(app, id, |job| match job.state.as_str() {
        "queued" => {
            job.state = "cancelled".into();
            job.stage = "Cancelled".into();
        }
        "running" => job.detail = "Cancelling…".into(),
        _ => {}
    });
    let job = state.jobs.lock().unwrap().iter().find(|job| job.id == id).cloned();
    job
}

/// Whether the other computer makes this song. Remakes stay with the recording.
pub fn goes_remote(settings: &Settings, request: &SongRequest) -> bool {
    !settings.remote_code.is_empty() && request.cover_audio.is_none() && !request.remote && match request.place.as_str() {
        "here" => false,
        "remote" => true,
        _ => settings.use_remote,
    }
}

/// Has the other computer make the song, then takes it into this library.
async fn run_remote(app: &AppHandle, id: &str, mut request: SongRequest, cancel: &AtomicBool) -> Result<Vec<String>> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    let client = crate::remote::Client::new(&settings.remote_code)?;
    stage(app, id, "Connecting", &settings.remote_name);
    if let Some(parent) = &request.parent_id {
        let parent = state.library.lock().unwrap().get(parent).cloned().context("the original track is gone")?;
        request.parent = Some(Box::new(parent));
    }
    request.output_format = Some(settings.output_format.clone());
    request.mp3_bitrate = Some(settings.mp3_bitrate);
    if request.engine.is_empty() {
        request.engine = settings.engine.clone();
    }
    request.commercial = request.commercial.or(Some(settings.commercial));
    let job = cancellable(cancel, client.create(&request)).await?;
    let done = client.wait(&job.id, || cancel.load(Ordering::SeqCst), |theirs| {
        let waiting = theirs.state == "queued";
        update(app, id, |job| {
            if job.state == "running" && !cancel.load(Ordering::SeqCst) {
                job.title = theirs.title.clone();
                job.engine = theirs.engine.clone();
                job.stage = if waiting { "Waiting for its turn".into() } else { theirs.stage.clone() };
                job.detail = if waiting { String::new() } else { theirs.detail.clone() };
            }
        });
    });
    let Some(done) = done.await? else { bail!("cancelled") };
    let mut ids = Vec::new();
    for index in 0..done.track_ids.len() {
        stage(app, id, "Fetching the song", "");
        let (track, audio) = client.track(&done.id, index).await?;
        let track_id = uuid::Uuid::new_v4().to_string();
        let format = if track.format.starts_with("wav") { "wav" } else { "mp3" };
        let file = format!("{}-{}.{}", &track_id[..8], library::safe_name(&track.title), library::extension(format));
        {
            let mut library = state.library.lock().unwrap();
            std::fs::write(library.dir.join(&file), &audio)?;
            library.add(Track { id: track_id.clone(), file, format: format.into(), description: request.description.clone(), favorite: false, cover: false, parent_id: request.parent_id.clone(), created_at: chrono::Local::now().to_rfc3339(), ..track })?;
        }
        let _ = app.emit("library", ());
        ids.push(track_id);
    }
    // Only now, with every song saved here, does the other computer let go.
    client.finished(&done.id).await;
    Ok(ids)
}

/// The track a variation starts from: here, or brought by another computer.
fn parent_of(app: &AppHandle, request: &SongRequest) -> Option<Track> {
    if let Some(track) = &request.parent {
        return Some((**track).clone());
    }
    let id = request.parent_id.as_ref()?;
    app.state::<AppState>().library.lock().unwrap().get(id).cloned()
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        bail!("cancelled");
    }
    Ok(())
}

/// Runs a step that has no cancel point of its own (a model loading, a
/// language model writing) and abandons it as soon as the job is cancelled.
async fn cancellable<T>(cancel: &AtomicBool, step: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    let watch = async {
        while !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        result = step => result,
        _ = watch => bail!("cancelled"),
    }
}

/// The language-model settings a job can use right now: the configured
/// provider, or Ollama when the built-in model is not downloaded but Ollama
/// is running with a model pulled - nothing to download in that case.
pub async fn resolve_llm(app: &AppHandle, settings: &Settings) -> Option<Settings> {
    match settings.llm_provider {
        LlmProvider::Builtin => {
            let state = app.state::<AppState>();
            if crate::llm::builtin_model_path(settings, &state.models_dir()).is_ok() && crate::llm::find_llama_server(&state.runtime_dir()).is_some() {
                return Some(settings.clone());
            }
            let models = crate::llm::ollama_models(&settings.ollama_url).await.ok()?;
            let model = models.iter().find(|name| **name == settings.ollama_model).or(models.first())?.clone();
            Some(Settings { llm_provider: LlmProvider::Ollama, ollama_model: model, ..settings.clone() })
        }
        LlmProvider::Ollama => (!settings.ollama_model.trim().is_empty()).then(|| settings.clone()),
        LlmProvider::OpenAi => (!settings.openai_url.trim().is_empty() && !settings.openai_model.trim().is_empty()).then(|| settings.clone()),
    }
}

/// Lyrics are written by a model unless the request brings them.
pub fn needs_writer(request: &SongRequest) -> bool {
    request.parent_id.is_none() && !request.instrumental && request.lyrics.trim().is_empty()
}

pub async fn ensure_llm(app: &AppHandle, settings: &Settings) -> Result<()> {
    if settings.llm_provider != LlmProvider::Builtin {
        return Ok(());
    }
    let state = app.state::<AppState>();
    let model = crate::llm::builtin_model_path(settings, &state.models_dir())?;
    let wait = state.llm.lock().unwrap().spawn(&state.runtime_dir(), &model)?;
    if wait {
        crate::llm::wait_ready(Duration::from_secs(900), || app.state::<AppState>().llm.lock().unwrap().running()).await?;
    }
    Ok(())
}

/// Which engines have their program and their models.
pub fn ready(app: &AppHandle) -> Ready {
    let state = app.state::<AppState>();
    let settings = state.settings();
    let models = state.models_dir();
    Ready {
        yue2: crate::engine::locate_executable(&settings, state.resource_dir.clone()).is_some() && crate::engine::model_files(&settings, &models).is_ok(),
        ace: crate::ace::supported() && crate::ace::installed(&settings.ace_model, &models, &state.runtime_dir(), crate::system::ace_runtime()),
        step: crate::step::installed(&settings.step_model, &models, &state.runtime_dir()),
    }
}

/// The engine for a request, or why the asked one cannot make it.
pub fn choose(app: &AppHandle, request: &SongRequest) -> std::result::Result<Choice, String> {
    let state = app.state::<AppState>();
    let parent = parent_of(app, request).map(|track| Engine::of_track(&track.engine));
    let settings = state.settings();
    choose::choose(request, &settings.engine, ready(app), parent, request.commercial.unwrap_or(settings.commercial))
}

/// Loads ACE Music, after making room: the engines never share memory.
pub async fn ensure_ace(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    state.engine.lock().unwrap().stop();
    state.step.lock().unwrap().stop();
    let command = crate::ace::serve(&settings.ace_model, crate::system::ace_runtime(), &state.models_dir(), &state.runtime_dir(), &state.cache_dir)?;
    let wait = state.ace.lock().unwrap().launch(app, command, settings.ace_fingerprint())?;
    let _ = app.emit("engine", ());
    if wait {
        let result = state.ace_client.wait_ready(Duration::from_secs(900), || app.state::<AppState>().ace.lock().unwrap().running()).await;
        settle(app, &state.ace, &result);
        result?;
    }
    Ok(())
}

/// Starts ACE-Step, which loads its models with the first song.
pub async fn ensure_step(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    state.engine.lock().unwrap().stop();
    state.ace.lock().unwrap().stop();
    let command = crate::step::serve(&state.models_dir(), &state.runtime_dir())?;
    let wait = state.step.lock().unwrap().launch(app, command, settings.step_fingerprint())?;
    let _ = app.emit("engine", ());
    if wait {
        let result = state.step_client.wait_ready(Duration::from_secs(120), || app.state::<AppState>().step.lock().unwrap().running()).await;
        settle(app, &state.step, &result);
        result?;
    }
    Ok(())
}

/// Records how a start went; a failed one is stopped and its log kept.
fn settle(app: &AppHandle, engine: &std::sync::Mutex<crate::engine::Engine>, result: &Result<()>) {
    {
        let mut engine = engine.lock().unwrap();
        match result {
            Ok(()) => engine.mark_ready(),
            Err(error) => {
                let tail = engine.log_tail(6).join("\n");
                engine.last_error = Some(format!("{error}\n{tail}"));
                engine.stop();
            }
        }
    }
    let _ = app.emit("engine", ());
}

pub async fn ensure_engine(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    state.ace.lock().unwrap().stop();
    state.step.lock().unwrap().stop();
    let settings = state.settings();
    let executable = crate::engine::locate_executable(&settings, state.resource_dir.clone())
        .context("the yue-server engine is not built yet: run scripts/build-engine.sh, or set its path in Settings")?;
    let wait = state.engine.lock().unwrap().spawn(app, &settings, &state.models_dir(), &executable)?;
    let _ = app.emit("engine", ());
    if wait {
        let result = state.client.wait_healthy(Duration::from_secs(600), || app.state::<AppState>().engine.lock().unwrap().running()).await;
        settle(app, &state.engine, &result);
        result?;
    }
    Ok(())
}

async fn run(app: &AppHandle, id: &str, request: SongRequest, cancel: &AtomicBool) -> Result<Vec<String>> {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    if let Some(format) = request.output_format.as_ref().filter(|format| ["mp3", "wav16", "wav24"].contains(&format.as_str())) {
        settings.output_format = format.clone();
    }
    if let Some(bitrate) = request.mp3_bitrate {
        settings.mp3_bitrate = bitrate.clamp(64, 320);
    }

    // A variation re-renders a stored composition with fresh noise.
    if request.parent_id.is_some() {
        let parent = parent_of(app, &request).context("the original track is gone")?;
        if parent.engine == "ace" {
            let written = Written { title: parent.title.clone(), style: parent.style.clone(), lyrics: parent.lyrics.clone() };
            let mut body = parent.replay.clone();
            if !body.is_object() {
                bail!("this track has no stored composition to re-render");
            }
            // The same score sung and played again; without one, a new take.
            if !parent.abc.is_empty() {
                body["score"] = json!(parent.abc);
            }
            body["seed"] = json!(request.seed.unwrap_or_else(random_seed));
            let request = SongRequest { instrumental: parent.instrumental, ..request.clone() };
            return sing_ace(app, id, &settings, body, &written, &request, "variation", Some(parent.id.clone()), cancel).await;
        }
        if parent.engine == "step" {
            let mut body = parent.replay.clone();
            if !body.is_object() {
                bail!("this track has no stored composition to re-render");
            }
            body["seed"] = json!(request.seed.unwrap_or_else(random_seed));
            let written = Written { title: parent.title.clone(), style: parent.style.clone(), lyrics: parent.lyrics.clone() };
            let request = SongRequest { instrumental: parent.instrumental, ..request.clone() };
            return sing_step(app, id, &settings, body, &written, &request, "variation", Some(parent.id.clone()), cancel).await;
        }
        if parent.replay.is_null() {
            bail!("this track has no stored composition to re-render");
        }
        let mut body = parent.replay.clone();
        body["seed"] = json!(request.seed.unwrap_or_else(random_seed));
        body["steps"] = json!(request.steps.max(1));
        body["synth_batch_size"] = json!(request.variations.clamp(1, 4));
        body["lm_batch_size"] = json!(1);
        body["output_format"] = json!(settings.output_format);
        body["mp3_bitrate"] = json!(settings.mp3_bitrate);
        let written = Written { title: parent.title.clone(), style: parent.style.clone(), lyrics: parent.lyrics.clone() };
        return sing(app, id, &settings, body, &written, &request, "variation", Some(parent.id.clone()), cancel).await;
    }

    // 1. Write what YuE2 reads.
    let has_lyrics = !request.lyrics.trim().is_empty() || request.instrumental;
    let has_style = !request.style.trim().is_empty();
    let written = if has_lyrics && has_style {
        Written {
            title: if request.title.trim().is_empty() { songwriter::fallback_title(&request.description) } else { request.title.trim().into() },
            style: request.style.trim().into(),
            lyrics: if request.instrumental { songwriter::INSTRUMENTAL_LYRICS.into() } else { songwriter::tidy_lyrics(&request.lyrics) },
        }
    } else if let Some(llm_settings) = resolve_llm(app, &settings).await {
        stage(app, id, "Writing lyrics", "Loading the language model");
        cancellable(cancel, ensure_llm(app, &llm_settings)).await?;
        stage(app, id, "Writing lyrics", "Choosing words, title and sound");
        let brief = Brief {
            description: &request.description,
            lyrics: &request.lyrics,
            title: &request.title,
            language: &request.language,
            instrumental: request.instrumental,
            duration: request.duration,
            preset: styles::find(&request.preset),
        };
        let mut written = cancellable(cancel, songwriter::write(&llm_settings, &brief)).await?;
        if has_style {
            written.style = request.style.trim().into();
        }
        written
    } else if has_lyrics {
        // No language model: the preset's tags, else the description itself.
        let style = match styles::find(&request.preset) {
            _ if has_style => request.style.trim().to_string(),
            Some(preset) => preset.tags.to_string(),
            None => request.description.trim().to_string(),
        };
        Written {
            title: if request.title.trim().is_empty() { songwriter::fallback_title(&request.description) } else { request.title.trim().into() },
            style,
            lyrics: if request.instrumental { songwriter::INSTRUMENTAL_LYRICS.into() } else { songwriter::tidy_lyrics(&request.lyrics) },
        }
    } else {
        bail!("to write lyrics from a description, download a language model (Models) or connect Ollama (Settings), or paste your own lyrics");
    };
    check(cancel)?;
    update(app, id, |job| job.title = written.title.clone());

    if settings.unload_llm_before_music {
        state.llm.lock().unwrap().stop();
    }

    // 2. Engine. The lyrics are known now, so their language and length count.
    let choice = choose(app, &SongRequest { lyrics: if request.instrumental { String::new() } else { written.lyrics.clone() }, style: written.style.clone(), ..request.clone() }).map_err(anyhow::Error::msg)?;
    update(app, id, |job| job.engine = choice.engine.name().into());
    // The chosen length is a wish: every line of the lyrics gets its time.
    let needed = if request.instrumental { 0.0 } else { songwriter::singing_time(&written.lyrics) };
    if choice.engine == Engine::Ace {
        let mut body = json!({
            "caption": written.style,
            "lyrics": if request.instrumental { "" } else { written.lyrics.as_str() },
            "duration": request.duration.max(needed).clamp(10.0, crate::ace::MAX_SECONDS),
            "abc": request.cot != "off",
            "seed": request.seed.unwrap_or_else(random_seed),
        });
        if let Some(temperature) = request.temperature {
            body["sampling"] = json!({ "music": { "temperature": temperature.clamp(0.1, 2.0) } });
        }
        return sing_ace(app, id, &settings, body, &written, &request, "song", None, cancel).await;
    }
    if choice.engine == Engine::Step {
        let mut body = json!({
            "caption": written.style,
            "lyrics": if request.instrumental { "[Instrumental]" } else { written.lyrics.as_str() },
            "duration": request.duration.max(needed).clamp(10.0, crate::step::MAX_SECONDS),
            "vocal_language": if request.instrumental { "" } else { crate::step::language(&request.language) },
            "seed": request.seed.unwrap_or_else(random_seed),
        });
        if let Some(temperature) = request.temperature {
            body["lm_temperature"] = json!(temperature.clamp(0.1, 2.0));
        }
        return sing_step(app, id, &settings, body, &written, &request, "song", None, cancel).await;
    }
    stage(app, id, "Starting the music engine", "Loading YuE2 into memory");
    cancellable(cancel, ensure_engine(app)).await?;

    // 3. Remakes: hear the recording first.
    let mut abc = String::new();
    let mut source_tokens = String::new();
    if let Some(path) = &request.cover_audio {
        let missing = crate::engine::remake_missing(&state.models_dir(), &request.remake);
        if !missing.is_empty() {
            bail!("remakes need the {} (Models → Remakes)", missing.iter().filter_map(|id| crate::catalog::find(id)).map(|item| item.label).collect::<Vec<_>>().join(" and "));
        }
        stage(app, id, "Listening to the recording", "Reading the audio");
        let path = std::path::PathBuf::from(path);
        let (audio, filename) = tokio::task::spawn_blocking(move || crate::audio::for_engine(&path)).await??;
        check(cancel)?;
        let job = if request.continues() {
            stage(app, id, "Listening to the recording", "Turning it into the codes YuE2 sings");
            state.client.tokenize(audio, filename).await?
        } else {
            stage(app, id, "Listening to the recording", "Transcribing its melody");
            state.client.transcribe(audio, filename, request.melody_only).await?
        };
        if !state.client.wait(&job, || cancel.load(Ordering::SeqCst)).await? {
            bail!("cancelled");
        }
        if request.continues() {
            source_tokens = state.client.codes(&job).await?;
        } else {
            abc = state.client.score(&job).await?;
        }
    }

    // YuE2 ends a song by itself and stops dead at its length, so it gets
    // room to spare, up to its 6 minutes. A small context has no such room.
    let small = settings.max_seq.is_some_and(|size| size < 12_000);
    let room = if request.instrumental || small { 0.0 } else { songwriter::singing_room(&written.lyrics).min(360.0) };
    let length = request.duration.max(room);
    let mut body = json!({
        "style": written.style,
        "lyrics": written.lyrics,
        "cot": if request.cover_audio.is_some() && !request.continues() { if request.melody_only { "melody" } else { "full" } } else { request.cot.as_str() },
        "duration": length.clamp(10.0, 600.0),
        "steps": request.steps.clamp(1, 200),
        "lm_seed": request.lm_seed.unwrap_or_else(random_seed),
        "seed": request.seed.unwrap_or_else(random_seed),
        "lm_batch_size": 1,
        "synth_batch_size": request.variations.clamp(1, 4),
        "output_format": settings.output_format,
        "mp3_bitrate": settings.mp3_bitrate,
    });
    if !abc.is_empty() {
        body["abc"] = json!(abc);
    }
    if !source_tokens.is_empty() {
        let start = request.source_start.max(0.0);
        // The engine stops a song at 6:00; the section leaves 20 s of that to write.
        let end = if request.source_end > start { request.source_end.min(start + 340.0) } else { -1.0 };
        body["source_tokens"] = json!(source_tokens);
        body["source_start"] = json!(start);
        body["source_end"] = json!(end);
        // The new song must outlast the section it starts with.
        if end > 0.0 {
            body["duration"] = json!(length.clamp(10.0, 600.0).max(end - start + room.max(20.0)).min(600.0));
        }
    }
    if let Some(temperature) = request.temperature {
        body["semantic_sampling"] = json!({ "temperature": temperature.clamp(0.1, 2.0) });
    }
    if let Some(cfg) = request.cfg_scale {
        body["cfg_scale"] = json!(cfg.clamp(1.0, 2.0));
    }
    // The model plans its own score here. Left alone it tends to loop one
    // chord progression all song; the engine's harmony pass varies the
    // chords and lays the sections out in the order the lyrics sing them.
    if request.guide_score && abc.is_empty() && source_tokens.is_empty() && body["cot"] != "off" {
        body["plan_retries"] = json!(4);
        let mut harmony = json!({ "strength": 4.0, "section_strength": 4.0 });
        let sections = styles::score_sections(&written.lyrics);
        if !sections.is_empty() {
            harmony["follow"] = json!(sections);
        }
        body["harmony"] = harmony;
    }
    let kind = request.kind();
    sing(app, id, &settings, body, &written, &request, kind, None, cancel).await
}

/// Makes the song with ACE-Step. Each variation of a new song is planned anew;
/// one of an existing song keeps its composition and is rendered again.
#[allow(clippy::too_many_arguments)]
async fn sing_step(app: &AppHandle, id: &str, settings: &Settings, mut body: Value, written: &Written, request: &SongRequest, kind: &str, parent_id: Option<String>, cancel: &AtomicBool) -> Result<Vec<String>> {
    let state = app.state::<AppState>();
    update(app, id, |job| job.engine = Engine::Step.name().into());
    stage(app, id, "Starting ACE-Step", "");
    cancellable(cancel, ensure_step(app)).await?;
    body["output_format"] = json!(settings.output_format);
    body["mp3_bitrate"] = json!(settings.mp3_bitrate);
    let count = request.variations.clamp(1, 4);
    let first_seed = body["seed"].as_i64().unwrap_or_else(random_seed);
    let mut ids = Vec::new();
    for index in 0..count {
        let which = if count > 1 { format!("Song {} of {count}", index + 1) } else { String::new() };
        let seed = first_seed + index as i64;
        body["seed"] = json!(seed);
        let song = state.step_client.sing(&settings.step_model, &body, || cancel.load(Ordering::SeqCst), |now| {
            if !cancel.load(Ordering::SeqCst) {
                stage(app, id, now, &which);
            }
        });
        let Some(song) = song.await? else { bail!("cancelled") };
        let track_id = uuid::Uuid::new_v4().to_string();
        let title = if count > 1 { format!("{} ({})", written.title, index + 1) } else { written.title.clone() };
        let file = format!("{}-{}.{}", &track_id[..8], library::safe_name(&title), library::extension(song.format));
        let mut library = state.library.lock().unwrap();
        std::fs::write(library.dir.join(&file), &song.audio)?;
        library.add(Track {
            id: track_id.clone(),
            title,
            kind: kind.into(),
            description: request.description.clone(),
            style: written.style.clone(),
            lyrics: written.lyrics.clone(),
            abc: String::new(),
            instrumental: request.instrumental,
            created_at: chrono::Local::now().to_rfc3339(),
            file,
            format: song.format.into(),
            duration: song.plan["duration"].as_f64().unwrap_or(request.duration as f64),
            favorite: false,
            cover: false,
            lm_seed: None,
            seed: Some(seed),
            parent_id: parent_id.clone(),
            engine: "step".into(),
            backbone: settings.step_model.clone(),
            replay: song.plan,
        })?;
        drop(library);
        let _ = app.emit("library", ());
        ids.push(track_id);
    }
    Ok(ids)
}

/// Makes the song with ACE Music, once per variation with the next seed.
#[allow(clippy::too_many_arguments)]
async fn sing_ace(app: &AppHandle, id: &str, settings: &Settings, mut body: Value, written: &Written, request: &SongRequest, kind: &str, parent_id: Option<String>, cancel: &AtomicBool) -> Result<Vec<String>> {
    let state = app.state::<AppState>();
    update(app, id, |job| job.engine = Engine::Ace.name().into());
    stage(app, id, "Starting ACE Music", "Loading its models, a minute or two");
    cancellable(cancel, ensure_ace(app)).await?;
    let wav = settings.output_format.starts_with("wav");
    let count = request.variations.clamp(1, 4);
    let first_seed = body["seed"].as_i64().unwrap_or_else(random_seed);
    let mut ids = Vec::new();
    for index in 0..count {
        let which = if count > 1 { format!("Song {} of {count}: ", index + 1) } else { String::new() };
        let seed = first_seed + index as i64;
        body["seed"] = json!(seed);
        stage(app, id, "Planning the song", which.trim_end_matches(": "));
        let song = state.ace_client.sing(&body, wav, || cancel.load(Ordering::SeqCst), |follow| {
            if !cancel.load(Ordering::SeqCst) && !follow.stage.is_empty() {
                stage(app, id, follow.stage, &format!("{which}{}", follow.detail));
            }
        });
        let Some(song) = song.await? else { bail!("cancelled") };
        let track_id = uuid::Uuid::new_v4().to_string();
        let title = if count > 1 { format!("{} ({})", written.title, index + 1) } else { written.title.clone() };
        let file = format!("{}-{}.{}", &track_id[..8], library::safe_name(&title), library::extension(song.format));
        let mut library = state.library.lock().unwrap();
        std::fs::write(library.dir.join(&file), &song.audio)?;
        library.add(Track {
            id: track_id.clone(),
            title,
            kind: kind.into(),
            description: request.description.clone(),
            style: written.style.clone(),
            lyrics: written.lyrics.clone(),
            abc: song.abc,
            instrumental: request.instrumental,
            created_at: chrono::Local::now().to_rfc3339(),
            file,
            format: song.format.into(),
            duration: song.seconds,
            favorite: false,
            cover: false,
            lm_seed: None,
            seed: Some(seed),
            parent_id: parent_id.clone(),
            engine: "ace".into(),
            backbone: settings.ace_model.clone(),
            replay: body.clone(),
        })?;
        drop(library);
        let _ = app.emit("library", ());
        ids.push(track_id);
    }
    Ok(ids)
}

#[allow(clippy::too_many_arguments)]
async fn sing(app: &AppHandle, id: &str, settings: &Settings, body: Value, written: &Written, request: &SongRequest, kind: &str, parent_id: Option<String>, cancel: &AtomicBool) -> Result<Vec<String>> {
    let state = app.state::<AppState>();
    if parent_id.is_some() {
        stage(app, id, "Starting the music engine", "Loading YuE2 into memory");
        cancellable(cancel, ensure_engine(app)).await?;
    }
    stage(app, id, if parent_id.is_some() { "Re-rendering" } else { "Composing & singing" }, "Writing the score, then the audio codes");
    let job = state.client.submit(&body).await?;
    if !state.client.wait(&job, || cancel.load(Ordering::SeqCst)).await? {
        bail!("cancelled");
    }
    stage(app, id, "Saving", "");
    let tracks = state.client.tracks(&job).await?;
    let count = tracks.len();
    let mut ids = Vec::new();
    for (index, track) in tracks.into_iter().enumerate() {
        let track_id = uuid::Uuid::new_v4().to_string();
        let format = if track.content_type.contains("wav") { "wav".to_string() } else { "mp3".to_string() };
        let title = if count > 1 { format!("{} ({})", written.title, index + 1) } else { written.title.clone() };
        let file = format!("{}-{}.{}", &track_id[..8], library::safe_name(&title), library::extension(&format));
        let mut library = state.library.lock().unwrap();
        std::fs::write(library.dir.join(&file), &track.audio)?;
        let duration = library::duration_of(&track.audio, &format, settings.mp3_bitrate);
        let replay = track.replay;
        library.add(Track {
            id: track_id.clone(),
            title,
            kind: kind.into(),
            description: request.description.clone(),
            style: written.style.clone(),
            lyrics: written.lyrics.clone(),
            abc: replay.get("abc").and_then(Value::as_str).unwrap_or_default().to_string(),
            instrumental: request.instrumental,
            created_at: chrono::Local::now().to_rfc3339(),
            file,
            format,
            duration,
            favorite: false,
            cover: false,
            lm_seed: replay.get("lm_seed").and_then(Value::as_i64),
            seed: replay.get("seed").and_then(Value::as_i64),
            parent_id: parent_id.clone(),
            engine: "yue2".into(),
            backbone: settings.backbone.clone(),
            replay,
        })?;
        let _ = app.emit("library", ());
        ids.push(track_id);
    }
    Ok(ids)
}

/// The cancel key of the lyrics writer, which holds the pipeline like a song
/// does: `cancel` with this id frees it for the songs queued behind it.
pub const WRITER_ID: &str = "write-lyrics";

/// Lyrics (and a style) for the form, without making the song.
pub async fn write_only(app: &AppHandle, request: SongRequest) -> Result<Written> {
    let state = app.state::<AppState>();
    let Some(settings) = resolve_llm(app, &state.settings()).await else {
        bail!("download a language model (Models) or start Ollama first");
    };
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancels.lock().unwrap().insert(WRITER_ID.into(), cancel.clone());
    let result = cancellable(&cancel, async {
        let _turn = state.pipeline.lock().await;
        ensure_llm(app, &settings).await?;
        let brief = Brief {
            description: &request.description,
            lyrics: "",
            title: &request.title,
            language: &request.language,
            instrumental: false,
            duration: request.duration,
            preset: styles::find(&request.preset),
        };
        songwriter::write(&settings, &brief).await
    })
    .await;
    state.cancels.lock().unwrap().remove(WRITER_ID);
    result
}
