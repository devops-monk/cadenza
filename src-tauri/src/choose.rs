//! Which music engine makes a song: the one asked for, or the better one of
//! those that are here when the choice is left to Cadenza.

use serde::{Deserialize, Serialize};

use crate::jobs::SongRequest;
use crate::{songwriter, step};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Yue2,
    Step,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Yue2 => "YuE2",
            Engine::Step => "ACE-Step",
        }
    }

    /// The engine a saved track names; tracks from before the choice are
    /// YuE2's. `None` for one Cadenza no longer has: such songs still play.
    pub fn of_track(name: &str) -> Option<Self> {
        match name {
            "yue2" | "" => Some(Engine::Yue2),
            "step" => Some(Engine::Step),
            _ => None,
        }
    }

    /// Whether the licence of its weights lets people earn money with the
    /// songs. YuE2 is CC BY-NC 4.0, and ACE-Step is MIT.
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
    pub step: bool,
}

/// The longest song YuE2 makes, in seconds.
const YUE_SECONDS: f32 = 360.0;

/// `parent` is the engine of the track a variation starts from. A song for
/// commercial use never comes from an engine whose licence forbids it.
pub fn choose(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>, commercial: bool) -> Result<Choice, String> {
    let mut choice = allowed(request, default, ready, parent, commercial)?;
    let (need, most) = (songwriter::singing_time(&request.lyrics), if choice.engine == Engine::Yue2 { YUE_SECONDS } else { step::MAX_SECONDS });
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
        return Err("YuE2 is for personal use only. Choose Auto or ACE-Step for a song you want to earn money with.".into());
    }
    if !ready.step {
        return Err("Songs for commercial use need ACE-Step. Open Models to download it.".into());
    }
    let choice = best(&SongRequest { engine: "step".into(), ..request.clone() }, "step", ready, parent)?;
    Ok(if asked == "step" || parent.is_some() { choice } else { Choice { reason: "its licence allows commercial use".into(), ..choice } })
}

fn best(request: &SongRequest, default: &str, ready: Ready, parent: Option<Engine>) -> Result<Choice, String> {
    let pick = |engine, reason: &str| Ok(Choice { engine, reason: reason.into(), warning: String::new() });
    if let Some(engine) = parent {
        return pick(engine, "a variation stays with the engine that made the song");
    }
    let asked = if request.engine.trim().is_empty() { default } else { request.engine.trim() };
    if request.cover_audio.is_some() {
        return if asked == "step" { Err("Remakes use YuE2. Choose Auto or YuE2 for this song.".into()) } else { pick(Engine::Yue2, "remakes use YuE2") };
    }
    match asked {
        "step" => return pick(Engine::Step, "your choice"),
        "yue2" if request.duration > YUE_SECONDS => return Err("YuE2 makes songs of up to 6 minutes. Choose a shorter length, or ACE-Step.".into()),
        "yue2" => return pick(Engine::Yue2, "your choice"),
        _ => {}
    }
    // ACE-Step comes first in every language: several times faster than YuE2,
    // up to 10 minutes long, and free to use for any purpose.
    if ready.step {
        pick(Engine::Step, "the fastest model you have")
    } else if request.duration > YUE_SECONDS {
        Err("Songs over 6 minutes need ACE-Step. Open Models to download it.".into())
    } else {
        pick(Engine::Yue2, "ACE-Step is not downloaded")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOTH: Ready = Ready { yue2: true, step: true };
    const YUE: Ready = Ready { yue2: true, step: false };

    fn request(json: serde_json::Value) -> SongRequest {
        let mut base = serde_json::json!({ "description": "a song" });
        base.as_object_mut().unwrap().extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn auto_takes_step_first_and_yue2_without_it() {
        for song in [json!({}), json!({ "language": "Hindi" }), json!({ "lyrics": "word ".repeat(1000) }), json!({ "engine": "auto" })] {
            assert_eq!(choose(&request(song.clone()), "auto", BOTH, None, false).unwrap().engine, Engine::Step);
            assert_eq!(choose(&request(song), "auto", YUE, None, false).unwrap().engine, Engine::Yue2);
        }
        assert_eq!(choose(&request(json!({ "duration": 480 })), "auto", BOTH, None, false).unwrap().engine, Engine::Step);
        assert!(choose(&request(json!({ "duration": 480 })), "auto", YUE, None, false).unwrap_err().contains("ACE-Step"));
    }

    #[test]
    fn the_asked_engine_is_used_within_its_limits() {
        assert_eq!(choose(&request(json!({ "engine": "yue2" })), "step", BOTH, None, false).unwrap().engine, Engine::Yue2);
        assert_eq!(choose(&request(json!({ "engine": "step" })), "yue2", BOTH, None, false).unwrap().engine, Engine::Step);
        assert_eq!(choose(&request(json!({})), "yue2", BOTH, Some(Engine::Step), false).unwrap().engine, Engine::Step);
        assert!(choose(&request(json!({ "duration": 480 })), "yue2", BOTH, None, false).is_err());
        assert_eq!(choose(&request(json!({ "cover_audio": "/tmp/a.mp3" })), "auto", BOTH, None, false).unwrap().engine, Engine::Yue2);
        assert!(choose(&request(json!({ "cover_audio": "/tmp/a.mp3", "engine": "step" })), "auto", BOTH, None, false).is_err());
    }

    #[test]
    fn a_removed_engine_means_auto_for_new_songs() {
        assert_eq!(choose(&request(json!({ "engine": "ace" })), "auto", BOTH, None, false).unwrap().engine, Engine::Step);
        assert_eq!(choose(&request(json!({})), "ace", YUE, None, false).unwrap().engine, Engine::Yue2);
        assert_eq!((Engine::of_track("ace"), Engine::of_track("step"), Engine::of_track("")), (None, Some(Engine::Step), Some(Engine::Yue2)));
    }

    #[test]
    fn very_long_lyrics_warn_on_yue2() {
        let lyrics = "मेरा दिल गाता है\n".repeat(80);
        let pick = |engine: &str, ready| choose(&request(json!({ "lyrics": lyrics, "engine": engine })), "auto", ready, None, false).unwrap();
        assert!(pick("auto", BOTH).warning.is_empty());
        let alone = pick("auto", YUE);
        assert!(alone.engine == Engine::Yue2 && alone.warning.contains("stops at 6"), "{}", alone.warning);
        assert!(pick("yue2", BOTH).warning.contains("YuE2"));
    }

    #[test]
    fn commercial_songs_never_use_yue2() {
        let sell = |json, ready, parent| choose(&request(json), "auto", ready, parent, true);
        for song in [json!({}), json!({ "language": "Hindi" }), json!({ "engine": "step" }), json!({ "engine": "ace" }), json!({ "lyrics": "word ".repeat(1000) })] {
            assert_eq!(sell(song, BOTH, None).unwrap().engine, Engine::Step);
        }
        assert_eq!(sell(json!({}), BOTH, Some(Engine::Step)).unwrap().engine, Engine::Step);
        assert!(sell(json!({ "engine": "yue2" }), BOTH, None).is_err());
        assert!(sell(json!({}), BOTH, Some(Engine::Yue2)).is_err());
        assert!(sell(json!({ "cover_audio": "/tmp/a.mp3" }), BOTH, None).is_err());
        assert!(sell(json!({}), YUE, None).is_err());
        assert!(choose(&request(json!({})), "yue2", BOTH, None, true).is_err());
    }
}
