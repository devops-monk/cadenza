//! Which music engine makes a song: the one asked for, or the better one for
//! its language when the choice is left to Cadenza.

use serde::{Deserialize, Serialize};

use crate::jobs::SongRequest;
use crate::{ace, styles};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Yue2,
    Ace,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Yue2 => "YuE2",
            Engine::Ace => "ACE Music",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub engine: Engine,
    pub reason: String,
}

/// Which engines have everything they need.
#[derive(Debug, Clone, Copy)]
pub struct Ready {
    pub yue2: bool,
    pub ace: bool,
}

/// The longest song YuE2 makes, in seconds.
const YUE_SECONDS: f32 = 360.0;

const INDIAN: [&str; 40] = [
    "hindi", "punjabi", "urdu", "bengali", "bangla", "tamil", "telugu", "marathi", "gujarati", "kannada", "malayalam", "bhojpuri", "haryanvi", "rajasthani", "sanskrit",
    "bollywood", "desi", "bhangra", "ghazal", "qawwali", "sufi", "bhajan", "aarti", "kirtan", "lori", "sangeet", "mehndi", "holi", "diwali", "raksha", "garba", "dhol",
    "tabla", "sitar", "shayari", "filmi", "devotional", "lavani", "hinglish", "tollywood",
];

/// Common words of Hindi and Punjabi lyrics in Roman letters.
const ROMAN: [&str; 32] = [
    "hai", "hain", "mera", "meri", "mere", "tera", "teri", "tere", "tum", "tujhe", "mujhe", "nahi", "nahin", "kya", "kyun", "dil", "pyaar", "pyar", "ishq", "aur", "mein", "raat",
    "zindagi", "saath", "jaan", "hum", "tenu", "mainu", "naal", "nachle", "aaja", "yaar",
];

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphabetic()).filter(|word| !word.is_empty()).map(str::to_lowercase)
}

/// Whether the song is sung in Hindi, Punjabi, Urdu or a sister language.
fn indian(request: &SongRequest) -> bool {
    let language = request.language.trim();
    if !language.is_empty() && language != "auto" {
        return words(language).any(|word| INDIAN.contains(&word.as_str()));
    }
    // Lyrics say it best: an Indian script, or several common Roman words.
    let lyrics = &request.lyrics;
    if !lyrics.trim().is_empty() {
        if lyrics.chars().any(|c| ('\u{0900}'..='\u{0DFF}').contains(&c)) {
            return true;
        }
        let mut found: Vec<_> = words(lyrics).filter(|word| ROMAN.contains(&word.as_str())).collect();
        found.sort();
        found.dedup();
        return found.len() >= 3;
    }
    if let Some(preset) = styles::find(&request.preset) {
        return words(preset.language).any(|word| INDIAN.contains(&word.as_str()));
    }
    let text = format!("{} {}", request.description, request.style);
    text.chars().any(|c| ('\u{0900}'..='\u{0DFF}').contains(&c)) || words(&text).any(|word| INDIAN.contains(&word.as_str()))
}

/// `parent` is the engine of the track a variation starts from.
pub fn choose(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>) -> Result<Choice, String> {
    let pick = |engine, reason: &str| Ok(Choice { engine, reason: reason.into() });
    if let Some(engine) = parent {
        return pick(engine, "a variation stays with the engine that made the song");
    }
    let asked = if request.engine.trim().is_empty() { default } else { request.engine.trim() };
    let text = request.style.chars().count().max(request.description.chars().count()) + request.lyrics.chars().count();
    if request.cover_audio.is_some() {
        return if asked == "ace" { Err("Remakes use YuE2. Choose Auto or YuE2 for this song.".into()) } else { pick(Engine::Yue2, "remakes use YuE2") };
    }
    match asked {
        "ace" if text > ace::MAX_TEXT => return Err(format!("ACE Music reads at most {} characters of style and lyrics together; this song has {text}. Shorten the lyrics, or choose YuE2.", ace::MAX_TEXT)),
        "ace" => return pick(Engine::Ace, "your choice"),
        "yue2" if request.duration > YUE_SECONDS => return Err("YuE2 makes songs of up to 6 minutes. Choose a shorter length, or ACE Music.".into()),
        "yue2" => return pick(Engine::Yue2, "your choice"),
        _ => {}
    }
    if !ready.ace {
        return if request.duration > YUE_SECONDS { Err("Songs over 6 minutes need ACE Music. Open Models to download it.".into()) } else { pick(Engine::Yue2, "ACE Music is not downloaded") };
    }
    if request.duration > YUE_SECONDS {
        return pick(Engine::Ace, "songs over 6 minutes need it");
    }
    if !ready.yue2 {
        return pick(Engine::Ace, "YuE2 is not downloaded");
    }
    if text > ace::MAX_TEXT {
        return pick(Engine::Yue2, "the lyrics are too long for ACE Music");
    }
    if indian(request) {
        pick(Engine::Yue2, "for Hindi, Punjabi and other Indian languages")
    } else {
        pick(Engine::Ace, "for this language")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: Ready = Ready { yue2: true, ace: true };

    fn request(json: serde_json::Value) -> SongRequest {
        let mut base = serde_json::json!({ "description": "a song" });
        base.as_object_mut().unwrap().extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn auto(json: serde_json::Value) -> Engine {
        choose(&request(json), "auto", BOTH, None).unwrap().engine
    }

    #[test]
    fn auto_follows_the_language() {
        use serde_json::json;
        assert_eq!(auto(json!({ "description": "an 80s synth-pop anthem" })), Engine::Ace);
        assert_eq!(auto(json!({ "description": "a Punjabi bhangra party song with dhol" })), Engine::Yue2);
        assert_eq!(auto(json!({ "language": "Hindi (Devanagari)" })), Engine::Yue2);
        assert_eq!(auto(json!({ "language": "English", "description": "bollywood strings" })), Engine::Ace);
        assert_eq!(auto(json!({ "lyrics": "बाबू सिंह मेरा प्यारा" })), Engine::Yue2);
        assert_eq!(auto(json!({ "lyrics": "Tera mera saath hai, dil nahi maane" })), Engine::Yue2);
        assert_eq!(auto(json!({ "lyrics": "[Verse]\nWalking home in the golden light" })), Engine::Ace);
        assert_eq!(auto(json!({ "preset": "sufi" })), Engine::Yue2);
        assert_eq!(auto(json!({ "preset": "country" })), Engine::Ace);
    }

    #[test]
    fn limits_and_missing_engines() {
        use serde_json::json;
        let long = "word ".repeat(1000);
        assert_eq!(auto(json!({ "lyrics": long })), Engine::Yue2);
        assert!(choose(&request(json!({ "lyrics": long, "engine": "ace" })), "auto", BOTH, None).is_err());
        assert_eq!(auto(json!({ "duration": 480, "language": "Hindi" })), Engine::Ace);
        assert!(choose(&request(json!({ "duration": 480 })), "yue2", BOTH, None).is_err());
        let only = |yue2, ace| choose(&request(json!({})), "auto", Ready { yue2, ace }, None).unwrap().engine;
        assert_eq!((only(true, false), only(false, true)), (Engine::Yue2, Engine::Ace));
        assert_eq!(auto(json!({ "cover_audio": "/tmp/a.mp3" })), Engine::Yue2);
        assert!(choose(&request(json!({ "cover_audio": "/tmp/a.mp3", "engine": "ace" })), "auto", BOTH, None).is_err());
        assert_eq!(choose(&request(json!({ "engine": "yue2" })), "ace", BOTH, None).unwrap().engine, Engine::Yue2);
        assert_eq!(choose(&request(json!({})), "yue2", BOTH, Some(Engine::Ace)).unwrap().engine, Engine::Ace);
    }
}
