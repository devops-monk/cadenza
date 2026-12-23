//! Cadenza: prompt to full song, generated on your own machine.

mod ace;
mod audio;
mod catalog;
mod choose;
mod cover;
mod downloads;
mod engine;
mod jobs;
mod library;
mod llm;
mod remote;
mod settings;
mod songwriter;
mod step;
mod styles;
mod system;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::catalog::Item;
use crate::settings::Settings;

pub struct AppState {
    pub data_dir: PathBuf,
    pub resource_dir: Option<PathBuf>,
    settings: Mutex<Settings>,
    /// Build caches, which the system may clear.
    pub cache_dir: PathBuf,
    pub engine: Mutex<engine::Engine>,
    pub ace: Mutex<engine::Engine>,
    pub ace_client: ace::Client,
    pub step: Mutex<engine::Engine>,
    pub step_client: step::Client,
    pub llm: Mutex<llm::LlmRuntime>,
    pub library: Mutex<library::Library>,
    pub downloads: Arc<downloads::Downloads>,
    pub client: engine::Client,
    pub jobs: Mutex<Vec<jobs::Job>>,
    pub share: Mutex<remote::Share>,
    pub cancels: Mutex<std::collections::HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
    /// One generation at a time.
    pub pipeline: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn models_dir(&self) -> PathBuf {
        self.settings.lock().unwrap().models_dir(&self.data_dir)
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir.join("runtime")
    }

    fn dirs(&self) -> downloads::Dirs {
        downloads::Dirs { models: self.models_dir(), runtime: self.runtime_dir(), cache: self.cache_dir.clone() }
    }

    fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }
}

type CommandResult<T> = Result<T, String>;

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

// ------------------------------------------------------------------ settings

#[tauri::command]
fn get_settings(state: State<AppState>) -> Settings {
    state.settings()
}

#[tauri::command]
fn save_settings(app: AppHandle, state: State<AppState>, settings: Settings) -> CommandResult<Settings> {
    settings.save(&state.settings_path()).map_err(err)?;
    let previous = std::mem::replace(&mut *state.settings.lock().unwrap(), settings.clone());
    if previous.llm_model != settings.llm_model || previous.llm_provider != settings.llm_provider {
        state.llm.lock().unwrap().stop();
    }
    if previous.engine_fingerprint() != settings.engine_fingerprint() {
        state.engine.lock().unwrap().stop();
    }
    if previous.ace_fingerprint() != settings.ace_fingerprint() {
        state.ace.lock().unwrap().stop();
    }
    if previous.step_fingerprint() != settings.step_fingerprint() {
        state.step.lock().unwrap().stop();
    }
    let _ = app.emit("engine", ());
    Ok(settings)
}

#[tauri::command]
fn system_info() -> system::SystemInfo {
    system::info()
}

// -------------------------------------------------------------------- models

#[derive(Serialize)]
struct CatalogEntry {
    #[serde(flatten)]
    item: Item,
    installed: bool,
    downloading: bool,
    partial: u64,
    selected: bool,
    /// Why this machine cannot use it well; `blocked` when it cannot at all.
    problem: Option<String>,
    blocked: bool,
}

#[derive(Serialize)]
struct CatalogView {
    entries: Vec<CatalogEntry>,
    models_dir: String,
    free_bytes: Option<u64>,
    progress: Vec<downloads::Progress>,
}

fn free_space(path: &std::path::Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let mut probe = path.to_path_buf();
        while !probe.exists() {
            probe = probe.parent()?.to_path_buf();
        }
        let c_path = std::ffi::CString::new(probe.to_string_lossy().as_bytes()).ok()?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } == 0 {
            return Some(stat.f_bavail as u64 * stat.f_frsize as u64);
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn problem_of(item: &Item, (ram, vram): (f64, f64)) -> (bool, Option<String>) {
    let size = item.bytes as f64 / 1024f64.powi(3);
    let short = |need: f64, what: &str, have: f64| (need > have + 1.0).then(|| format!("Needs about {need:.0} GB of {what}; this computer has {have:.0} GB"));
    match item.kind {
        catalog::Kind::Ace if !ace::supported() => (true, Some("ACE Music does not run on this kind of computer".into())),
        catalog::Kind::Ace => ace::problem(item.id, system::ace_runtime()).map_or((false, None), |(blocked, text)| (blocked, Some(text))),
        catalog::Kind::Step => (false, short(item.ram_gb as f64, "memory", ram)),
        catalog::Kind::Backbone if vram > 0.0 => (false, short(size + 3.0, "graphics memory", vram)),
        catalog::Kind::Backbone | catalog::Kind::Llm => (false, short(item.ram_gb as f64, "memory", ram)),
        _ => (false, None),
    }
}

#[tauri::command]
fn catalog(state: State<AppState>) -> CatalogView {
    let settings = state.settings();
    let models_dir = state.models_dir();
    let runtime_dir = state.runtime_dir();
    let machine = (system::ram_gb(), system::gpu().vram_gb);
    let entries = catalog::items()
        .into_iter()
        .map(|item| {
            let (blocked, problem) = problem_of(&item, machine);
            CatalogEntry {
            installed: downloads::installed(&item, &models_dir, &runtime_dir),
            downloading: state.downloads.is_active(item.id),
            partial: downloads::partial_bytes(&item, &models_dir, &runtime_dir),
            selected: item.id == settings.backbone || item.id == settings.llm_model || item.id == settings.ace_model || item.id == settings.step_model,
            problem,
            blocked,
            item,
        }})
        .collect();
    CatalogView { entries, free_bytes: free_space(&models_dir), models_dir: models_dir.display().to_string(), progress: state.downloads.snapshot() }
}

#[tauri::command]
fn download_start(app: AppHandle, state: State<AppState>, id: String) -> CommandResult<Vec<String>> {
    let item = catalog::find(&id).ok_or("unknown model")?;
    if let (true, Some(problem)) = problem_of(&item, (0.0, 0.0)) {
        return Err(format!("{}: {problem}.", item.label));
    }
    if item.kind == catalog::Kind::Step && catalog::step_program().is_none() && step::program(&state.runtime_dir()).is_none() {
        return Err("ACE-Step cannot be downloaded for this computer yet.".into());
    }
    if item.local {
        return Err(format!("{} is a file of yours that is no longer at {}.", item.label, item.filename));
    }
    // A model alone cannot make anything: bring along the files it works with,
    // so one click gets a working set. Returns every id that started.
    let mut ids = vec![id.clone()];
    match item.kind {
        catalog::Kind::Backbone => ids.extend(["yue-vae".to_string(), "yue-companion".to_string()]),
        catalog::Kind::Llm => ids.push("llama-runtime".into()),
        catalog::Kind::Transcriber => ids.extend(catalog::transcriber_pairs().iter().filter(|(t, _)| *t == id).map(|(_, base)| base.to_string())),
        catalog::Kind::Tokenizer => ids.extend(catalog::tokenizer_pairs().iter().filter(|(t, _)| *t == id).map(|(_, base)| base.to_string())),
        _ => {}
    }
    let (models_dir, runtime_dir) = (state.models_dir(), state.runtime_dir());
    let mut started = Vec::new();
    for want in ids {
        let Some(item) = catalog::find(&want) else { continue };
        if want == id || !downloads::installed(&item, &models_dir, &runtime_dir) {
            state.downloads.start(app.clone(), item, state.dirs());
            started.push(want);
        }
    }
    Ok(started)
}

#[tauri::command]
fn download_cancel(state: State<AppState>, id: String) {
    state.downloads.cancel(&id);
}

#[tauri::command]
fn model_delete(app: AppHandle, state: State<AppState>, id: String) -> CommandResult<()> {
    let item = catalog::find(&id).ok_or("unknown model")?;
    if item.custom && state.downloads.is_active(&id) {
        return Err("Cancel its download first.".into());
    }
    let settings = state.settings();
    if id == settings.backbone || id == "yue-vae" || id.starts_with("sheetsage") || id.starts_with("mert") || id == "yue-companion" {
        state.engine.lock().unwrap().stop();
    }
    if item.kind == catalog::Kind::Ace {
        if state.downloads.is_active(&id) {
            return Err("Cancel its download first.".into());
        }
        state.ace.lock().unwrap().stop();
    }
    if item.kind == catalog::Kind::Step {
        if state.downloads.is_active(&id) {
            return Err("Cancel its download first.".into());
        }
        state.step.lock().unwrap().stop();
    }
    if id == settings.llm_model || id == "llama-runtime" {
        state.llm.lock().unwrap().stop();
    }
    downloads::delete(&item, &state.models_dir(), &state.runtime_dir()).map_err(err)?;
    if item.custom {
        catalog::remove_custom(&id).map_err(err)?;
        if settings.llm_model == id {
            let next = Settings { llm_model: system::recommended_llm().into(), ..settings };
            next.save(&state.settings_path()).map_err(err)?;
            *state.settings.lock().unwrap() = next;
        }
    }
    let _ = app.emit("engine", ());
    Ok(())
}

/// Adds the user's own language model, from a link or a file.
#[tauri::command]
async fn model_add(source: String) -> CommandResult<Item> {
    catalog::add_custom(&source).await.map_err(|e| format!("{e:#}"))
}

// ------------------------------------------------------------------- storage

pub(crate) fn dir_size(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path).map(|entries| entries.flatten().map(|entry| dir_size(&entry.path())).sum()).unwrap_or(0)
}

#[derive(Serialize)]
struct StorageInfo {
    data_dir: String,
    models_dir: String,
    /// Only the files Cadenza downloaded, not whatever else shares the folder.
    models_bytes: u64,
    models_count: usize,
    runtime_bytes: u64,
    library_dir: String,
    library_bytes: u64,
    library_count: usize,
    free_bytes: Option<u64>,
}

#[tauri::command]
fn storage_info(state: State<AppState>) -> StorageInfo {
    let models_dir = state.models_dir();
    let mut models_bytes = 0;
    let mut models_count = 0;
    for item in catalog::items().iter().filter(|item| !item.local && !matches!(item.kind, catalog::Kind::LlmRuntime | catalog::Kind::Ace | catalog::Kind::Step)) {
        let path = models_dir.join(item.filename);
        let size = dir_size(&path) + dir_size(&path.with_file_name(format!("{}.part", item.filename)));
        if size > 0 {
            models_bytes += size;
            models_count += 1;
        }
    }
    // The sizes of each of these share one folder.
    for shared in [ace::models_root(&models_dir), step::root(&models_dir)] {
        let size = dir_size(&shared);
        if size > 0 {
            models_bytes += size;
            models_count += 1;
        }
    }
    let library = state.library.lock().unwrap();
    StorageInfo {
        data_dir: state.data_dir.display().to_string(),
        models_dir: models_dir.display().to_string(),
        models_bytes,
        models_count,
        runtime_bytes: dir_size(&state.runtime_dir()) + dir_size(&state.cache_dir.join("ace-uv")),
        library_dir: library.dir.display().to_string(),
        library_bytes: dir_size(&library.dir),
        library_count: library.tracks.len(),
        free_bytes: free_space(&models_dir),
    }
}

/// Deletes every model and the llama.cpp runtime Cadenza downloaded, by
/// catalog file name: a custom models folder may hold other files too.
#[tauri::command]
fn remove_all_models(app: AppHandle, state: State<AppState>) -> CommandResult<u64> {
    for item in catalog::items() {
        state.downloads.cancel(item.id);
    }
    state.engine.lock().unwrap().stop();
    state.ace.lock().unwrap().stop();
    state.step.lock().unwrap().stop();
    state.llm.lock().unwrap().stop();
    let before = storage_info(state.clone());
    let (models_dir, runtime_dir) = (state.models_dir(), state.runtime_dir());
    for item in catalog::items() {
        downloads::delete(&item, &models_dir, &runtime_dir).map_err(err)?;
    }
    ace::delete_runtime(&runtime_dir, &state.cache_dir).map_err(err)?;
    step::delete_runtime(&runtime_dir).map_err(err)?;
    let after = storage_info(state);
    let _ = app.emit("engine", ());
    Ok((before.models_bytes + before.runtime_bytes).saturating_sub(after.models_bytes + after.runtime_bytes))
}

// -------------------------------------------------------------------- engine

#[tauri::command]
fn engine_status(state: State<AppState>) -> engine::EngineStatus {
    let settings = state.settings();
    let executable = engine::locate_executable(&settings, state.resource_dir.clone());
    let ace = {
        let supported = ace::supported();
        let mut engine = state.ace.lock().unwrap();
        let running = engine.running();
        let state = if running && engine.starting() {
            "starting"
        } else if running {
            "running"
        } else if supported && ace::installed(&settings.ace_model, &state.models_dir(), &state.runtime_dir(), system::ace_runtime()) {
            "stopped"
        } else {
            "no_models"
        };
        ace::Status { supported, state, model: settings.ace_model.clone(), message: engine.last_error.clone() }
    };
    let step = {
        let ready = step::installed(&settings.step_model, &state.models_dir(), &state.runtime_dir());
        let supported = catalog::step_program().is_some() || step::program(&state.runtime_dir()).is_some();
        let mut engine = state.step.lock().unwrap();
        let state = match (engine.running(), engine.starting()) {
            (true, true) => "starting",
            (true, false) => "running",
            _ if ready => "stopped",
            _ => "no_models",
        };
        ace::Status { supported, state, model: settings.step_model.clone(), message: engine.last_error.clone() }
    };
    state.engine.lock().unwrap().status(&settings, &state.models_dir(), executable, ace, step)
}

#[tauri::command]
async fn engine_start(app: AppHandle) -> CommandResult<()> {
    let ready = jobs::ready(&app);
    let engine = match app.state::<AppState>().settings().engine.as_str() {
        "ace" => choose::Engine::Ace,
        "step" => choose::Engine::Step,
        "yue2" => choose::Engine::Yue2,
        _ if ready.yue2 => choose::Engine::Yue2,
        _ if ready.ace => choose::Engine::Ace,
        _ if ready.step => choose::Engine::Step,
        _ => choose::Engine::Yue2,
    };
    match engine {
        choose::Engine::Ace => jobs::ensure_ace(&app).await,
        choose::Engine::Step => jobs::ensure_step(&app).await,
        choose::Engine::Yue2 => jobs::ensure_engine(&app).await,
    }
    .map_err(|e| format!("{e:#}"))
}

/// The engine a request would use, for the hint under the switch.
#[tauri::command]
async fn engine_choice(app: AppHandle, request: jobs::SongRequest) -> CommandResult<choose::Choice> {
    let settings = app.state::<AppState>().settings();
    if jobs::goes_remote(&settings, &request) {
        return remote::Client::new(&settings.remote_code).map_err(err)?.choose(&request).await.map_err(err);
    }
    jobs::choose(&app, &request)
}

#[tauri::command]
fn engine_stop(app: AppHandle, state: State<AppState>) {
    state.engine.lock().unwrap().stop();
    state.ace.lock().unwrap().stop();
    state.step.lock().unwrap().stop();
    state.llm.lock().unwrap().stop();
    let _ = app.emit("engine", ());
}

#[tauri::command]
fn engine_log(state: State<AppState>) -> Vec<String> {
    {
        let mut step = state.step.lock().unwrap();
        if step.running() || step.last_error.is_some() {
            return step.log_tail(200);
        }
    }
    let mut ace = state.ace.lock().unwrap();
    if ace.running() || state.engine.lock().unwrap().log_tail(1).is_empty() {
        return ace.log_tail(200);
    }
    drop(ace);
    state.engine.lock().unwrap().log_tail(200)
}

#[tauri::command]
async fn llm_test(app: AppHandle) -> CommandResult<String> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    jobs::ensure_llm(&app, &settings).await.map_err(|e| format!("{e:#}"))?;
    llm::chat(&settings, "Answer in one short sentence.", "Say hello to a musician.", 0.5).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn ollama_models(url: String) -> CommandResult<Vec<String>> {
    llm::ollama_models(&url).await.map_err(|e| format!("could not reach Ollama: {e}"))
}

#[tauri::command]
async fn server_models(url: String, key: String) -> CommandResult<Vec<String>> {
    llm::server_models(&url, &key).await.map_err(|e| format!("{e:#}"))
}

// --------------------------------------------------------- other computers

/// This app, as another computer reaches it.
struct LocalStudio(AppHandle);

impl remote::Studio for LocalStudio {
    fn hello(&self) -> remote::Hello {
        let state = self.0.state::<AppState>();
        let settings = state.settings();
        let ready = jobs::ready(&self.0);
        let label = |id: &str| catalog::find(id).map(|item| item.label.to_string());
        let gpu = system::gpu();
        remote::Hello {
            service: "cadenza".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            name: computer_name(),
            hardware: if gpu.name.is_empty() { format!("{:.0} GB memory", system::ram_gb()) } else { gpu.name.clone() },
            ace: ready.ace.then(|| label(&settings.ace_model)).flatten(),
            step: ready.step.then(|| label(&settings.step_model)).flatten(),
            yue2: ready.yue2.then(|| label(&settings.backbone)).flatten(),
        }
    }

    fn choose(&self, request: &jobs::SongRequest) -> Result<choose::Choice, String> {
        jobs::choose(&self.0, request)
    }

    fn create(&self, request: jobs::SongRequest) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<jobs::Job, String>> + Send>> {
        Box::pin(start_song(self.0.clone(), request))
    }

    fn job(&self, id: &str) -> Option<jobs::Job> {
        self.0.state::<AppState>().jobs.lock().unwrap().iter().find(|job| job.id == id).cloned()
    }

    fn cancel(&self, id: &str) {
        jobs::cancel(&self.0, id);
    }

    fn track(&self, id: &str) -> Option<(library::Track, PathBuf)> {
        let state = self.0.state::<AppState>();
        let library = state.library.lock().unwrap();
        library.get(id).map(|track| (track.clone(), library.path_of(track)))
    }

    fn finished(&self, job: &jobs::Job) {
        let state = self.0.state::<AppState>();
        for id in &job.track_ids {
            let _ = state.library.lock().unwrap().remove(id);
        }
        state.jobs.lock().unwrap().retain(|other| other.id != job.id);
        let _ = self.0.emit("library", ());
        let _ = self.0.emit("jobs", ());
    }
}

fn computer_name() -> String {
    sysinfo::System::host_name().map(|name| name.trim_end_matches(".local").to_string()).filter(|name| !name.is_empty()).unwrap_or_else(|| "Another computer".into())
}

#[derive(Serialize)]
struct ShareInfo {
    on: bool,
    code: Option<String>,
    error: Option<String>,
}

#[tauri::command]
fn share_info(state: State<AppState>) -> ShareInfo {
    let share = state.share.lock().unwrap();
    let code = share.on().then(|| remote::address().map(|address| remote::code(&address.to_string(), &state.settings().share_key))).flatten();
    ShareInfo { on: share.on(), error: share.error.clone().or((share.on() && code.is_none()).then(|| "This computer is not on a network right now.".into())), code }
}

/// Turns sharing on or off; `renew` makes a new code, so old ones stop working.
#[tauri::command]
async fn share_set(app: AppHandle, on: bool, renew: bool) -> CommandResult<ShareInfo> {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    settings.share = on;
    if on && (renew || settings.share_key.is_empty()) {
        settings.share_key = remote::new_key();
    }
    settings.save(&state.settings_path()).map_err(err)?;
    *state.settings.lock().unwrap() = settings.clone();
    if on {
        remote::Share::start(&state.share, Arc::new(LocalStudio(app.clone())), settings.share_key).await;
    } else {
        state.share.lock().unwrap().stop();
    }
    Ok(share_info(app.state::<AppState>()))
}

/// Connects to another computer by its code, once it has answered. An empty
/// code forgets it.
#[tauri::command]
async fn remote_connect(app: AppHandle, code: String) -> CommandResult<Option<remote::Hello>> {
    let state = app.state::<AppState>();
    let code = code.trim().to_string();
    let hello = if code.is_empty() {
        None
    } else {
        if code.ends_with(&state.settings().share_key) && !state.settings().share_key.is_empty() {
            return Err("That is this computer's own code. Paste it on the other computer.".into());
        }
        Some(remote::Client::new(&code).map_err(err)?.hello().await.map_err(err)?)
    };
    let mut settings = state.settings();
    settings.use_remote = hello.is_some();
    settings.remote_name = hello.as_ref().map(|hello| hello.name.clone()).unwrap_or_default();
    settings.remote_code = code;
    settings.save(&state.settings_path()).map_err(err)?;
    *state.settings.lock().unwrap() = settings;
    Ok(hello)
}

#[tauri::command]
async fn remote_status(state: State<'_, AppState>) -> CommandResult<remote::Hello> {
    remote::Client::new(&state.settings().remote_code).map_err(err)?.hello().await.map_err(err)
}

// ---------------------------------------------------------------------- jobs

#[tauri::command]
async fn create_song(app: AppHandle, request: jobs::SongRequest) -> CommandResult<jobs::Job> {
    start_song(app, request).await
}

async fn start_song(app: AppHandle, request: jobs::SongRequest) -> CommandResult<jobs::Job> {
    if request.description.trim().is_empty() && request.lyrics.trim().is_empty() && request.parent_id.is_none() {
        return Err("Describe the song, or paste lyrics.".into());
    }
    if request.description.chars().count() > 1000 {
        return Err("Keep the description under 1000 characters.".into());
    }
    // The other computer checks what it has.
    if jobs::goes_remote(&app.state::<AppState>().settings(), &request) {
        return Ok(jobs::submit(app, request));
    }
    // Refuse what cannot work now, instead of queueing a job that fails.
    let (settings, resource_dir, models_dir) = {
        let state = app.state::<AppState>();
        (state.settings(), state.resource_dir.clone(), state.models_dir())
    };
    let choice = jobs::choose(&app, &request)?;
    if choice.engine != choose::Engine::Yue2 {
        let ready = jobs::ready(&app);
        let (here, model) = if choice.engine == choose::Engine::Ace { (ready.ace, &settings.ace_model) } else { (ready.step, &settings.step_model) };
        if !here {
            let label = catalog::find(model).map(|item| item.label).unwrap_or(choice.engine.name());
            return Err(format!("{label} is not downloaded yet. Open Models to get it, or choose YuE2."));
        }
        if jobs::needs_writer(&request) && jobs::resolve_llm(&app, &settings).await.is_none() {
            return Err("Nothing can write the lyrics yet. Open Models and press “Download what's needed”, start Ollama, or paste your own lyrics.".into());
        }
        return Ok(jobs::submit(app, request));
    }
    if engine::locate_executable(&settings, resource_dir).is_none() {
        return Err("The music engine is missing from this install. Reinstall Cadenza, or set the yue-server path in Settings.".into());
    }
    if let Err(missing) = engine::model_files(&settings, &models_dir) {
        return Err(format!("Still needed before making music: {}. Open Models and press “Download what's needed”.", missing.join(", ")));
    }
    if let Some(path) = &request.cover_audio {
        if !std::path::Path::new(path).is_file() {
            return Err("The recording is gone. Choose it again.".into());
        }
        let missing = engine::remake_missing(&models_dir, &request.remake);
        if !missing.is_empty() {
            let labels: Vec<_> = missing.iter().filter_map(|id| catalog::find(id)).map(|item| item.label).collect();
            return Err(format!("Remakes need the {}. Press “Download what's needed” below, or open Models.", labels.join(" and ")));
        }
    }
    if jobs::needs_writer(&request) && jobs::resolve_llm(&app, &settings).await.is_none() {
        return Err("Nothing can write the lyrics yet. Open Models and press “Download what's needed”, start Ollama, or paste your own lyrics.".into());
    }
    Ok(jobs::submit(app, request))
}

/// Name and length of a recording to remake, read before it is submitted.
#[tauri::command]
async fn audio_info(app: AppHandle, path: String) -> CommandResult<serde_json::Value> {
    let models_dir = app.state::<AppState>().models_dir();
    let info = tokio::task::spawn_blocking(move || audio::info(std::path::Path::new(&path))).await.map_err(err)?.map_err(err)?;
    Ok(serde_json::json!({
        "name": info.name,
        "duration": info.duration,
        "missing": {
            "cover": engine::remake_missing(&models_dir, "cover"),
            "continue": engine::remake_missing(&models_dir, "continue"),
        },
    }))
}

#[tauri::command]
fn audio_extensions() -> Vec<&'static str> {
    audio::EXTENSIONS.to_vec()
}

#[tauri::command]
fn style_presets() -> Vec<styles::Preset> {
    styles::PRESETS.to_vec()
}

#[derive(Serialize)]
struct LlmStatus {
    ready: bool,
    /// "builtin", "ollama" or "open_ai"
    provider: Option<settings::LlmProvider>,
    model: String,
    /// Ollama stands in for the built-in model, which is not downloaded.
    fallback: bool,
}

#[tauri::command]
async fn llm_status(app: AppHandle) -> LlmStatus {
    let settings = app.state::<AppState>().settings();
    match jobs::resolve_llm(&app, &settings).await {
        Some(resolved) => {
            let model = match resolved.llm_provider {
                settings::LlmProvider::Builtin => catalog::find(&resolved.llm_model).map(|item| item.label.to_string()).unwrap_or_default(),
                settings::LlmProvider::Ollama => resolved.ollama_model.clone(),
                settings::LlmProvider::OpenAi => resolved.openai_model.clone(),
            };
            LlmStatus { ready: true, fallback: resolved.llm_provider != settings.llm_provider, provider: Some(resolved.llm_provider), model }
        }
        None => LlmStatus { ready: false, provider: None, model: String::new(), fallback: false },
    }
}

/// Starts every download a first song needs: the chosen YuE2 size, the VAE,
/// the companion and, unless another language model is ready, the llama.cpp
/// runtime with the chosen lyric model.
/// With `remake` ("cover" or "continue"), also the models that remake needs.
#[tauri::command]
async fn download_required(app: AppHandle, remake: Option<String>) -> CommandResult<Vec<String>> {
    let settings = app.state::<AppState>().settings();
    // One working engine is enough: YuE2, unless ACE Music is chosen or here.
    let ready = jobs::ready(&app);
    let mut ids = match settings.engine.as_str() {
        "ace" => vec![settings.ace_model.clone()],
        "step" => vec![settings.step_model.clone()],
        "auto" if ready.ace || ready.step => Vec::new(),
        _ => vec![settings.backbone.clone(), "yue-vae".into(), "yue-companion".into()],
    };
    if let Some(mode) = &remake {
        ids.extend(engine::remake_missing(&app.state::<AppState>().models_dir(), mode).into_iter().map(String::from));
    }
    if jobs::resolve_llm(&app, &settings).await.is_none() {
        ids.push("llama-runtime".into());
        ids.push(settings.llm_model.clone());
    }
    let state = app.state::<AppState>();
    let (models_dir, runtime_dir) = (state.models_dir(), state.runtime_dir());
    let mut started = Vec::new();
    for id in ids {
        let Some(item) = catalog::find(&id) else { continue };
        if !downloads::installed(&item, &models_dir, &runtime_dir) {
            state.downloads.start(app.clone(), item, state.dirs());
            started.push(id);
        }
    }
    Ok(started)
}

#[tauri::command]
async fn write_lyrics(app: AppHandle, request: jobs::SongRequest) -> CommandResult<songwriter::Written> {
    if request.description.trim().is_empty() {
        return Err("describe the song first".into());
    }
    jobs::write_only(&app, request).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn cancel_job(app: AppHandle, id: String) -> Option<jobs::Job> {
    jobs::cancel(&app, &id)
}

#[tauri::command]
fn list_jobs(state: State<AppState>) -> Vec<jobs::Job> {
    state.jobs.lock().unwrap().clone()
}

#[tauri::command]
fn dismiss_job(state: State<AppState>, id: String) {
    state.jobs.lock().unwrap().retain(|job| job.id != id || matches!(job.state.as_str(), "queued" | "running"));
}

// ------------------------------------------------------------------- library

#[tauri::command]
fn list_tracks(state: State<AppState>) -> Vec<library::Track> {
    state.library.lock().unwrap().tracks.iter().map(|track| library::Track { replay: serde_json::Value::Null, ..track.clone() }).collect()
}

#[tauri::command]
fn track_audio(state: State<AppState>, id: String) -> CommandResult<tauri::ipc::Response> {
    let library = state.library.lock().unwrap();
    let track = library.get(&id).ok_or("no such track")?;
    let bytes = std::fs::read(library.path_of(track)).map_err(err)?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
fn update_track(state: State<AppState>, id: String, title: Option<String>, favorite: Option<bool>) -> CommandResult<library::Track> {
    state.library.lock().unwrap().update(&id, title, favorite).map(|t| library::Track { replay: serde_json::Value::Null, ..t }).map_err(err)
}

#[tauri::command]
fn delete_track(app: AppHandle, state: State<AppState>, id: String) -> CommandResult<()> {
    state.library.lock().unwrap().remove(&id).map_err(err)?;
    let _ = app.emit("library", ());
    Ok(())
}

#[tauri::command]
fn export_track(state: State<AppState>, id: String, destination: String) -> CommandResult<()> {
    let library = state.library.lock().unwrap();
    let track = library.get(&id).ok_or("no such track")?;
    library::export(&library.path_of(track), std::path::Path::new(&destination)).map_err(err)
}

#[tauri::command]
fn set_track_cover(state: State<AppState>, id: String, image: String) -> CommandResult<library::Track> {
    state.library.lock().unwrap().set_cover(&id, std::path::Path::new(&image)).map(|t| library::Track { replay: serde_json::Value::Null, ..t }).map_err(err)
}

#[tauri::command]
fn track_cover(state: State<AppState>, id: String) -> CommandResult<tauri::ipc::Response> {
    let library = state.library.lock().unwrap();
    let track = library.get(&id).ok_or("no such track")?;
    Ok(tauri::ipc::Response::new(cover::read(&library.path_of(track)).map_err(err)?))
}

#[tauri::command]
fn add_cover_to_file(source: String, image: String, destination: String) -> CommandResult<()> {
    use std::path::Path;
    cover::embed(Path::new(&source), Path::new(&image), Path::new(&destination)).map_err(err)
}

#[tauri::command]
fn track_file_name(state: State<AppState>, id: String) -> CommandResult<String> {
    let library = state.library.lock().unwrap();
    let track = library.get(&id).ok_or("no such track")?;
    Ok(format!("{}.{}", library::safe_name(&track.title), library::extension(&track.format)))
}

#[tauri::command]
fn library_dir(state: State<AppState>) -> String {
    state.library.lock().unwrap().dir.display().to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let settings = Settings::load(&data_dir.join("settings.json"));
            catalog::load_custom(data_dir.join("custom-models.json"));
            let library = library::Library::open(data_dir.join("library"));
            app.manage(AppState {
                resource_dir: app.path().resource_dir().ok(),
                settings: Mutex::new(settings),
                engine: Mutex::new(engine::Engine::default()),
                ace: Mutex::new(engine::Engine::with_goodbye(ace::request_shutdown)),
                ace_client: ace::Client::default(),
                step: Mutex::new(engine::Engine::default()),
                step_client: step::Client::default(),
                cache_dir: app.path().app_cache_dir()?,
                llm: Mutex::new(llm::LlmRuntime::default()),
                library: Mutex::new(library),
                downloads: Arc::new(downloads::Downloads::default()),
                client: engine::Client::default(),
                jobs: Mutex::new(Vec::new()),
                share: Mutex::default(),
                cancels: Mutex::new(Default::default()),
                pipeline: tokio::sync::Mutex::new(()),
                data_dir,
            });
            let settings = app.state::<AppState>().settings();
            if settings.share && !settings.share_key.is_empty() {
                let app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    remote::Share::start(&app.state::<AppState>().share, Arc::new(LocalStudio(app.clone())), settings.share_key).await;
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, save_settings, system_info,
            catalog, download_start, download_cancel, model_delete, model_add, share_info, share_set, remote_connect, remote_status, storage_info, remove_all_models,
            engine_status, engine_choice, engine_start, engine_stop, engine_log, llm_test, ollama_models, server_models,
            create_song, write_lyrics, llm_status, download_required, audio_info, audio_extensions, style_presets, cancel_job, list_jobs, dismiss_job,
            list_tracks, track_audio, update_track, delete_track, export_track, track_file_name, library_dir, set_track_cover, track_cover, add_cover_to_file,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Cadenza")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                state.engine.lock().unwrap().stop();
                state.ace.lock().unwrap().stop();
                state.step.lock().unwrap().stop();
                state.llm.lock().unwrap().stop();
            }
        });
}
