//! Named sets of share settings that the user creates.

use crate::{
    audio_select::{AudioSelection, Mode},
    config::Config,
    share::{FPS, MAX_PICTURES, MBIT, check_height},
};

#[derive(Clone, PartialEq, Debug)]
pub struct Profile {
    pub name: String,
    /// What to show. Windows: a `Source::key` for each picture. Linux: the
    /// portal's restore token for all of them, which changes with every use.
    /// Empty if nothing is remembered.
    pub sources: Vec<String>,
    pub audio: AudioSelection,
    /// Other choices for single pictures, by their names.
    pub sounds: Vec<(String, AudioSelection)>,
    pub fps: u32,
    pub mbit: u32,
    /// Largest height that is transmitted, 0 for the original size.
    pub height: u32,
}

/// The first one had no number when there could only be one.
const SOURCES: [&str; MAX_PICTURES] = ["source", "source2", "source3", "source4"];

const PREFIX: &str = "profile";
/// Cannot be typed into a name.
const SEPARATOR: char = '\t';

/// Pictures come and go, so there may be more of these than pictures.
pub const MAX_SOUNDS: usize = 16;

fn load_audio<'a>(get: &dyn Fn(&str) -> Option<&'a str>) -> AudioSelection {
    let list = |field| {
        let names = get(field).unwrap_or_default().split(SEPARATOR);
        names.filter(|n| !n.is_empty()).map(str::to_owned).collect()
    };
    AudioSelection {
        mode: match get("audio") {
            Some("off") => Mode::Off,
            Some("only") => Mode::Only,
            Some("auto") => Mode::Auto,
            // Also what profiles from before `auto` mean.
            _ => Mode::System,
        },
        include: list("include"),
        exclude: list("exclude"),
        own: get("own_sound") == Some("true"),
        programs: Vec::new(),
    }
}

fn save_audio(audio: &AudioSelection) -> [(&'static str, String); 4] {
    let list = |names: &[String]| names.join(&SEPARATOR.to_string());
    let mode = match audio.mode {
        Mode::Auto => "auto",
        Mode::System => "system",
        Mode::Only => "only",
        Mode::Off => "off",
    };
    [
        ("audio", mode.into()),
        ("include", list(&audio.include)),
        ("exclude", list(&audio.exclude)),
        ("own_sound", audio.own.to_string()),
    ]
}

pub fn load(cfg: &Config) -> Vec<Profile> {
    let read = |i: usize| {
        let get = |field: &str| cfg.get(&format!("{PREFIX}{i}.{field}"));
        let number = |field, default| get(field).and_then(|v| v.parse().ok()).unwrap_or(default);
        Some(Profile {
            name: get("name")?.to_owned(),
            sources: SOURCES.into_iter().filter_map(get).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
            audio: load_audio(&get),
            sounds: (0..MAX_SOUNDS)
                .filter_map(|k| {
                    let get = |field: &str| cfg.get(&format!("{PREFIX}{i}.sound{k}.{field}"));
                    Some((get("picture")?.to_owned(), load_audio(&get)))
                })
                .collect(),
            fps: number("fps", 60).clamp(*FPS.start(), *FPS.end()),
            mbit: number("mbit", 15).clamp(*MBIT.start(), *MBIT.end()),
            height: check_height(number("height", 0)),
        })
    };
    (0..).map_while(read).collect()
}

pub fn save(cfg: &mut Config, profiles: &[Profile]) {
    let entries = profiles.iter().enumerate().flat_map(|(i, p)| {
        let rest = [
            ("name", p.name.clone()),
            ("fps", p.fps.to_string()),
            ("mbit", p.mbit.to_string()),
            ("height", p.height.to_string()),
        ];
        let sources = SOURCES.into_iter().zip(p.sources.iter().cloned());
        let common = sources.chain(rest).chain(save_audio(&p.audio));
        let common = common.map(move |(field, value)| (format!("{PREFIX}{i}.{field}"), value));
        let sounds = p.sounds.iter().take(MAX_SOUNDS).enumerate().flat_map(move |(k, (picture, audio))| {
            let fields = std::iter::once(("picture", picture.clone())).chain(save_audio(audio));
            fields.map(move |(field, value)| (format!("{PREFIX}{i}.sound{k}.{field}"), value))
        });
        common.chain(sounds)
    });
    cfg.replace(PREFIX, entries);
}

/// A restore token in the form that [`Profile::sources`] has. There may be none.
pub fn token_sources(token: String) -> Vec<String> {
    Vec::from_iter(Some(token).filter(|t| !t.is_empty()))
}

/// Remembers a new restore token for one profile, if it still exists.
#[cfg_attr(windows, allow(dead_code))]
pub fn set_token(cfg: &mut Config, name: &str, token: String) {
    let mut profiles = load(cfg);
    if let Some(i) = find(&profiles, name) {
        profiles[i].sources = token_sources(token);
        save(cfg, &profiles);
    }
}

pub fn find(profiles: &[Profile], name: &str) -> Option<usize> {
    profiles.iter().position(|p| p.name.to_lowercase() == name.trim().to_lowercase())
}

/// The name as it will be stored, or why it cannot be used. `current` is the
/// profile that is being renamed.
pub fn check_name(profiles: &[Profile], name: &str, current: Option<usize>) -> Result<String, &'static str> {
    unique_name(profiles.iter().map(|p| p.name.as_str()), name, current)
}

/// The same for any list of names. `current` is the place of the one that may stay.
pub fn unique_name<'a>(
    mut taken: impl Iterator<Item = &'a str>,
    name: &str,
    current: Option<usize>,
) -> Result<String, &'static str> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    match taken.position(|n| n.to_lowercase() == name.to_lowercase()) {
        _ if name.is_empty() => Err("Bitte einen Namen eingeben"),
        Some(i) if Some(i) != current => Err("Diesen Namen gibt es schon"),
        _ => Ok(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(name: &str) -> Profile {
        Profile {
            name: name.into(),
            sources: vec!["a=b".into()],
            audio: AudioSelection::default(),
            sounds: Vec::new(),
            fps: 60,
            mbit: 15,
            height: 0,
        }
    }

    #[test]
    fn profiles_survive_saving_and_deleted_ones_are_gone() {
        let mut cfg = Config::in_memory();
        cfg.set("fps", 30);
        assert!(load(&cfg).is_empty());
        let mut custom = profile("Mit = Zeichen");
        custom.audio.include = vec!["firefox".into(), "Mein Spiel, Teil 2".into()];
        custom.audio.mode = Mode::Only;
        custom.audio.own = true;
        custom.fps = 144;
        custom.height = 1080;
        custom.sources.push("window:app\ttitle".into());
        custom.sounds = vec![("Firefox".into(), AudioSelection { mode: Mode::Off, ..custom.audio.clone() })];
        let mut nothing = profile("Ohne Bild");
        nothing.sources.clear();
        let mut all = vec![profile("Eins"), custom, nothing];
        all[2].audio.mode = Mode::System;
        save(&mut cfg, &all);
        assert_eq!(load(&cfg), all);
        all.remove(0);
        save(&mut cfg, &all);
        assert_eq!(load(&cfg), all);
        assert_eq!(cfg.get("fps"), Some("30"));
    }

    #[test]
    fn broken_numbers_are_corrected() {
        let mut cfg = Config::in_memory();
        cfg.set("profile0.name", "x");
        cfg.set("profile0.fps", 0);
        cfg.set("profile0.mbit", "viel");
        assert_eq!((load(&cfg)[0].fps, load(&cfg)[0].mbit), (*FPS.start(), 15));
        assert!(!load(&cfg)[0].audio.own, "older profiles do not contain it");
        assert_eq!(load(&cfg)[0].audio.mode, Mode::System, "what older profiles mean");
    }

    #[test]
    fn names_are_unique_and_not_empty() {
        let all = [profile("Eins"), profile("Zwei")];
        assert_eq!(check_name(&all, "  Drei  mal ", None).unwrap(), "Drei mal");
        assert!(check_name(&all, " ", None).is_err());
        assert!(check_name(&all, "eins", None).is_err());
        assert!(check_name(&all, "eins", Some(0)).is_ok());
    }
}
