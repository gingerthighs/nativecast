//! Sound of several applications on Windows, which records only one process
//! tree at a time, or everything except one tree.
//!
//! The decisions are kept free of Windows calls so that they can be tested anywhere.

use crate::audio_select::{AudioSelection, Mode, Program, covers, is_chat};
use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

pub struct Process {
    pub parent: u32,
    pub name: String,
}

pub type Processes = HashMap<u32, Process>;

/// What one recording contains.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Part {
    /// A process with its children.
    Tree(u32),
    /// Everything except a process with its children.
    Rest(u32),
}

fn ancestors(map: &Processes, pid: u32) -> impl Iterator<Item = u32> {
    // Process ids are reused, so parents may form a circle.
    std::iter::successors(map.get(&pid), |p| map.get(&p.parent)).map(|p| p.parent).take(32)
}

/// Walks up to the topmost process with the same executable name.
pub fn tree_root(map: &Processes, mut pid: u32) -> u32 {
    for _ in 0..16 {
        let Some(p) = map.get(&pid) else { break };
        match map.get(&p.parent) {
            Some(parent) if parent.name.eq_ignore_ascii_case(&p.name) && p.parent != pid => pid = p.parent,
            _ => break,
        }
    }
    pid
}

/// Starts everything on the desktop, which does not make it a part of the shell.
const SHELL: &str = "explorer";

/// Whether an application has started this process to play its sound, like those
/// that show web pages. The nearest one with a window decides, because launchers
/// start applications of their own. `windows` are the processes that have one.
fn is_part(map: &Processes, windows: &[u32], pid: u32, program: &Program) -> bool {
    for pid in std::iter::once(pid).chain(ancestors(map, pid)) {
        let Some(Process { name, .. }) = map.get(&pid) else { return false };
        // Discord is only transmitted if somebody asks for exactly that.
        if name.eq_ignore_ascii_case(SHELL) || is_chat(name) {
            return false;
        }
        if covers(&program.names, &[name], false) {
            return true;
        }
        if windows.contains(&pid) {
            return false;
        }
    }
    false
}

/// Decides what to record, to be mixed if it is more than one part. `sessions` are
/// the processes that own an audio session, and `windows` those with a window.
/// `playing` tells whether our own process `own` can be heard.
pub fn plan(
    selection: &AudioSelection,
    map: &Processes,
    sessions: &[u32],
    windows: &[u32],
    own: u32,
    playing: bool,
) -> Vec<Part> {
    let is_excluded = |p: &Process| {
        matches!(selection.mode, Mode::System | Mode::Auto) && covers(&selection.exclude, &[&p.name], is_chat(&p.name))
    };

    if matches!(selection.mode, Mode::System | Mode::Auto) {
        let mut roots: Vec<_> =
            map.iter().filter(|(_, p)| is_excluded(p)).map(|(&pid, _)| tree_root(map, pid)).collect();
        roots.sort_unstable();
        roots.dedup();
        match roots[..] {
            // There is no recording of everything.
            [] if playing && selection.own => return vec![Part::Rest(own), Part::Tree(own)],
            [] => return vec![Part::Rest(own)],
            [pid] if !playing || selection.own => return vec![Part::Rest(pid)],
            _ => {}
        }
    }

    // A recording also contains child processes, so it must not have excluded ones.
    let mut tainted: Vec<u32> = Vec::new();
    if !selection.own {
        tainted.push(own);
        tainted.extend(ancestors(map, own));
    }
    for (&pid, _) in map.iter().filter(|(_, p)| is_excluded(p)) {
        tainted.extend(ancestors(map, pid));
    }
    let is_wanted = |p: &Process| selection.wants(&[&p.name], is_chat(&p.name));
    let wanted = |pid: &u32| {
        *pid != own
            && (map.get(pid).is_some_and(is_wanted)
                || selection.programs.iter().any(|p| is_part(map, windows, *pid, p)))
    };
    let ours = (playing && selection.own).then_some(own);
    let mut pids: Vec<u32> = sessions.iter().copied().filter(wanted).chain(ours).collect();
    pids.retain(|p| !tainted.contains(p));
    pids.sort_unstable();
    pids.dedup();
    let all = pids.clone();
    pids.retain(|&pid| !ancestors(map, pid).any(|a| a != pid && all.contains(&a)));
    pids.into_iter().map(Part::Tree).collect()
}

/// How long to wait for the sound of all applications.
const LATENCY_US: u64 = 40_000;

/// Largest deviation of a timestamp that still counts as uninterrupted sound, 10 ms.
const JITTER: u64 = 480;

/// Adds up recordings by their timestamps, 48 kHz stereo. `K` tells them apart.
pub struct Mixer<K> {
    /// Position of `sum[0]` in frames since the clock started.
    start: u64,
    sum: VecDeque<[f32; 2]>,
    /// Where the next packet of each recording belongs.
    next: HashMap<K, u64>,
}

fn to_frames(us: u64) -> u64 {
    us * 48 / 1000
}

impl<K: Eq + Hash> Mixer<K> {
    pub fn new(now_us: u64) -> Self {
        Self { start: to_frames(now_us.saturating_sub(LATENCY_US)), sum: VecDeque::new(), next: HashMap::new() }
    }

    pub fn add(&mut self, source: K, pts_us: u64, interleaved: &[f32]) {
        let stamp = to_frames(pts_us);
        let at = self.next.get(&source).copied().filter(|n| n.abs_diff(stamp) <= JITTER).unwrap_or(stamp);
        let frames = interleaved.as_chunks::<2>().0;
        self.next.insert(source, at + frames.len() as u64);
        if at > self.start + 48_000 {
            return; // A second ahead can only be a broken timestamp.
        }
        let late = self.start.saturating_sub(at) as usize;
        let offset = at.saturating_sub(self.start) as usize;
        let frames = frames.get(late..).unwrap_or_default();
        if self.sum.len() < offset + frames.len() {
            self.sum.resize(offset + frames.len(), [0.0; 2]);
        }
        for (sum, frame) in self.sum.range_mut(offset..).zip(frames) {
            sum[0] += frame[0];
            sum[1] += frame[1];
        }
    }

    pub fn remove(&mut self, source: K) {
        self.next.remove(&source);
    }

    /// Finished sound and its timestamp. Silence where nothing was recorded.
    pub fn take(&mut self, now_us: u64) -> Option<(Vec<f32>, u64)> {
        let end = to_frames(now_us.saturating_sub(LATENCY_US));
        let count = end.checked_sub(self.start).filter(|&n| n >= 480)?;
        if count > 48_000 {
            // The computer was asleep.
            *self = Self::new(now_us);
            return None;
        }
        self.sum.resize(self.sum.len().max(count as usize), [0.0; 2]);
        let samples = self.sum.drain(..count as usize).flatten().map(|s| s.clamp(-1.0, 1.0)).collect();
        let pts_us = self.start * 1000 / 48;
        self.start = end;
        Some((samples, pts_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: u32 = 99;

    fn processes() -> Processes {
        let list = [
            (1, 0, "explorer"),
            (10, 1, "Discord"),
            (11, 10, "Discord"),
            (20, 1, "firefox"),
            (21, 20, "firefox"),
            (30, 1, "ytm-rs"),
            (40, 1, "steam"),
            (41, 40, "game"),
            (OWN, 1, "nativecast"),
        ];
        list.into_iter().map(|(pid, parent, name)| (pid, Process { parent, name: name.into() })).collect()
    }

    fn trees(pids: &[u32]) -> Vec<Part> {
        pids.iter().map(|&p| Part::Tree(p)).collect()
    }

    /// The plan for a selection, as long as we do not play a stream ourselves.
    fn check(mode: Mode, entries: &[&str]) -> Vec<Part> {
        check_own(false, false, mode, entries)
    }

    fn check_own(playing: bool, own: bool, mode: Mode, entries: &[&str]) -> Vec<Part> {
        let list: Vec<_> = entries.iter().map(|s| s.to_string()).collect();
        let s = AudioSelection { mode, include: list.clone(), exclude: list, own, ..Default::default() };
        plan(&s, &processes(), &[1, 11, 21, 30, 40, 41, OWN], &[], OWN, playing)
    }

    #[test]
    fn one_exclusion_needs_only_one_recording() {
        assert_eq!(check(Mode::System, &["Discord"]), [Part::Rest(10)]);
        assert_eq!(check(Mode::System, &["not running"]), [Part::Rest(OWN)]);
        assert_eq!(check(Mode::System, &[]), [Part::Rest(OWN)]);
    }

    #[test]
    fn our_own_playback_is_left_out() {
        let check = |mode, entries: &[&str]| check_own(true, false, mode, entries);
        // One recording cannot leave out Discord and nativecast.
        assert_eq!(check(Mode::System, &["Discord"]), trees(&[21, 30, 40]));
        assert_eq!(check(Mode::System, &["Discord", "ytm-rs"]), trees(&[21, 40]));
        assert_eq!(check(Mode::System, &["not running"]), [Part::Rest(OWN)]);
        assert_eq!(check(Mode::System, &[]), [Part::Rest(OWN)]);
        assert_eq!(check(Mode::Only, &["firefox"]), trees(&[21]));
    }

    #[test]
    fn our_own_playback_can_be_wanted() {
        let check = |mode, entries: &[&str]| check_own(true, true, mode, entries);
        assert_eq!(check(Mode::System, &["Discord"]), [Part::Rest(10)]);
        assert_eq!(check(Mode::System, &[]), [Part::Rest(OWN), Part::Tree(OWN)]);
        assert_eq!(check(Mode::System, &["Discord", "ytm-rs"]), trees(&[21, 40, OWN]));
        assert_eq!(check(Mode::Only, &["firefox"]), trees(&[21, OWN]));
        assert_eq!(check(Mode::Only, &[]), trees(&[OWN]));
        // Whoever started us is recorded together with us.
        assert_eq!(check(Mode::Only, &["explorer"]), trees(&[1]));
        // Without playback there is nothing to add.
        assert_eq!(check_own(false, true, Mode::System, &[]), [Part::Rest(OWN)]);
        assert_eq!(check_own(false, true, Mode::Only, &["firefox"]), trees(&[21]));
    }

    #[test]
    fn several_apps_are_recorded_one_by_one() {
        assert_eq!(check(Mode::Only, &["Firefox", "ytm-rs"]), trees(&[21, 30]));
        // Explorer started everything, so recording it would bring back Discord.
        assert_eq!(check(Mode::System, &["Discord", "ytm-rs"]), trees(&[21, 40]));
        assert_eq!(check(Mode::Only, &["steam", "game"]), trees(&[40]));
        assert_eq!(check(Mode::System, &["Discord", "game"]), trees(&[21, 30]));
        assert_eq!(check(Mode::Only, &["not running"]), []);
    }

    #[test]
    fn windows_bring_the_sound_of_what_their_application_has_started() {
        let list = [
            (1, 0, "explorer"),
            (10, 1, "teams"),
            (11, 10, "webview"),
            (12, 11, "webview"),
            (20, 1, "launcher"),
            (21, 20, "game"),
            (22, 21, "sound"),
            (30, 1, "tray"),
            (40, 20, "Discord"),
            (41, 40, "helper"),
        ];
        let map = list.into_iter().map(|(pid, parent, name)| (pid, Process { parent, name: name.into() })).collect();
        let check = |name: &str, windows: &[u32]| {
            let s = AudioSelection::only(vec![Program { names: vec![name.into()], ..Default::default() }]);
            plan(&s, &map, &[12, 22, 30, 41], windows, OWN, false)
        };
        assert_eq!(check("Teams", &[1, 10, 20, 21]), trees(&[12]));
        assert_eq!(check("game", &[1, 10, 20, 21]), trees(&[22]));
        // It has a window of its own, so it is not the launcher.
        assert_eq!(check("launcher", &[1, 10, 20, 21]), []);
        assert_eq!(check("launcher", &[1, 10, 20]), trees(&[22]), "but never Discord");
        assert_eq!(check("explorer", &[1]), []);
    }

    #[test]
    fn circular_parents_do_not_hang() {
        let map: Processes =
            [(1, 2), (2, 1)].into_iter().map(|(pid, parent)| (pid, Process { parent, name: "a".into() })).collect();
        let s = AudioSelection { mode: Mode::Only, include: vec!["a".into()], exclude: vec![], ..Default::default() };
        plan(&s, &map, &[1, 2], &[], OWN, false);
        let b = Program { names: vec!["b".into()], ..Default::default() };
        assert!(!is_part(&map, &[], 1, &b));
        tree_root(&map, 1);
    }

    #[test]
    fn mixes_by_timestamp_and_fills_gaps_with_silence() {
        let mut m = Mixer::new(1_040_000);
        m.add(1, 1_000_000, &[0.25; 960]);
        m.add(1, 1_010_200, &[0.25; 960]); // jitter
        m.add(2, 1_010_000, &[0.5; 960]);
        m.add(2, 1_020_000, &[0.9; 960]);
        m.add(1, 1_020_000, &[0.9; 960]);
        let (out, pts) = m.take(1_080_000).unwrap();
        assert_eq!((out.len(), pts), (40 * 96, 1_000_000));
        let levels: Vec<f32> = out.chunks(960).map(|c| c[500]).collect();
        assert_eq!(levels, [0.25, 0.75, 1.0, 0.0]);
        assert_eq!([out[959], out[960]], [0.25, 0.75], "no gap between packets");
        // Too late for its place, but the rest is still used.
        m.add(3, 1_035_000, &[0.5; 960]);
        assert_eq!(m.take(1_090_000).unwrap().0[..482].iter().filter(|&&s| s == 0.5).count(), 480);
        assert!(m.take(1_090_100).is_none());
        // A restarted recording begins anew, not where the old one ended.
        m.remove(1);
        m.add(1, 1_050_000 + 9_000, &[0.5; 96]);
        assert_eq!(m.take(1_110_000).unwrap().0.iter().position(|&s| s > 0.0), Some(9 * 96));
    }
}
