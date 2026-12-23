//! Making songs on another computer that also runs Cadenza.
//!
//! The strong computer shares itself: a small HTTP server on the local network,
//! off by default, that takes song requests from whoever holds its connection
//! code. It makes them like its own songs and hands them over. A guest reaches
//! the songs it asked for and nothing else. The traffic is not encrypted, so it
//! is meant for a network its owner trusts.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::choose::Choice;
use crate::jobs::{Job, SongRequest};
use crate::library::Track;

pub const PORT: u16 = 18090;

/// What a shared computer says about itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub service: String,
    pub version: String,
    pub name: String,
    pub hardware: String,
    pub ace: Option<String>,
    /// Missing from computers with an older Cadenza.
    #[serde(default)]
    pub step: Option<String>,
    pub yue2: Option<String>,
}

type Answer<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

/// The part of the app the server needs; the tests bring their own.
pub trait Studio: Send + Sync + 'static {
    fn hello(&self) -> Hello;
    fn choose(&self, request: &SongRequest) -> Result<Choice, String>;
    fn create(&self, request: SongRequest) -> Answer<Job>;
    fn job(&self, id: &str) -> Option<Job>;
    fn cancel(&self, id: &str);
    fn track(&self, id: &str) -> Option<(Track, std::path::PathBuf)>;
    /// The guest has the song: forget it here.
    fn finished(&self, job: &Job);
}

// ------------------------------------------------------------------- sharing

struct Shared {
    studio: Arc<dyn Studio>,
    key: String,
    /// Jobs that came over the network, the only ones it can see.
    jobs: Mutex<HashSet<String>>,
}

type Ctx = State<Arc<Shared>>;

fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Compares every byte, so the time taken tells nothing about the key.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |difference, (x, y)| difference | (x ^ y)) == 0
}

async fn guard(State(shared): Ctx, request: Request, next: Next) -> Response {
    let key = request.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()).and_then(|value| value.strip_prefix("Bearer ")).unwrap_or_default();
    if !same(key, &shared.key) {
        return refuse(StatusCode::UNAUTHORIZED, "That connection code is not valid any more. Copy a new one from the other computer.");
    }
    next.run(request).await
}

/// A request from outside must not name files or tracks of this computer.
fn clean(mut request: SongRequest) -> Result<SongRequest, String> {
    if request.cover_audio.is_some() {
        return Err("Remakes run on the computer that has the recording.".into());
    }
    if request.parent_id.is_some() && request.parent.is_none() {
        return Err("The original track did not come along.".into());
    }
    request.place = "here".into();
    request.remote = true;
    Ok(request)
}

async fn hello(State(shared): Ctx) -> Json<Hello> {
    Json(shared.studio.hello())
}

async fn choice(State(shared): Ctx, Json(request): Json<SongRequest>) -> Response {
    match clean(request).and_then(|request| shared.studio.choose(&request)) {
        Ok(choice) => Json(choice).into_response(),
        Err(message) => refuse(StatusCode::BAD_REQUEST, message),
    }
}

async fn create(State(shared): Ctx, Json(request): Json<SongRequest>) -> Response {
    let request = match clean(request) {
        Ok(request) => request,
        Err(message) => return refuse(StatusCode::BAD_REQUEST, message),
    };
    match shared.studio.create(request).await {
        Ok(job) => {
            shared.jobs.lock().unwrap().insert(job.id.clone());
            Json(job).into_response()
        }
        Err(message) => refuse(StatusCode::BAD_REQUEST, message),
    }
}

impl Shared {
    fn job(&self, id: &str) -> Result<Job, Response> {
        let known = self.jobs.lock().unwrap().contains(id);
        known.then(|| self.studio.job(id)).flatten().ok_or_else(|| refuse(StatusCode::NOT_FOUND, "The other computer no longer has this song. It may have been restarted."))
    }

    fn track(&self, id: &str, index: usize) -> Result<(Track, std::path::PathBuf), Response> {
        let job = self.job(id)?;
        job.track_ids.get(index).and_then(|track| self.studio.track(track)).ok_or_else(|| refuse(StatusCode::NOT_FOUND, "That song is not there."))
    }
}

async fn job(State(shared): Ctx, Path(id): Path<String>) -> Response {
    shared.job(&id).map(|job| Json(job).into_response()).unwrap_or_else(|refusal| refusal)
}

async fn cancel(State(shared): Ctx, Path(id): Path<String>) -> Response {
    match shared.job(&id) {
        Ok(_) => {
            shared.studio.cancel(&id);
            Json(json!({})).into_response()
        }
        Err(refusal) => refusal,
    }
}

async fn track(State(shared): Ctx, Path((id, index)): Path<(String, usize)>) -> Response {
    shared.track(&id, index).map(|(track, _)| Json(track).into_response()).unwrap_or_else(|refusal| refusal)
}

async fn audio(State(shared): Ctx, Path((id, index)): Path<(String, usize)>) -> Response {
    match shared.track(&id, index) {
        Ok((_, path)) => match tokio::fs::read(path).await {
            Ok(bytes) => bytes.into_response(),
            Err(error) => refuse(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        },
        Err(refusal) => refusal,
    }
}

async fn finished(State(shared): Ctx, Path(id): Path<String>) -> Response {
    match shared.job(&id) {
        Ok(job) => {
            shared.studio.finished(&job);
            shared.jobs.lock().unwrap().remove(&id);
            Json(json!({})).into_response()
        }
        Err(refusal) => refusal,
    }
}

fn router(studio: Arc<dyn Studio>, key: String) -> Router {
    let shared = Arc::new(Shared { studio, key, jobs: Mutex::default() });
    Router::new()
        .route("/v1/hello", get(hello))
        .route("/v1/choice", post(choice))
        .route("/v1/songs", post(create))
        .route("/v1/songs/{id}", get(job).delete(cancel))
        .route("/v1/songs/{id}/tracks/{index}", get(track))
        .route("/v1/songs/{id}/tracks/{index}/audio", get(audio))
        .route("/v1/songs/{id}/finished", post(finished))
        // A variation brings its composition along, which can be a few megabytes.
        .layer(DefaultBodyLimit::max(32 << 20))
        .layer(middleware::from_fn_with_state(shared.clone(), guard))
        .with_state(shared)
}

/// The running server; dropping or stopping it closes the port.
#[derive(Default)]
pub struct Share {
    task: Option<tauri::async_runtime::JoinHandle<()>>,
    pub error: Option<String>,
}

impl Share {
    pub fn on(&self) -> bool {
        self.task.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.error = None;
    }

    pub async fn start(share: &Mutex<Self>, studio: Arc<dyn Studio>, key: String) {
        // An aborted server lets go of the port a moment later.
        share.lock().unwrap().stop();
        let mut listener = tokio::net::TcpListener::bind(("0.0.0.0", PORT)).await;
        for _ in 0..10 {
            if listener.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            listener = tokio::net::TcpListener::bind(("0.0.0.0", PORT)).await;
        }
        let mut share = share.lock().unwrap();
        match listener {
            Ok(listener) => {
                let app = router(studio, key);
                share.task = Some(tauri::async_runtime::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                }));
            }
            Err(error) => share.error = Some(format!("Could not open port {PORT}: {error}")),
        }
    }
}

pub fn new_key() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// This computer's address on the local network. Nothing is sent: choosing a
/// route is enough to learn it.
pub fn address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    socket.local_addr().ok().map(|address| address.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

pub fn code(host: &str, key: &str) -> String {
    format!("cadenza://{host}:{PORT}/{key}")
}

/// Splits a connection code into the server's address and its key.
pub fn parse_code(code: &str) -> Result<(String, String)> {
    let wrong = || anyhow!("That is not a connection code. Copy it from Settings → Share this computer on the other one; it starts with cadenza://");
    let rest = code.trim().strip_prefix("cadenza://").ok_or_else(wrong)?;
    let (host, key) = rest.split_once('/').ok_or_else(wrong)?;
    let plain = |text: &str, extra: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
    if !plain(host, ".:-[]") || !plain(key, "") {
        return Err(wrong());
    }
    Ok((format!("http://{host}"), key.to_string()))
}

// -------------------------------------------------------------------- client

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    key: String,
}

impl Client {
    pub fn new(code: &str) -> Result<Self> {
        let (base, key) = parse_code(code)?;
        // The other computer is on this network: a proxy would not find it.
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).no_proxy().redirect(reqwest::redirect::Policy::none()).build()?;
        Ok(Self { http, base, key })
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<&SongRequest>, seconds: u64) -> Result<reqwest::Response> {
        let mut request = self.http.request(method, format!("{}/v1/{path}", self.base)).bearer_auth(&self.key).timeout(Duration::from_secs(seconds));
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|_| anyhow!("The other computer does not answer. Check that it is on, that Cadenza is open there with sharing on, and that both are on the same network."))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text).ok().and_then(|value| value["error"].as_str().map(String::from));
            bail!("{}", message.unwrap_or_else(|| format!("the other computer answered {status}")));
        }
        Ok(response)
    }

    pub async fn hello(&self) -> Result<Hello> {
        let hello: Hello = self.send(reqwest::Method::GET, "hello", None, 8).await?.json().await.context("that is not a Cadenza computer")?;
        if hello.service != "cadenza" {
            bail!("that is not a Cadenza computer");
        }
        Ok(hello)
    }

    pub async fn choose(&self, request: &SongRequest) -> Result<Choice> {
        Ok(self.send(reqwest::Method::POST, "choice", Some(request), 8).await?.json().await?)
    }

    pub async fn create(&self, request: &SongRequest) -> Result<Job> {
        Ok(self.send(reqwest::Method::POST, "songs", Some(request), 60).await?.json().await?)
    }

    /// Follows a song to its end; `Ok(None)` when it was cancelled.
    pub async fn wait(&self, id: &str, mut cancelled: impl FnMut() -> bool, mut report: impl FnMut(&Job)) -> Result<Option<Job>> {
        let mut misses = 0;
        loop {
            if cancelled() {
                let _ = self.send(reqwest::Method::DELETE, &format!("songs/{id}"), None, 10).await;
                return Ok(None);
            }
            let answer = async { anyhow::Ok(self.send(reqwest::Method::GET, &format!("songs/{id}"), None, 10).await?.json::<Job>().await?) }.await;
            match answer {
                Ok(job) => {
                    misses = 0;
                    report(&job);
                    match job.state.as_str() {
                        "done" => return Ok(Some(job)),
                        "error" => bail!("{}", job.error.unwrap_or_else(|| "the other computer could not finish this song".into())),
                        "cancelled" => bail!("the song was cancelled on the other computer"),
                        _ => {}
                    }
                }
                // Wi-Fi drops out for a while; the song goes on over there.
                Err(error) => {
                    misses += 1;
                    if misses > 30 {
                        return Err(error);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub async fn track(&self, id: &str, index: usize) -> Result<(Track, Vec<u8>)> {
        let path = format!("songs/{id}/tracks/{index}");
        let track: Track = self.send(reqwest::Method::GET, &path, None, 30).await?.json().await?;
        let audio = self.send(reqwest::Method::GET, &format!("{path}/audio"), None, 600).await?.bytes().await?.to_vec();
        if audio.is_empty() {
            bail!("the song arrived empty");
        }
        Ok((track, audio))
    }

    pub async fn finished(&self, id: &str) {
        let _ = self.send(reqwest::Method::POST, &format!("songs/{id}/finished"), None, 10).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::choose::Engine;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        jobs: Mutex<HashMap<String, Job>>,
        asked: Mutex<Vec<SongRequest>>,
        gone: Mutex<Vec<String>>,
        file: std::path::PathBuf,
    }

    fn job(id: &str, state: &str) -> Job {
        serde_json::from_value(json!({ "id": id, "kind": "song", "title": "T", "description": "", "state": state, "stage": "Singing", "detail": "", "started_at": 0, "error": null, "track_ids": ["t1"], "engine": "ACE Music" })).unwrap()
    }

    impl Studio for Fake {
        fn hello(&self) -> Hello {
            Hello { service: "cadenza".into(), version: "0".into(), name: "Studio PC".into(), hardware: "RTX 4090".into(), ace: Some("16-bit".into()), step: None, yue2: None }
        }
        fn choose(&self, _: &SongRequest) -> Result<Choice, String> {
            Ok(Choice { engine: Engine::Ace, reason: "for this language".into(), warning: String::new() })
        }
        fn create(&self, request: SongRequest) -> Answer<Job> {
            self.asked.lock().unwrap().push(request);
            let made = job("j1", "running");
            self.jobs.lock().unwrap().insert("j1".into(), made.clone());
            Box::pin(async move { Ok(made) })
        }
        fn job(&self, id: &str) -> Option<Job> {
            // Running when first asked, done after that.
            let mut jobs = self.jobs.lock().unwrap();
            let now = jobs.get(id).cloned();
            jobs.insert(id.into(), job(id, "done"));
            now
        }
        fn cancel(&self, id: &str) {
            self.gone.lock().unwrap().push(format!("cancelled {id}"));
        }
        fn track(&self, id: &str) -> Option<(Track, std::path::PathBuf)> {
            let track = json!({ "id": id, "title": "T", "kind": "song", "description": "", "style": "s", "lyrics": "l", "instrumental": false, "created_at": "", "file": "x.mp3", "format": "mp3", "engine": "ace", "replay": { "caption": "s" } });
            Some((serde_json::from_value(track).unwrap(), self.file.clone()))
        }
        fn finished(&self, job: &Job) {
            self.gone.lock().unwrap().push(format!("finished {}", job.id));
        }
    }

    fn request(extra: Value) -> SongRequest {
        let mut base = json!({ "description": "a song" });
        base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[tokio::test]
    async fn a_song_travels_and_strangers_do_not() {
        let file = std::env::temp_dir().join(format!("cadenza-remote-{}.mp3", std::process::id()));
        std::fs::write(&file, b"ID3 song").unwrap();
        let fake = Arc::new(Fake { file: file.clone(), ..Default::default() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap();
        let key = new_key();
        let app = router(fake.clone(), key.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let guest = Client::new(&format!("cadenza://{host}/{key}")).unwrap();
        assert_eq!(guest.hello().await.unwrap().name, "Studio PC");

        // Without the key, nothing answers.
        let stranger = Client::new(&format!("cadenza://{host}/{}", new_key())).unwrap();
        assert!(stranger.hello().await.unwrap_err().to_string().contains("not valid"));
        assert!(stranger.create(&request(json!({}))).await.is_err());
        assert_eq!(reqwest::get(format!("http://{host}/v1/hello")).await.unwrap().status(), 401);

        // Files and tracks of the shared computer cannot be named, nor its own jobs seen.
        assert!(guest.create(&request(json!({ "cover_audio": "/etc/passwd" }))).await.is_err());
        assert!(guest.create(&request(json!({ "parent_id": "someone-elses" }))).await.is_err());
        fake.jobs.lock().unwrap().insert("private".into(), job("private", "done"));
        assert!(guest.track("private", 0).await.is_err());
        assert!(fake.asked.lock().unwrap().is_empty());

        assert_eq!(guest.choose(&request(json!({}))).await.unwrap().engine, Engine::Ace);
        // "remote" would send it onwards; the shared computer keeps it.
        let made = guest.create(&request(json!({ "place": "remote" }))).await.unwrap();
        {
            let asked = fake.asked.lock().unwrap();
            assert_eq!((asked[0].place.as_str(), asked[0].remote), ("here", true));
        }
        let mut states = Vec::new();
        let done = guest.wait(&made.id, || false, |job| states.push(job.state.clone())).await.unwrap().unwrap();
        assert_eq!(states, ["running", "done"]);
        let (track, audio) = guest.track(&done.id, 0).await.unwrap();
        assert_eq!((track.engine.as_str(), track.replay["caption"].as_str(), audio.as_slice()), ("ace", Some("s"), &b"ID3 song"[..]));
        assert!(guest.track(&done.id, 5).await.is_err());
        assert!(guest.wait(&made.id, || true, |_| {}).await.unwrap().is_none());
        guest.finished(&done.id).await;
        assert_eq!(*fake.gone.lock().unwrap(), ["cancelled j1", "finished j1"]);
        assert!(guest.track(&done.id, 0).await.is_err());
        std::fs::remove_file(file).ok();
    }

    #[test]
    fn codes_are_read_back() {
        let key = new_key();
        assert_eq!(parse_code(&format!(" {} ", code("192.168.1.20", &key))).unwrap(), (format!("http://192.168.1.20:{PORT}"), key));
        for bad in ["", "http://192.168.1.20:18090/abc", "cadenza://192.168.1.20:18090", "cadenza://a@b/abc", "cadenza://host:1/a b", "cadenza://host:1/a/../b"] {
            assert!(parse_code(bad).is_err(), "{bad}");
        }
    }
}
