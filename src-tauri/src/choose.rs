//! Which music engine makes a song: the one asked for, or the better one for
//! its language when the choice is left to Cadenza.

use serde::{Deserialize, Serialize};

use crate::jobs::SongRequest;
use crate::{ace, songwriter, styles};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Yue2,
    Ace,
    Step,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Yue2 => "YuE2",
            Engine::Ace => "ACE Music",
            Engine::Step => "ACE-Step",
        }
    }

    /// The engine a saved track names; tracks from before the choice are YuE2's.
    pub fn of_track(name: &str) -> Self {
        match name {
            "ace" => Engine::Ace,
            "step" => Engine::Step,
            _ => Engine::Yue2,
        }
    }

    /// Whether the licence of its weights lets people earn money with the
    /// songs. YuE2 is CC BY-NC 4.0; ACE Music allows it up to a revenue of
    /// USD 500,000 a year, and ACE-Step is MIT.
    pub fn commercial(self) -> bool {
        self != Engine::Yue2
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub engine: Engine,
    pub reason: String,
    /// What the user should know before starting, such as lyrics too long to fit.
    #[serde(default)]
    pub warning: String,
}

/// Which engines have everything they need.
#[derive(Debug, Clone, Copy)]
pub struct Ready {
    pub yue2: bool,
    pub ace: bool,
    pub step: bool,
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

/// `parent` is the engine of the track a variation starts from. A song for
/// commercial use never comes from an engine whose licence forbids it.
pub fn choose(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>, commercial: bool) -> Result<Choice, String> {
    let mut choice = allowed(request, default, ready, parent, commercial)?;
    let (need, most) = (songwriter::singing_time(&request.lyrics), if choice.engine == Engine::Yue2 { YUE_SECONDS } else { ace::MAX_SECONDS });
    if parent.is_none() && !request.instrumental && need > most {
        choice.warning = format!("These lyrics need about {} minutes and {} stops at {}, so the end may be missing. Shorten them, or make two songs.", (need / 60.0).ceil(), choice.engine.name(), most / 60.0);
    }
    Ok(choice)
}

fn allowed(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>, commercial: bool) -> Result<Choice, String> {
    if !commercial {
        return best(request, default, ready, parent);
    }
    if request.cover_audio.is_some() {
        return Err("Remakes use YuE2, which is for personal use only. Choose “Just for me” to make one.".into());
    }
    if parent.is_some_and(|engine| !engine.commercial()) {
        return Err("This song was made with YuE2, so its variations are for personal use only. Choose “Just for me” first.".into());
    }
    let asked = if request.engine.trim().is_empty() { default } else { request.engine.trim() };
    if asked == "yue2" && parent.is_none() {
        return Err("YuE2 is for personal use only. Choose Auto, ACE Music or ACE-Step for a song you want to earn money with.".into());
    }
    if !ready.ace && !ready.step {
        return Err("Songs for commercial use need ACE Music or ACE-Step. Open Models to download one.".into());
    }
    // Asking for ACE Music also applies its limits on length and lyrics.
    let engine = match asked {
        "ace" | "step" => asked,
        _ if ready.step => "step",
        _ => "ace",
    };
    let choice = best(&SongRequest { engine: engine.into(), ..request.clone() }, engine, ready, parent)?;
    Ok(if asked == engine || parent.is_some() { choice } else { Choice { reason: "its licence allows commercial use".into(), ..choice } })
}

/// Characters of style and lyrics together.
fn length(request: &SongRequest) -> usize {
    request.style.chars().count().max(request.description.chars().count()) + request.lyrics.chars().count()
}

fn best(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>) -> Result<Choice, String> {
    let pick = |engine, reason: &str| Ok(Choice { engine, reason: reason.into(), warning: String::new() });
    if let Some(engine) = parent {
        return pick(engine, "a variation stays with the engine that made the song");
    }
    let asked = if request.engine.trim().is_empty() { default } else { request.engine.trim() };
    let text = length(request);
    if request.cover_audio.is_some() {
        return if asked == "ace" || asked == "step" { Err("Remakes use YuE2. Choose Auto or YuE2 for this song.".into()) } else { pick(Engine::Yue2, "remakes use YuE2") };
    }
    match asked {
        "ace" if text > ace::MAX_TEXT => return Err(format!("ACE Music reads at most {} characters of style and lyrics together; this song has {text}. Shorten the lyrics, or choose YuE2.", ace::MAX_TEXT)),
        "ace" => return pick(Engine::Ace, "your choice"),
        "step" => return pick(Engine::Step, "your choice"),
        "yue2" if request.duration > YUE_SECONDS => return Err("YuE2 makes songs of up to 6 minutes. Choose a shorter length, or ACE Music.".into()),
        "yue2" => return pick(Engine::Yue2, "your choice"),
        _ => {}
    }
    // ACE-Step comes first in every language: several times faster than the
    // others, up to 10 minutes long, and free to use for any purpose.
    if ready.step {
        return pick(Engine::Step, "the fastest model you have");
    }
    // Lyrics that YuE2 has no time for go to a model that has.
    if request.duration <= YUE_SECONDS && !request.instrumental && songwriter::singing_time(&request.lyrics) > YUE_SECONDS {
        if ready.ace && text <= ace::MAX_TEXT {
            return pick(Engine::Ace, "these lyrics need more than 6 minutes");
        }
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

    const BOTH: Ready = Ready { yue2: true, ace: true, step: false };

    fn request(json: serde_json::Value) -> SongRequest {
        let mut base = serde_json::json!({ "description": "a song" });
        base.as_object_mut().unwrap().extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn auto(json: serde_json::Value) -> Engine {
        choose(&request(json), "auto", BOTH, None, false).unwrap().engine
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
        let long = "word word word word word word word word\n".repeat(60) + &"longwordlongword ".repeat(110);
        assert_eq!(auto(json!({ "lyrics": long })), Engine::Yue2);
        assert!(choose(&request(json!({ "lyrics": long, "engine": "ace" })), "auto", BOTH, None, false).is_err());
        assert_eq!(auto(json!({ "duration": 480, "language": "Hindi" })), Engine::Ace);
        assert!(choose(&request(json!({ "duration": 480 })), "yue2", BOTH, None, false).is_err());
        let only = |yue2, ace| choose(&request(json!({})), "auto", Ready { yue2, ace, step: false }, None, false).unwrap().engine;
        assert_eq!((only(true, false), only(false, true)), (Engine::Yue2, Engine::Ace));
        assert_eq!(auto(json!({ "cover_audio": "/tmp/a.mp3" })), Engine::Yue2);
        assert!(choose(&request(json!({ "cover_audio": "/tmp/a.mp3", "engine": "ace" })), "auto", BOTH, None, false).is_err());
        assert_eq!(choose(&request(json!({ "engine": "yue2" })), "ace", BOTH, None, false).unwrap().engine, Engine::Yue2);
        assert_eq!(choose(&request(json!({})), "yue2", BOTH, Some(Engine::Ace), false).unwrap().engine, Engine::Ace);
    }

    #[test]
    fn step_comes_first_when_it_is_here() {
        use serde_json::json;
        let pick = |json, yue2, ace, commercial| choose(&request(json), "auto", Ready { yue2, ace, step: true }, None, commercial).unwrap().engine;
        assert_eq!(pick(json!({ "engine": "step" }), true, true, false), Engine::Step);
        for song in [json!({}), json!({ "language": "Hindi" }), json!({ "language": "Punjabi" }), json!({ "lyrics": "word ".repeat(1000) })] {
            assert_eq!(pick(song.clone(), true, true, false), Engine::Step);
            assert_eq!(pick(song, true, true, true), Engine::Step);
        }
        assert_eq!(pick(json!({}), false, false, false), Engine::Step);
        // Asking for another one, and remakes, still work.
        assert_eq!(pick(json!({ "engine": "ace" }), true, true, true), Engine::Ace);
        assert_eq!(pick(json!({ "engine": "yue2" }), true, true, false), Engine::Yue2);
        assert_eq!(pick(json!({ "cover_audio": "/tmp/a.mp3" }), true, true, false), Engine::Yue2);
        assert_eq!(pick(json!({ "duration": 480 }), true, false, false), Engine::Step);
        assert_eq!(pick(json!({ "language": "Hindi" }), true, false, true), Engine::Step);
        assert_eq!(pick(json!({ "lyrics": "word ".repeat(1000) }), true, true, true), Engine::Step);
        assert!(choose(&request(json!({ "cover_audio": "/tmp/a.mp3", "engine": "step" })), "auto", BOTH, None, false).is_err());
    }

    #[test]
    fn very_long_lyrics_leave_yue2_or_warn() {
        use serde_json::json;
        let lyrics = "मेरा दिल गाता है\n".repeat(80);
        let pick = |engine: &str, ready| choose(&request(json!({ "lyrics": lyrics, "engine": engine })), "auto", ready, None, false).unwrap();
        assert_eq!(pick("auto", BOTH).engine, Engine::Ace);
        assert_eq!(pick("auto", Ready { yue2: true, ace: false, step: true }).engine, Engine::Step);
        assert!(pick("auto", BOTH).warning.is_empty());
        let alone = pick("auto", Ready { yue2: true, ace: false, step: false });
        assert!(alone.engine == Engine::Yue2 && alone.warning.contains("stops at 6"), "{}", alone.warning);
        assert!(pick("yue2", BOTH).warning.contains("YuE2"));
    }

    #[test]
    fn commercial_songs_never_use_yue2() {
        use serde_json::json;
        let sell = |json, ready, parent| choose(&request(json), "auto", ready, parent, true);
        for song in [json!({}), json!({ "language": "Hindi" }), json!({ "lyrics": "बाबू सिंह" }), json!({ "engine": "ace" })] {
            assert_eq!(sell(song, BOTH, None).unwrap().engine, Engine::Ace);
        }
        assert_eq!(sell(json!({}), BOTH, Some(Engine::Ace)).unwrap().engine, Engine::Ace);
        assert!(sell(json!({ "engine": "yue2" }), BOTH, None).is_err());
        assert!(sell(json!({}), BOTH, Some(Engine::Yue2)).is_err());
        assert!(sell(json!({ "cover_audio": "/tmp/a.mp3" }), BOTH, None).is_err());
        assert!(sell(json!({}), Ready { yue2: true, ace: false, step: false }, None).is_err());
        // Too long for ACE Music: refused, not handed to YuE2.
        assert!(sell(json!({ "lyrics": "word ".repeat(1000) }), BOTH, None).is_err());
        assert!(choose(&request(json!({})), "yue2", BOTH, None, true).is_err());
    }
}
