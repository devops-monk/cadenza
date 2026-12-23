//! The language model that writes lyrics, titles and style captions.
//!
//! Built-in: a `llama-server` sidecar serving a downloaded GGUF. Otherwise
//! Ollama or any OpenAI-compatible server the user already runs, so a big
//! machine can use whatever model it likes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::catalog;
use crate::settings::{LlmProvider, Settings};

pub const PORT: u16 = 18088;
const EXECUTABLE: &str = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };

#[derive(Default)]
pub struct LlmRuntime {
    child: Option<Child>,
    model: Option<PathBuf>,
}

/// `llama-server` anywhere under the unpacked runtime.
pub fn find_llama_server(runtime_dir: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: u32) -> Option<PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.file_name().is_some_and(|name| name == EXECUTABLE) {
                return Some(path);
            }
        }
        if depth == 0 {
            return None;
        }
        dirs.into_iter().find_map(|dir| walk(&dir, depth - 1))
    }
    walk(&runtime_dir.join("llama"), 4)
}

impl LlmRuntime {
    pub fn running(&mut self) -> bool {
        match self.child.as_mut().map(|child| child.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                self.child = None;
                false
            }
            None => false,
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            crate::engine::terminate(&mut child);
        }
        self.model = None;
    }

    /// Starts llama-server for `model`; true when the caller must wait for it.
    pub fn spawn(&mut self, runtime_dir: &Path, model: &Path) -> Result<bool> {
        if self.running() && self.model.as_deref() == Some(model) {
            return Ok(false);
        }
        self.stop();
        let executable = find_llama_server(runtime_dir).context("the llama.cpp runtime is not downloaded (Models → Language model)")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&executable) {
                let mut permissions = meta.permissions();
                permissions.set_mode(permissions.mode() | 0o755);
                let _ = std::fs::set_permissions(&executable, permissions);
            }
        }
        let mut command = Command::new(&executable);
        command
            .arg("-m").arg(model)
            .args(["--host", "127.0.0.1", "--port", &PORT.to_string(), "-c", "8192"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // A Mac holds the model in one memory. Elsewhere llama.cpp decides how much
        // of a big model fits the graphics card and keeps the rest in main memory.
        if cfg!(target_os = "macos") {
            command.args(["-ngl", "999"]);
        }
        if let Some(dir) = executable.parent() {
            command.current_dir(dir);
        }
        crate::engine::hide_window(&mut command);
        self.child = Some(command.spawn().with_context(|| format!("could not start {}", executable.display()))?);
        self.model = Some(model.to_path_buf());
        Ok(true)
    }
}

pub fn builtin_model_path(settings: &Settings, models_dir: &Path) -> Result<PathBuf> {
    let item = catalog::find(&settings.llm_model).ok_or_else(|| anyhow!("unknown language model {}", settings.llm_model))?;
    let path = models_dir.join(item.filename);
    if !path.is_file() {
        bail!("{} is not downloaded yet (Models → Language model)", item.label);
    }
    Ok(path)
}

pub async fn wait_ready(timeout: Duration, mut alive: impl FnMut() -> bool) -> Result<()> {
    let client = reqwest::Client::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(response) = client.get(format!("http://127.0.0.1:{PORT}/health")).timeout(Duration::from_secs(1)).send().await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        if !alive() {
            bail!("the language model stopped while loading; it may be too big for this computer, or not a text model");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("the language model did not load within {} s", timeout.as_secs())
}

/// The base address of an OpenAI-style API, however it was pasted: without
/// `https://`, with a trailing slash, or as the full chat address.
fn v1(url: &str) -> String {
    let url = url.trim().trim_end_matches('/').trim_end_matches("/chat/completions");
    let url = if url.contains("://") {
        url.to_string()
    } else {
        // A name with a dot is a domain; an address or a bare name is on this network.
        let host = url.split(['/', ':']).next().unwrap_or_default();
        let domain = host.contains('.') && !host.ends_with(".local") && host.parse::<std::net::Ipv4Addr>().is_err();
        format!("{}://{url}", if domain { "https" } else { "http" })
    };
    if url.ends_with("/v1") {
        url
    } else {
        format!("{url}/v1")
    }
}

/// (base url, model name, api key) for the configured provider.
pub fn endpoint(settings: &Settings) -> (String, String, String) {
    match settings.llm_provider {
        LlmProvider::Builtin => (format!("http://127.0.0.1:{PORT}/v1"), "local".into(), String::new()),
        LlmProvider::Ollama => (v1(&settings.ollama_url), settings.ollama_model.clone(), String::new()),
        LlmProvider::OpenAi => (v1(&settings.openai_url), settings.openai_model.trim().to_string(), settings.openai_key.trim().to_string()),
    }
}

pub async fn chat(settings: &Settings, system: &str, user: &str, temperature: f32) -> Result<String> {
    let (base, model, key) = endpoint(settings);
    let remote = settings.llm_provider == LlmProvider::OpenAi;
    let client = reqwest::Client::builder().timeout(Duration::from_secs(600)).build()?;
    let mut request = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ],
        "temperature": temperature,
        // Models that think first spend this on thoughts as well.
        "max_tokens": if remote { 8192 } else { 2048 },
        "stream": false
    });
    if remote {
        // Lyrics need little thinking; left alone, some models take a minute.
        request["reasoning_effort"] = json!("low");
    }
    let mut tries = 0;
    let body = loop {
        tries += 1;
        let mut post = client.post(format!("{base}/chat/completions")).json(&request);
        if !key.is_empty() {
            post = post.bearer_auth(&key);
        }
        let response = post.send().await.with_context(|| format!("could not reach the language model at {base}"))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            break body;
        }
        let message = error_message(&body);
        // Some models behind a gateway such as LiteLLM refuse these settings;
        // they write just as well with their own.
        if matches!(status.as_u16(), 400 | 422) && tries < 4 {
            let extras: Vec<_> = ["reasoning_effort", "temperature", "max_tokens"].into_iter().filter(|name| request.get(name).is_some()).collect();
            let named: Vec<_> = extras.iter().copied().filter(|name| message.contains(name)).collect();
            // A server that does not say which one it minds gets none of them.
            let refused = if named.is_empty() { extras } else { named };
            if !refused.is_empty() {
                for name in refused {
                    request.as_object_mut().expect("an object").remove(name);
                }
                continue;
            }
        }
        match status.as_u16() {
            401 | 403 => bail!("the server did not accept the API key ({message})"),
            404 => bail!("the server knows no model called “{model}”, or the address is wrong ({message})"),
            _ => bail!("language model answered {status} {message}"),
        }
    };
    let text = strip_thinking(body.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or_default());
    if text.is_empty() {
        bail!("the language model sent an empty answer{}", if body.pointer("/choices/0/finish_reason").and_then(Value::as_str) == Some("length") { ": it ran out of room while thinking. Try another model." } else { "" });
    }
    Ok(text)
}

fn error_message(body: &Value) -> String {
    let error = body.pointer("/error/message").or_else(|| body.get("error")).or_else(|| body.get("detail"));
    error.map(|value| value.as_str().map_or_else(|| value.to_string(), str::to_owned)).unwrap_or_else(|| "no details given".into())
}

/// The models an OpenAI-compatible server offers this key.
pub async fn server_models(url: &str, key: &str) -> Result<Vec<String>> {
    let mut request = reqwest::Client::new().get(format!("{}/models", v1(url))).timeout(Duration::from_secs(10));
    if !key.trim().is_empty() {
        request = request.bearer_auth(key.trim());
    }
    let response = request.send().await.context("the server does not answer at that address")?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if matches!(status.as_u16(), 401 | 403) {
        bail!("the server did not accept the API key");
    }
    let mut models: Vec<String> = body["data"].as_array().with_context(|| format!("the server gave no list of models ({status}); type the name instead"))?.iter().filter_map(|model| model["id"].as_str().map(str::to_owned)).collect();
    models.sort();
    Ok(models)
}

/// Models with a reasoning mode wrap it in tags; only the answer matters.
fn strip_thinking(text: &str) -> String {
    let mut out = text.to_string();
    for (open, close) in [("<think>", "</think>"), ("<thinking>", "</thinking>")] {
        while let (Some(start), Some(end)) = (out.find(open), out.find(close)) {
            if end < start {
                break;
            }
            out.replace_range(start..end + close.len(), "");
        }
    }
    out.trim().to_string()
}

/// Lists Ollama's pulled models for the Settings picker.
pub async fn ollama_models(url: &str) -> Result<Vec<String>> {
    let base = url.trim().trim_end_matches('/').trim_end_matches("/v1");
    let body: Value = reqwest::Client::new().get(format!("{base}/api/tags")).timeout(Duration::from_secs(3)).send().await?.json().await?;
    Ok(body.get("models").and_then(Value::as_array).map(|models| models.iter().filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_owned)).collect()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_is_removed_and_v1_is_added_once() {
        assert_eq!(strip_thinking("<think>hmm</think>\n{\"a\":1}"), "{\"a\":1}");
        assert_eq!(v1("http://x:1/"), "http://x:1/v1");
        assert_eq!(v1("http://x:1/v1"), "http://x:1/v1");
    }

    #[test]
    fn addresses_are_read_however_they_are_pasted() {
        for (given, meant) in [
            ("litellm.example.com", "https://litellm.example.com/v1"),
            (" https://litellm.example.com/ ", "https://litellm.example.com/v1"),
            ("https://litellm.example.com/v1/chat/completions", "https://litellm.example.com/v1"),
            ("192.168.1.20:4000", "http://192.168.1.20:4000/v1"),
            ("localhost:4000", "http://localhost:4000/v1"),
            ("studio.local:4000", "http://studio.local:4000/v1"),
        ] {
            assert_eq!(v1(given), meant);
        }
    }

    /// A gateway that wants a key and, for one model, no extra settings.
    #[tokio::test]
    async fn works_with_a_gateway() {
        use axum::{extract::Json, http::{HeaderMap, StatusCode}, routing::{get, post}, Router};
        let allowed = |headers: &HeaderMap| headers.get("authorization").is_some_and(|value| value == "Bearer sk-test");
        let app = Router::new()
            .route("/v1/models", get(move |headers: HeaderMap| async move {
                if allowed(&headers) { (StatusCode::OK, Json(json!({ "data": [{ "id": "thinker" }, { "id": "claude" }] }))) } else { (StatusCode::UNAUTHORIZED, Json(json!({ "error": { "message": "bad key" } }))) }
            }))
            .route("/v1/chat/completions", post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                let model = body["model"].as_str().unwrap_or_default();
                if !allowed(&headers) {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "error": { "message": "bad key" } })))
                } else if model == "thinker" && body.get("temperature").is_some() {
                    (StatusCode::BAD_REQUEST, Json(json!({ "error": { "message": "UnsupportedParamsError: temperature is not supported" } })))
                } else if model == "strict" && body.as_object().unwrap().len() > 3 {
                    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "detail": "extra fields" })))
                } else if model == "silent" {
                    (StatusCode::OK, Json(json!({ "choices": [{ "message": { "content": null }, "finish_reason": "length" }] })))
                } else if ["thinker", "claude", "strict"].contains(&model) {
                    (StatusCode::OK, Json(json!({ "choices": [{ "message": { "content": format!("sung by {model}") } }] })))
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": "no such model" } })))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await });
        assert_eq!(server_models(&url, " sk-test\n").await.unwrap(), ["claude", "thinker"]);
        assert!(server_models(&url, "wrong").await.is_err());
        let ask = |model: &str, key: &str| {
            let settings = Settings { llm_provider: LlmProvider::OpenAi, openai_url: url.clone(), openai_model: model.into(), openai_key: key.into(), ..Settings::default() };
            async move { chat(&settings, "s", "u", 0.8).await.map_err(|error| format!("{error:#}")) }
        };
        assert_eq!(ask("claude", " sk-test\n").await.unwrap(), "sung by claude");
        assert_eq!(ask("thinker", "sk-test").await.unwrap(), "sung by thinker");
        assert_eq!(ask("strict", "sk-test").await.unwrap(), "sung by strict");
        assert!(ask("silent", "sk-test").await.unwrap_err().contains("ran out of room"));
        assert!(ask("typo", "sk-test").await.unwrap_err().contains("typo"));
        assert!(ask("claude", "wrong").await.unwrap_err().contains("API key"));
    }
}
