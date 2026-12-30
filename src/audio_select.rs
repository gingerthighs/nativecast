//! What can be heard in the stream: applications, and on Linux also the
//! channels of virtual mixers and output devices.

/// Entry that stands for every known Discord client.
pub const CHAT: &str = "Discord";

/// What we call ourselves. Not an entry, see [`AudioSelection::own`].
const OWN: &str = "nativecast";

/// Marks entries that are a channel or device instead of an application.
const DEVICE: &str = "device:";

/// Parts of names that identify a Discord client.
const CHAT_APPS: [&str; 4] = ["discord", "vesktop", "legcord", "webrtc voiceengine"];

pub fn is_chat(identity: &str) -> bool {
    let identity = identity.to_lowercase();
    CHAT_APPS.iter().any(|a| identity.contains(a))
}

#[cfg_attr(windows, allow(dead_code))]
pub fn device_entry(name: &str) -> String {
    format!("{DEVICE}{name}")
}

pub fn is_device(entry: &str) -> bool {
    entry.starts_with(DEVICE)
}

/// Entry as shown to the user.
pub fn label(entry: &str) -> &str {
    entry.strip_prefix(DEVICE).unwrap_or(entry)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// A window brings the sound of its application, a monitor that of the whole
    /// system. For the latter it is the same as `System`.
    Auto,
    /// All applications except the excluded ones.
    System,
    /// Nothing but the included entries.
    Only,
    Off,
}

/// Entries are names, so a selection still fits after a restart.
#[derive(Clone, PartialEq, Debug)]
pub struct AudioSelection {
    pub mode: Mode,
    /// Used by [`Mode::Only`].
    pub include: Vec<String>,
    /// Used by [`Mode::System`].
    pub exclude: Vec<String>,
    /// Whether the streams that we play ourselves are part of it. Whoever we
    /// watch would then hear themselves.
    pub own: bool,
    /// Applications that are also known by their processes. Only for
    /// [`Mode::Only`], and never saved.
    pub programs: Vec<Program>,
}

/// What belongs to a picture if nothing else was chosen.
#[derive(Clone, PartialEq, Debug)]
pub enum PictureSound {
    System,
    /// Nothing if nobody knows whose window it is.
    Program(Option<Program>),
}

/// One of the sounds that are transmitted separately.
#[derive(Clone, PartialEq, Debug)]
pub struct Sound {
    /// The first picture that it belongs to.
    pub number: u8,
    pub name: String,
    /// Contains all the others, so viewers hear either this one or those.
    pub whole: bool,
    pub selection: AudioSelection,
}

/// The sound of each picture: what the host has chosen for it, or else what
/// belongs to it. `common` applies to all of them.
pub fn of_picture(common: &AudioSelection, chosen: Option<&AudioSelection>, natural: &PictureSound) -> AudioSelection {
    let off = || AudioSelection { mode: Mode::Off, ..Default::default() };
    match (chosen, natural) {
        (Some(chosen), _) if chosen.mode != Mode::Auto => chosen.clone(),
        (_, PictureSound::System) => AudioSelection { mode: Mode::System, ..common.clone() },
        (_, PictureSound::Program(Some(p))) if !p.is_chat() => AudioSelection::only(vec![p.clone()]),
        _ => off(),
    }
}

/// All different sounds of some pictures, given by number, name and selection.
pub fn sounds(pictures: impl IntoIterator<Item = (u8, String, AudioSelection)>) -> Vec<Sound> {
    let mut all: Vec<Sound> = Vec::new();
    for (number, name, selection) in pictures {
        if selection.mode != Mode::Off && !all.iter().any(|s| s.selection == selection) {
            all.push(Sound { number, name, whole: selection.mode == Mode::System, selection });
        }
    }
    all
}

/// One sound for viewers that cannot tell them apart.
pub fn together(sounds: &[Sound]) -> Option<AudioSelection> {
    if let Some(whole) = sounds.iter().find(|s| s.whole) {
        return Some(whole.selection.clone());
    }
    sounds.iter().map(|s| s.selection.clone()).reduce(|mut all, s| {
        all.include.extend(s.include);
        all.programs.extend(s.programs);
        all.own |= s.own;
        all
    })
}

/// The application that a shared window belongs to.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Program {
    /// What its sound may be called.
    pub names: Vec<String>,
    /// Only on Linux, like the next one. `audio_mix` finds out on Windows.
    pub processes: Vec<u32>,
    /// Processes of all other windows. Whatever they started is theirs.
    pub others: Vec<u32>,
}

impl Program {
    /// Discord is only transmitted if somebody asks for exactly that.
    pub fn is_chat(&self) -> bool {
        self.names.iter().any(|n| is_chat(n))
    }

    /// Whether a process belongs to it, `ancestors` being the process itself and
    /// all that it descends from. The nearest one with a window decides, because
    /// launchers start applications of their own.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn owns(&self, ancestors: impl IntoIterator<Item = u32>) -> bool {
        let nearest = ancestors.into_iter().find(|p| self.processes.contains(p) || self.others.contains(p));
        nearest.is_some_and(|p| self.processes.contains(&p))
    }
}

impl Default for AudioSelection {
    /// Never Discord nor ourselves, so viewers do not hear themselves.
    fn default() -> Self {
        Self { mode: Mode::Auto, include: Vec::new(), exclude: vec![CHAT.into()], own: false, programs: Vec::new() }
    }
}

impl AudioSelection {
    /// Nothing but these applications.
    pub fn only(programs: Vec<Program>) -> Self {
        let include = programs.iter().flat_map(|p| p.names.iter().cloned()).collect();
        Self { mode: Mode::Only, include, exclude: Vec::new(), own: false, programs }
    }

    /// Whether an application belongs into the stream. It may be known under
    /// several names. `chat` marks Discord.
    pub fn wants(&self, names: &[&str], chat: bool) -> bool {
        match self.mode {
            Mode::Off => false,
            Mode::Only => covers(&self.include, names, chat),
            // Without a name nobody can tell whether it should be left out.
            Mode::System | Mode::Auto => {
                self.exclude.is_empty() || (names.iter().any(|n| !n.is_empty()) && !covers(&self.exclude, names, chat))
            }
        }
    }

    /// The list that belongs to the current mode.
    pub fn list(&self) -> &[String] {
        match self.mode {
            Mode::System | Mode::Auto => &self.exclude,
            Mode::Only => &self.include,
            Mode::Off => &[],
        }
    }

    /// Adds an entry to the list of the current mode, or removes it.
    pub fn set(&mut self, entry: &str, on: bool) {
        let list = match self.mode {
            Mode::System | Mode::Auto => &mut self.exclude,
            Mode::Only => &mut self.include,
            Mode::Off => return,
        };
        let entry = entry.trim();
        list.retain(|e| !same(e, entry));
        if on && !entry.is_empty() {
            list.push(entry.to_owned());
        }
    }

    /// One line for the user.
    pub fn summary(&self) -> String {
        let mut names: Vec<_> = self.list().iter().map(|e| label(e)).collect();
        if self.own && self.mode == Mode::Only {
            names.push(OWN);
        }
        match (self.mode, &names[..]) {
            (Mode::Off, _) => "Kein Ton".into(),
            (Mode::Auto, []) if self.own => format!("Automatisch mit {OWN}"),
            (Mode::Auto, []) => "Automatisch".into(),
            (Mode::Auto, _) if self.own => format!("Automatisch mit {OWN}, ohne {}", names.join(", ")),
            (Mode::Auto, _) => format!("Automatisch, ohne {}", names.join(", ")),
            (Mode::System, []) if self.own => format!("Ganzes System mit {OWN}"),
            (Mode::System, []) => "Ganzes System".into(),
            (Mode::System, _) if self.own => format!("Ganzes System mit {OWN}, ohne {}", names.join(", ")),
            (Mode::System, _) => format!("Ganzes System ohne {}", names.join(", ")),
            (Mode::Only, []) => "Nichts ausgewählt".into(),
            (Mode::Only, _) => format!("Nur {}", names.join(", ")),
        }
    }
}

pub fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub fn contains(list: &[String], entry: &str) -> bool {
    list.iter().any(|e| same(e, entry))
}

/// Whether a list has an entry for this application.
pub fn covers(list: &[String], names: &[&str], chat: bool) -> bool {
    list.iter().any(|e| if same(e, CHAT) { chat } else { names.iter().any(|n| same(e, n)) })
}

/// Sorted entries without duplicates, with all Discord clients as one.
pub fn menu(apps: impl IntoIterator<Item = (String, bool)>) -> Vec<String> {
    let mut names: Vec<_> = apps.into_iter().map(|(name, chat)| if chat { CHAT.into() } else { name }).collect();
    names.retain(|n: &String| !n.is_empty());
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| same(a, b));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(mode: Mode, include: &[&str], exclude: &[&str]) -> AudioSelection {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        AudioSelection { mode, include: list(include), exclude: list(exclude), ..Default::default() }
    }

    #[test]
    fn several_apps_can_be_included_or_left_out() {
        let s = selection(Mode::Only, &["firefox", "mpv"], &[]);
        assert!(s.wants(&["Firefox"], false) && s.wants(&["mpv"], false));
        assert!(!s.wants(&["ytm-rs"], false) && !s.wants(&["vesktop"], true) && !s.wants(&[""], false));

        let s = selection(Mode::System, &[], &["Discord", "ytm-rs"]);
        assert!(s.wants(&["Firefox"], false));
        assert!(!s.wants(&["YouTube Music", "ytm-rs"], false) && !s.wants(&["vesktop"], true));
        assert!(!s.wants(&["", ""], false), "unknown applications might be excluded ones");
        assert!(selection(Mode::System, &[], &[]).wants(&[""], false));
    }

    #[test]
    fn each_mode_uses_only_its_own_list() {
        let mut s = selection(Mode::Only, &["Discord"], &["Discord"]);
        assert!(s.wants(&["vesktop"], true));
        s.mode = Mode::System;
        assert!(!s.wants(&["vesktop"], true) && s.wants(&["mpv"], false));
        s.set("mpv ", true);
        s.set("MPV", true);
        s.set("discord", false);
        assert_eq!((s.exclude, s.include), (vec!["MPV".to_owned()], vec!["Discord".to_owned()]));
        assert!(!selection(Mode::Off, &["mpv"], &[]).wants(&["mpv"], false));
        assert!(!selection(Mode::Only, &[], &[]).wants(&["mpv"], false));
    }

    fn program(name: &str) -> PictureSound {
        PictureSound::Program(Some(Program { names: vec![name.into()], ..Default::default() }))
    }

    #[test]
    fn windows_bring_the_sound_of_their_application() {
        let common = AudioSelection::default();
        let of = |chosen: Option<&AudioSelection>, natural: &PictureSound| of_picture(&common, chosen, natural);
        let monitor = of(None, &PictureSound::System);
        assert!(monitor.mode == Mode::System && monitor.exclude == [CHAT]);
        let game = of(None, &program("game"));
        assert!(game.wants(&["Game"], false) && !game.wants(&["firefox"], false));
        // Nobody transmits those by accident.
        assert_eq!(of(None, &program("vesktop")).mode, Mode::Off);
        assert_eq!(of(None, &PictureSound::Program(None)).mode, Mode::Off);
        let chat = selection(Mode::Only, &[CHAT], &[]);
        assert_eq!(of(Some(&chat), &program("vesktop")), chat);
        assert_eq!(of(Some(&common), &program("game")), game);
    }

    #[test]
    fn every_sound_is_there_only_once() {
        let common = AudioSelection::default();
        let of = |natural| of_picture(&common, None, &natural);
        let (monitor, game, film) = (of(PictureSound::System), of(program("game")), of(program("mpv")));
        let named = |list: &[&AudioSelection]| {
            sounds(list.iter().enumerate().map(|(i, s)| (i as u8 + 1, format!("Bild {}", i + 1), (*s).clone())))
        };
        let all = named(&[&monitor, &game, &monitor, &of(PictureSound::Program(None)), &game]);
        assert_eq!(all.iter().map(|s| (s.number, s.whole)).collect::<Vec<_>>(), [(1, true), (2, false)]);
        assert_eq!(together(&all).unwrap(), monitor);
        let both = together(&named(&[&game, &film])).unwrap();
        assert!(both.wants(&["game"], false) && both.wants(&["mpv"], false) && !both.wants(&["firefox"], false));
        assert_eq!(together(&[]), None);
    }

    #[test]
    fn discord_is_one_entry_for_all_clients() {
        assert!(is_chat("Vesktop") && is_chat("discord-phoenix") && is_chat("WEBRTC VoiceEngine") && !is_chat("mpv"));
        let apps = [("mpv", false), ("vesktop", true), ("Discord", true), ("", false), ("MPV", false)];
        assert_eq!(menu(apps.map(|(n, c)| (n.to_owned(), c))), ["Discord", "mpv"]);
    }

    #[test]
    fn summary_names_the_entries() {
        assert_eq!(AudioSelection::default().summary(), "Automatisch, ohne Discord");
        assert_eq!(selection(Mode::System, &[], &["Discord"]).summary(), "Ganzes System ohne Discord");
        let s = selection(Mode::Only, &["mpv", &device_entry("OpenXLR Music")], &[]);
        assert_eq!(s.summary(), "Nur mpv, OpenXLR Music");
        let own = |s| AudioSelection { own: true, ..s }.summary();
        assert_eq!(own(s), "Nur mpv, OpenXLR Music, nativecast");
        assert_eq!(own(AudioSelection::default()), "Automatisch mit nativecast, ohne Discord");
        assert_eq!(own(selection(Mode::System, &[], &[])), "Ganzes System mit nativecast");
        assert_eq!(own(selection(Mode::Off, &[], &[])), "Kein Ton");
    }
}
