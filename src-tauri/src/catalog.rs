//! Every file Cadenza can download: the YuE2 music engine in each
//! quantisation, the optional cover transcriber, the language models that
//! write lyrics and the llama.cpp runtime that serves them.
//!
//! Hugging Face files are pinned to a revision so a re-upload upstream can
//! never swap the weights under a user. YuE2 files carry the SHA-256 the
//! YuE2 Studio project publishes; the rest are checked by size.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const YUE_REPO: &str = "Serveurperso/YuE2-GGUF";
const YUE_REV: &str = "e630f2b8f6aedf8254c3186438633c1b5eeaf80a";
const COMPANION_REPO: &str = "Mothersuperior/yue2-mothersuperior-realaudio-tokenizer-v4";
const COMPANION_REV: &str = "e2e63d859f3af879baf1b4d4e9f22d1eeda6fde5";
pub const LLAMA_BUILD: &str = "b11900";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// YuE2 backbone, one quantisation each; exactly one is used at a time.
    Backbone,
    Vae,
    /// Decoder LoRA merged under every render.
    Companion,
    /// SheetSage2 head, enables "same melody" remakes. Needs `TranscriberBase` beside it.
    Transcriber,
    /// MERT encoder that both the transcriber and the tokenizer read.
    TranscriberBase,
    /// Audio tokenizer head, enables "continue from a section" remakes.
    /// Needs `TranscriberBase` beside it.
    Tokenizer,
    /// GGUF text model served by llama-server.
    Llm,
    /// llama.cpp binaries, a tar.gz unpacked into `runtime/llama`.
    LlmRuntime,
    /// ACE Music at one precision: many files, fetched by its own program.
    Ace,
    /// ACE-Step 1.5 in one size: several files and a program of its own.
    Step,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: &'static str,
    pub kind: Kind,
    pub label: &'static str,
    pub filename: &'static str,
    pub url: String,
    pub bytes: u64,
    #[serde(skip)]
    pub sha256: Option<&'static str>,
    /// Unified memory / RAM the machine should have to use it comfortably.
    pub ram_gb: u32,
    pub note: &'static str,
    pub license: &'static str,
    /// Added by the user, not part of Cadenza's own list.
    pub custom: bool,
    /// The user's own file, used where it is and never deleted.
    pub local: bool,
}

fn hf(repo: &str, rev: &str, file: &str) -> String {
    format!("https://huggingface.co/{repo}/resolve/{rev}/{file}?download=true")
}

#[allow(clippy::too_many_arguments)]
fn yue(id: &'static str, kind: Kind, label: &'static str, filename: &'static str, bytes: u64, sha: &'static str, ram_gb: u32, note: &'static str) -> Item {
    Item { id, kind, label, filename, url: hf(YUE_REPO, YUE_REV, filename), bytes, sha256: Some(sha), ram_gb, note, license: "CC BY-NC 4.0", custom: false, local: false }
}

fn llm(id: &'static str, label: &'static str, filename: &'static str, url: &str, bytes: u64, ram_gb: u32, note: &'static str) -> Item {
    Item { id, kind: Kind::Llm, label, filename, url: url.to_string(), bytes, sha256: None, ram_gb, note, license: "Gemma Terms of Use", custom: false, local: false }
}

#[allow(clippy::too_many_arguments)]
fn big_llm(id: &'static str, label: &'static str, filename: &'static str, repo: &str, rev: &str, bytes: u64, ram_gb: u32, note: &'static str) -> Item {
    Item { license: "Apache-2.0", ..llm(id, label, filename, &hf(repo, rev, filename), bytes, ram_gb, note) }
}

/// A model the user added, as saved in `custom-models.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Custom {
    id: String,
    label: String,
    /// A web address, or a path on this computer.
    source: String,
    bytes: u64,
}

struct CustomList {
    path: PathBuf,
    entries: Vec<(Custom, Item)>,
}

static CUSTOM: Mutex<Option<CustomList>> = Mutex::new(None);

impl Custom {
    /// The rest of the program holds models by `&'static str`. A user adds a
    /// handful of them, so their few strings live as long as the program.
    fn item(&self) -> Item {
        let keep = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let local = !self.source.contains("://");
        let file = if local { self.source.clone() } else { format!("{}-{}", self.id, file_name(&self.source)) };
        Item {
            id: keep(self.id.clone()),
            kind: Kind::Llm,
            label: keep(self.label.clone()),
            filename: keep(file),
            url: if local { String::new() } else { self.source.clone() },
            bytes: self.bytes,
            sha256: None,
            ram_gb: (self.bytes as f64 / 1024f64.powi(3) * 1.2 + 4.0).ceil() as u32,
            note: if local { "Your own file, used from where it is." } else { "Added by you." },
            license: "",
            custom: true,
            local,
        }
    }
}

fn file_name(source: &str) -> &str {
    source.split(['?', '#']).next().unwrap_or_default().rsplit(['/', '\\']).next().unwrap_or_default()
}

/// Reads the user's own models; called once at start.
pub fn load_custom(path: PathBuf) {
    let saved: Vec<Custom> = std::fs::read_to_string(&path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    let entries = saved.into_iter().map(|custom| { let item = custom.item(); (custom, item) }).collect();
    *CUSTOM.lock().unwrap() = Some(CustomList { path, entries });
}

fn save_custom(list: &CustomList) -> Result<()> {
    let entries: Vec<_> = list.entries.iter().map(|(custom, _)| custom).collect();
    let temp = list.path.with_extension("json.tmp");
    std::fs::write(&temp, serde_json::to_vec_pretty(&entries)?)?;
    std::fs::rename(temp, &list.path)?;
    Ok(())
}

/// Adds a language model from a link to a .gguf file, or from such a file here.
pub async fn add_custom(source: &str) -> Result<Item> {
    let source = source.trim().trim_matches('"');
    // The page of a file on Hugging Face, turned into the file itself.
    let source = if source.starts_with("https://huggingface.co/") { source.replacen("/blob/", "/resolve/", 1) } else { source.to_string() };
    let name = file_name(&source).to_string();
    if !name.to_lowercase().ends_with(".gguf") {
        bail!("That is not a .gguf file. On Hugging Face, open the model's Files page and copy the link of one .gguf file.");
    }
    let link = source.starts_with("https://") || source.starts_with("http://");
    let bytes = if link {
        if name.contains("-of-0") {
            bail!("This model comes in several parts. Download all of them yourself, then choose the first part with “Choose a file”.");
        }
        remote_size(&source).await?
    } else {
        let path = Path::new(&source);
        if !path.is_absolute() {
            bail!("Paste a full link starting with https://, or choose a file.");
        }
        let mut magic = [0u8; 4];
        std::io::Read::read_exact(&mut std::fs::File::open(path).context("could not open that file")?, &mut magic).context("could not read that file")?;
        if &magic != b"GGUF" {
            bail!("{name} is not a working GGUF model.");
        }
        if name.contains("-of-0") && !name.contains("-00001-of-") {
            bail!("Choose the first part of this model, the one with 00001 in its name.");
        }
        std::fs::metadata(path)?.len()
    };
    let mut guard = CUSTOM.lock().unwrap();
    let list = guard.as_mut().context("the model list is not ready yet")?;
    if let Some((custom, _)) = list.entries.iter().find(|(custom, _)| custom.source == source) {
        bail!("{} is already in the list.", custom.label);
    }
    let custom = Custom { id: format!("own-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), label: name[..name.len() - 5].to_string(), source, bytes };
    let item = custom.item();
    list.entries.push((custom, item.clone()));
    if let Err(error) = save_custom(list) {
        list.entries.pop();
        return Err(error);
    }
    Ok(item)
}

/// Reads the first bytes of a linked model: that it is one, and its size.
async fn remote_size(url: &str) -> Result<u64> {
    let client = reqwest::Client::builder().user_agent("Cadenza/0.1").connect_timeout(std::time::Duration::from_secs(20)).build()?;
    let mut response = client.get(url).header(reqwest::header::RANGE, "bytes=0-3").send().await.context("could not open that link")?;
    match response.status().as_u16() {
        401 | 403 => bail!("That model needs you to sign in or accept its terms first. Download it in your browser, then use “Choose a file”."),
        404 => bail!("There is no file at that link."),
        code if !response.status().is_success() => bail!("That link answered with error {code}."),
        _ => {}
    }
    let total = response.headers().get(reqwest::header::CONTENT_RANGE).and_then(|value| value.to_str().ok()).and_then(|value| value.rsplit('/').next()).and_then(|value| value.parse().ok());
    let total = total.or(response.content_length().filter(|length| *length > 4)).unwrap_or(0);
    let start = response.chunk().await?.unwrap_or_default();
    if !start.starts_with(b"GGUF") {
        bail!("That link does not lead to a GGUF model.");
    }
    Ok(total)
}

/// Takes a model off the list; its download is deleted separately.
pub fn remove_custom(id: &str) -> Result<()> {
    let mut guard = CUSTOM.lock().unwrap();
    if let Some(list) = guard.as_mut() {
        list.entries.retain(|(custom, _)| custom.id != id);
        save_custom(list)?;
    }
    Ok(())
}

/// Everything on the Models page: Cadenza's list, then the user's own.
pub fn items() -> Vec<Item> {
    let mut all = built_in();
    if let Some(list) = CUSTOM.lock().unwrap().as_ref() {
        all.extend(list.entries.iter().map(|(_, item)| item.clone()));
    }
    all
}

fn built_in() -> Vec<Item> {
    vec![
        yue("yue-q5", Kind::Backbone, "YuE2 3B · Q5_K_M (Light)", "YuE2-3B-Q5_K_M.gguf", 2_622_936_832,
            "cd3efd250b734a229172800f08f33a893ad1f66b521666e176cdae4a0729b281", 8,
            "Smallest set that still sings in tune. Below Q5 the audio-code model breaks."),
        yue("yue-q6", Kind::Backbone, "YuE2 3B · Q6_K (Balanced)", "YuE2-3B-Q6_K.gguf", 2_943_331_072,
            "42068d5e57713df11b9f6a5a3751072d9bbefe231d1d088f9c100e026ffa4ef9", 16,
            "Close to Q8 quality at three quarters of its size."),
        yue("yue-q8", Kind::Backbone, "YuE2 3B · Q8_0 (Quality)", "YuE2-3B-Q8_0.gguf", 3_810_232_064,
            "41121ce97786d7795a325bcf123ca196956c03bb252c9e75384cfc1f2fc19e6b", 24,
            "The set the engine authors test with."),
        yue("yue-bf16", Kind::Backbone, "YuE2 3B · BF16 (Full precision)", "YuE2-3B-BF16.gguf", 7_166_072_352,
            "668ca9ffa4622449916aae5068b5737363e7ec186a824cd3d7a1a8a95269f166", 32,
            "The original weights, untouched. For machines with memory to spare."),
        yue("yue-vae", Kind::Vae, "YuE2 VAE · F32", "YuE2-Vae-F32.gguf", 530_497_344,
            "93e49dfb1970e89ad64cacb17cf13b5d05f6bb30ef7ed3adae3050bcb728638a", 0,
            "Turns latents into 48 kHz stereo. Always F32: its weights are the audio."),
        Item {
            id: "yue-companion",
            kind: Kind::Companion,
            label: "Realaudio decoder companion v9",
            filename: "nar_lora_joint_v9.safetensors",
            url: hf(COMPANION_REPO, COMPANION_REV, "nar_lora_joint_v9.safetensors"),
            bytes: 140_560_592,
            sha256: Some("585f303da1d5252d228d1e8ac6d4c4d11d970df9297406935cc8bdafa49cfa7e"),
            ram_gb: 0,
            note: "Mothersuperior's decoder LoRA, merged under every render for cleaner audio.",
            license: "CC BY-NC 4.0",
        custom: false,
        local: false,
        },
        yue("sheetsage-q8", Kind::Transcriber, "SheetSage2 transcriber · Q8_0", "SheetSage2-Q8_0.gguf", 105_629_856,
            "95d8fa8761753b4833782a52b68d5c0afa3bd3cfbc03d3dcbbf8ded0c13f611e", 0,
            "Listens to a recording and writes its melody as a score, for “same melody” remakes."),
        yue("sheetsage-f32", Kind::Transcriber, "SheetSage2 transcriber · F32", "SheetSage2-F32.gguf", 228_738_176,
            "4988c01b64c2812dd71eb89a9ab1937a3385ff2ba869bf495ccb69af4ec744cd", 0,
            "Optional, full precision transcriber head."),
        yue("mert-q8", Kind::TranscriberBase, "MERT-v2 audio encoder · Q8_0", "MERT-v2-FullSong-Q8_0.gguf", 902_283_712,
            "35a6032ec7e8123c02becdefc7bfe10a3adb33faa8a1951dc0af864b4494b8ef", 0,
            "The audio encoder every remake listens with."),
        yue("mert-f32", Kind::TranscriberBase, "MERT-v2 audio encoder · F32", "MERT-v2-FullSong-F32.gguf", 2_529_780_448,
            "695b247660405474fffa7bab4d019227325b8d169f96aaa96bad488033fec637", 0,
            "Optional, full precision encoder."),
        yue("tokenizer-q8", Kind::Tokenizer, "Realaudio tokenizer v9 · Q8_0", "yue2-mothersuperior-realaudio-tokenizer-v4-Q8_0.gguf", 46_527_328,
            "ab860529c61bcef0350d5e43d4291835b380e76246c48be4f26fa8839fe31ce5", 0,
            "Turns a recording into the codes YuE2 sings, for “continue from a section” remakes."),
        yue("tokenizer-f32", Kind::Tokenizer, "Realaudio tokenizer v9 · F32", "yue2-mothersuperior-realaudio-tokenizer-v4-F32.gguf", 171_275_040,
            "5e87c59488704ec538ec443157f65a213176e4bf8b14ba3b119148ae2099ddfd", 0,
            "Full precision tokenizer head."),
        llm("gemma-e4b-q4", "Gemma 4 E4B IT · QAT q4_0", "gemma-4-E4B_q4_0-it.gguf",
            "https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf/resolve/4b4a2c1d584be7264f87aac328a1bc739ce81b6c/gemma-4-E4B_q4_0-it.gguf",
            5_154_941_280, 16, "Light and multilingual. Good lyrics in English, Hindi, Spanish, Chinese and more."),
        llm("gemma-12b-q4", "Gemma 4 12B IT · QAT q4_0", "gemma-4-12b-it-qat-q4_0.gguf",
            "https://huggingface.co/google/gemma-4-12B-it-qat-q4_0-gguf/resolve/29d097773436b69ff9feafd636ab4cf873786537/gemma-4-12b-it-qat-q4_0.gguf",
            6_975_879_296, 24, "Noticeably better rhyme and imagery."),
        llm("gemma-12b-q5", "Gemma 4 12B IT · Q5_K_M", "gemma-4-12b-it-Q5_K_M.gguf",
            "https://huggingface.co/unsloth/gemma-4-12b-it-GGUF/resolve/fc034cfff751157913579611efad8462ac1be606/gemma-4-12b-it-Q5_K_M.gguf",
            8_413_576_000, 32, "More accurate than q4_0."),
        llm("gemma-12b-q6", "Gemma 4 12B IT · Q6_K", "gemma-4-12b-it-Q6_K.gguf",
            "https://huggingface.co/unsloth/gemma-4-12b-it-GGUF/resolve/fc034cfff751157913579611efad8462ac1be606/gemma-4-12b-it-Q6_K.gguf",
            9_786_022_720, 32, "Closer again to the full model."),
        llm("gemma-12b-q8", "Gemma 4 12B IT · Q8_0", "gemma-4-12b-it-Q8_0.gguf",
            "https://huggingface.co/unsloth/gemma-4-12b-it-GGUF/resolve/fc034cfff751157913579611efad8462ac1be606/gemma-4-12b-it-Q8_0.gguf",
            12_669_647_680, 48, "As close to the original as a quantisation gets."),
        big_llm("gemma-26b-q4", "Gemma 4 26B A4B IT · QAT q4_0", "gemma-4-26B_q4_0-it.gguf", "google/gemma-4-26B-A4B-it-qat-q4_0-gguf", "d1c082be9cf3c8a514acf63b8761f4b41935842e",
            14_439_363_584, 32, "A big model that stays quick: only part of it works on each word."),
        big_llm("gemma-31b-q4", "Gemma 4 31B IT · QAT q4_0", "gemma-4-31B_q4_0-it.gguf", "google/gemma-4-31B-it-qat-q4_0-gguf", "59dde24573e7e61570dba08b18a2e1fe246955ed",
            17_651_001_568, 48, "The largest Gemma 4, for a strong computer. Slower than the 26B."),
        big_llm("gemma-26b-q8", "Gemma 4 26B A4B IT · Q8_0", "gemma-4-26B-A4B-it-Q8_0.gguf", "unsloth/gemma-4-26B-A4B-it-GGUF", "c099eb48e663fd284577b04978a94ffccb261841",
            26_859_861_728, 64, "The quick big model, close to its original precision."),
        big_llm("gemma-31b-q8", "Gemma 4 31B IT · Q8_0", "gemma-4-31B-it-Q8_0.gguf", "unsloth/gemma-4-31B-it-GGUF", "c1ac76e99d5513b141e8adde7288b85c3f9c32ec",
            32_635_677_632, 96, "The largest Gemma 4, close to its original precision. For a dedicated machine."),
        Item {
            id: "llama-runtime",
            kind: Kind::LlmRuntime,
            label: "llama.cpp runtime",
            filename: if cfg!(windows) { "llama-runtime.zip" } else { "llama-runtime.tar.gz" },
            url: llama_runtime_url(),
            bytes: 0,
            sha256: None,
            ram_gb: 0,
            note: "Serves the built-in language model. Not needed when you use Ollama or another server.",
            license: "MIT",
        custom: false,
        local: false,
        },
        ace("ace-4bit", "ACE Music V1 Flash · 4-bit (Light)", "The smallest and fastest. ACE's own choice for most Macs and 4–8 GB cards."),
        ace("ace-fp8", "ACE Music V1 Flash · FP8", "8-bit precision in the memory of the light one, for RTX 40 cards."),
        ace("ace-mxfp8", "ACE Music V1 Flash · MXFP8", "8-bit precision in the memory of the light one, for RTX 50 cards."),
        ace("ace-8bit", "ACE Music V1 Flash · 8-bit (Balanced)", "Closer to the original model, a little slower."),
        ace("ace-16bit", "ACE Music V1 Flash · 16-bit (Full precision)", "The original weights, untouched. For strong graphics cards and Macs with memory to spare."),
        step("step-light", "ACE-Step 1.5 · Light", "The small planner. For computers with little memory."),
        step("step-standard", "ACE-Step 1.5 · Standard", "The largest planner with the quick renderer, the set its authors suggest."),
        step("step-xl", "ACE-Step 1.5 · XL", "A renderer twice the size, for richer sound."),
        step("step-xl-full", "ACE-Step 1.5 · XL full precision", "The XL set at its original precision. For a dedicated machine."),
    ]
}

fn ace(id: &'static str, label: &'static str, note: &'static str) -> Item {
    Item {
        id,
        kind: Kind::Ace,
        label,
        filename: "ace",
        url: String::new(),
        bytes: crate::ace::bytes(id, crate::system::ace_runtime()),
        sha256: None,
        ram_gb: 0,
        note,
        license: "ACE Music v1 Flash Community License",
        custom: false,
        local: false,
    }
}

fn step(id: &'static str, label: &'static str, note: &'static str) -> Item {
    Item {
        id,
        kind: Kind::Step,
        label,
        filename: "step",
        url: String::new(),
        bytes: crate::step::bytes(id),
        sha256: None,
        ram_gb: crate::step::ram_gb(id),
        note,
        license: "MIT",
        custom: false,
        local: false,
    }
}

/// The program ACE-Step runs with, fetched with its first model and never
/// part of Cadenza's installer. `.github/workflows/step-engine.yml` builds it.
pub fn step_program() -> Option<Item> {
    let (asset, bytes, sha256) = if cfg!(all(windows, target_arch = "x86_64")) {
        ("ace-step-windows-x64.zip", 14_018_802, "4a080b410cb9b0f15cb6be19e03cf2aa249e74e7355e07add7b0c920867eb92d")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ("ace-step-macos-arm64.tar.gz", 2_824_786, "44ee70f5c0baac6ca1ca4a7947353285a55180fa5d303129c8001e11c81d6675")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        ("ace-step-linux-x64.tar.gz", 11_997_144, "8be492a89d1b2e13d92a4ae48bd6241225d15a071d7020254464373fb7bf3663")
    } else {
        return None;
    };
    Some(Item {
        id: "step-program",
        kind: Kind::LlmRuntime,
        label: "ACE-Step program",
        filename: asset,
        url: format!("https://github.com/devops-monk/cadenza/releases/download/step-engine-1/{asset}"),
        bytes,
        sha256: Some(sha256),
        ram_gb: 0,
        note: "",
        license: "MIT",
        custom: false,
        local: false,
    })
}

/// ACE's own program, which comes along with the first ACE model.
pub fn ace_program() -> Item {
    let (asset, bytes, sha256) = if cfg!(windows) {
        ("acemusic-windows-amd64.zip", 7_123_053, "3f176fdde556ad2470da41e54b0b002b9252c4a70e61008346eabb2f524df1d6")
    } else if cfg!(target_os = "macos") {
        ("acemusic-darwin-arm64.tar.gz", 7_261_223, "2b461356a020605330c73bfd638f3847e647c295318c28059fae22c60e7ded8a")
    } else {
        ("acemusic-linux-x86_64.tar.gz", 7_602_672, "6f0e1b400a570aa691bc1f076a1733449fe51cbf1d7bc37f9142424b17e1ce90")
    };
    Item {
        id: "ace-program",
        kind: Kind::LlmRuntime,
        label: "ACE Music program",
        filename: asset,
        url: format!("https://github.com/ACE-Music/ACE-Music-V1-Flash/releases/download/v{}/{asset}", crate::ace::VERSION),
        bytes,
        sha256: Some(sha256),
        ram_gb: 0,
        note: "",
        license: "Apache-2.0",
        custom: false,
        local: false,
    }
}

/// The llama.cpp build for this platform: Metal on macOS, Vulkan elsewhere,
/// which runs on NVIDIA, AMD and Intel cards alike.
fn llama_runtime_url() -> String {
    let asset = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-arm64.tar.gz"
    } else if cfg!(target_os = "macos") {
        "macos-x64.tar.gz"
    } else if cfg!(windows) {
        "win-vulkan-x64.zip"
    } else {
        "ubuntu-vulkan-x64.tar.gz"
    };
    format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_BUILD}/llama-{LLAMA_BUILD}-bin-{asset}")
}

pub fn find(id: &str) -> Option<Item> {
    items().into_iter().find(|item| item.id == id)
}

/// The backbone that fits this machine's memory best.
/// `vram_gb` is a graphics card's own memory, 0 where there is none to go by.
pub fn recommended_backbone(ram_gb: f64, vram_gb: f64) -> &'static str {
    if vram_gb > 0.0 {
        // Leave a quarter of the card free for everything else on screen.
        return largest(Kind::Backbone, ram_gb, vram_gb * 0.75).unwrap_or("yue-q5");
    }
    match ram_gb {
        r if r >= 48.0 => "yue-bf16",
        r if r >= 24.0 => "yue-q8",
        r if r >= 15.0 => "yue-q6",
        _ => "yue-q5",
    }
}

/// `vram_gb` as in `recommended_backbone`. A lyrics model that fits the card
/// answers in seconds; one that spills over works, but slowly.
pub fn recommended_llm(ram_gb: f64, vram_gb: f64) -> &'static str {
    if vram_gb > 0.0 {
        return match vram_gb {
            v if v >= 46.0 => "gemma-31b-q8",
            v if v >= 30.0 => "gemma-31b-q4",
            v if v >= 19.0 => "gemma-26b-q4",
            v if v >= 11.0 => "gemma-12b-q4",
            _ => "gemma-e4b-q4",
        };
    }
    match ram_gb {
        r if r >= 95.0 => "gemma-31b-q8",
        r if r >= 63.0 => "gemma-31b-q4",
        r if r >= 47.0 => "gemma-26b-q4",
        r if r >= 32.0 => "gemma-12b-q5",
        r if r >= 24.0 => "gemma-12b-q4",
        _ => "gemma-e4b-q4",
    }
}

/// The largest model of a kind this machine can run. On a graphics card a
/// backbone needs its own size plus about 3 GB to work in (an estimate).
pub fn largest(kind: Kind, ram_gb: f64, vram_gb: f64) -> Option<&'static str> {
    let fits = |item: &Item| {
        if vram_gb > 0.0 {
            item.bytes as f64 / 1024f64.powi(3) + 3.0 <= vram_gb + 0.3
        } else {
            item.ram_gb as f64 <= ram_gb + 1.0
        }
    };
    items().into_iter().filter(|item| item.kind == kind && !item.custom && fits(item)).max_by_key(|item| item.bytes).map(|item| item.id)
}

/// The transcriber and the encoder beside it, matched by precision.
pub fn transcriber_pairs() -> [(&'static str, &'static str); 2] {
    [("sheetsage-q8", "mert-q8"), ("sheetsage-f32", "mert-f32")]
}

/// The tokenizer and the encoder beside it, matched by precision.
pub fn tokenizer_pairs() -> [(&'static str, &'static str); 2] {
    [("tokenizer-q8", "mert-q8"), ("tokenizer-f32", "mert-f32")]
}

/// The two heads a remake can use, and the pairs each needs.
pub fn remake_pairs(mode: &str) -> [(&'static str, &'static str); 2] {
    if mode == "continue" { tokenizer_pairs() } else { transcriber_pairs() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_recommendations_exist() {
        let all = items();
        for (i, a) in all.iter().enumerate() {
            assert!(all.iter().skip(i + 1).all(|b| b.id != a.id), "duplicate id {}", a.id);
        }
        for ram in [8.0, 16.0, 24.0, 32.0, 64.0, 128.0] {
            assert!(find(recommended_backbone(ram, 0.0)).is_some());
            assert!(find(recommended_llm(ram, 0.0)).is_some() && find(recommended_llm(ram, ram)).is_some());
        }
        assert_eq!(recommended_backbone(16.0, 0.0), "yue-q6");
        assert_eq!(largest(Kind::Backbone, 32.0, 0.0), Some("yue-bf16"));
        assert_eq!((recommended_backbone(32.0, 8.0), largest(Kind::Backbone, 32.0, 8.0)), ("yue-q6", Some("yue-q8")));
        assert_eq!(recommended_backbone(64.0, 24.0), "yue-bf16");
    }

    #[tokio::test]
    async fn own_models_are_kept_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("cadenza-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (list, model) = (dir.join("custom-models.json"), dir.join("My Model-Q4.gguf"));
        std::fs::write(&model, b"GGUF and more").unwrap();
        std::fs::write(dir.join("fake.gguf"), b"<html>").unwrap();
        load_custom(list.clone());
        let path = model.display().to_string();
        let item = add_custom(&path).await.unwrap();
        assert_eq!((item.label, item.local, item.bytes), ("My Model-Q4", true, 13));
        assert!(add_custom(&path).await.is_err());
        for bad in [dir.join("fake.gguf").display().to_string(), "model.gguf".into(), "https://example.com/model.zip".into(), "https://example.com/m-00001-of-00002.gguf".into()] {
            assert!(add_custom(&bad).await.is_err(), "{bad}");
        }
        // A restart finds it again, and deleting leaves the user's file alone.
        load_custom(list.clone());
        let item = find(item.id).unwrap();
        assert!(crate::downloads::installed(&item, Path::new("/nowhere"), Path::new("/nowhere")));
        crate::downloads::delete(&item, Path::new("/nowhere"), Path::new("/nowhere")).unwrap();
        assert!(model.is_file());
        remove_custom(item.id).unwrap();
        load_custom(list);
        assert!(find(item.id).is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    #[ignore = "asks Hugging Face"]
    async fn every_built_in_language_model_is_there() {
        for item in built_in().into_iter().filter(|item| item.kind == Kind::Llm) {
            assert_eq!(remote_size(&item.url).await.unwrap(), item.bytes, "{}", item.id);
        }
        assert!(remote_size("https://huggingface.co/google/gemma-3-27b-it-qat-q4_0-gguf/resolve/main/gemma-3-27b-it-q4_0.gguf").await.unwrap_err().to_string().contains("sign in"));
    }
}
