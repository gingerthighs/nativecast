//! Host side: one encoder for each picture, fanned out to all connected viewers.

use crate::{
    audio_select::{self, AudioSelection, Mode, PictureSound, Sound},
    clock::now_us,
    door::Door,
    friends::Guest,
    media::{AudioPacket, Frame, NAL_SPS, VideoPacket, annexb_has_nal},
    platform::{self, Capture, Limit, SourceId, VideoConfig, VideoCtl, VideoSink},
    preview::{self, Preview},
    proto::{self, Wish},
    remote::{self, Asker},
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use std::{
    collections::VecDeque,
    ops::{Deref, RangeInclusive},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinSet,
};

pub const CLOSE_ENDED: VarInt = VarInt::from_u32(3);
const MIN_BITRATE: u32 = 1_500_000;
/// Public relays carry a few hundred kbit/s, and the sound needs 160 of them.
const RELAY_BITRATE: u32 = 300_000;
/// Nobody knows how fast the user's own relay is, so the stream starts low there.
const OWN_RELAY_START: u32 = 4_000_000;

/// The most pictures that can be shared at the same time.
pub const MAX_PICTURES: usize = 4;

/// Frame rates and qualities (Mbit/s) that can be chosen.
pub const FPS: RangeInclusive<u32> = 5..=240;
pub const MBIT: RangeInclusive<u32> = 3..=60;

/// Picture heights offered as a limit.
pub const HEIGHTS: [u32; 5] = [2160, 1440, 1080, 720, 480];

/// Corrects a height from a file or the command line. 0 means no limit.
pub fn check_height(height: u32) -> u32 {
    if height == 0 { 0 } else { height.clamp(180, 4320) }
}

/// What can be changed at any time. Applies to every picture.
#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub fps: u32,
    pub bitrate: u32,
    /// Never send more than this, whatever viewers ask for.
    pub limit: Limit,
    pub audio: AudioSelection,
    /// What the host has chosen for single pictures, by their names.
    pub sounds: Vec<(String, AudioSelection)>,
}

#[derive(Clone, Debug)]
pub struct ShareConfig {
    pub sources: Vec<SourceId>,
    pub settings: Settings,
    /// Linux: ask the portal to remember the sources. Holds the token of the
    /// last time, or nothing to let the user choose.
    pub remember: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct ShareStatus {
    /// The sources have been chosen.
    pub ready: bool,
    /// How often sources have been opened. Grows when others were chosen.
    pub opened: u32,
    /// Other sources are being chosen.
    pub picking: bool,
    /// Why the last change of the sources failed.
    pub source_error: Option<String>,
    /// Shares the same sources again without asking, see [`ShareConfig::remember`].
    pub restore_token: Option<String>,
    pub pictures: Vec<PictureStatus>,
    /// Why there is no stream.
    pub error: Option<String>,
    pub audio_error: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct PictureStatus {
    /// For [`Share::preview`].
    pub number: u8,
    /// What viewers read.
    pub name: String,
    /// Whether a viewer sees it at the moment.
    pub watched: bool,
    /// What belongs to it if the host chooses nothing else.
    pub natural: Option<PictureSound>,
    /// Resolution and encoder name while encoding.
    pub format: Option<(u32, u32, String)>,
    pub error: Option<String>,
    pub fps: f32,
    pub mbps: f32,
}

pub struct ViewerInfo {
    pub name: String,
    pub token: proto::Token,
    pub relay: bool,
    pub rtt_ms: u32,
}

/// One of the pictures that are shared at the same time.
struct Picture {
    /// What viewers call it. The next picture in its place gets the same number.
    number: u8,
    source: SourceId,
    capture: Capture,
    natural: PictureSound,
    ctl: VideoCtl,
    preview: Preview,
    status: Mutex<PictureStatus>,
    frames: AtomicU32,
    bytes: AtomicU64,
}

impl Picture {
    fn new(number: u8, source: SourceId, capture: Capture, name: String) -> Self {
        Self {
            number,
            source,
            natural: capture.sound(),
            capture,
            ctl: Default::default(),
            preview: Default::default(),
            status: Mutex::new(PictureStatus { number, name, ..Default::default() }),
            frames: AtomicU32::new(0),
            bytes: AtomicU64::new(0),
        }
    }

    fn request_key(&self) {
        self.ctl.want_key.store(true, Relaxed);
    }

    fn measure(&self, seconds: f32) {
        let mut s = self.status.lock().unwrap();
        s.fps = self.frames.swap(0, Relaxed) as f32 / seconds;
        s.mbps = self.bytes.swap(0, Relaxed) as f32 * 8e-6 / seconds;
    }
}

/// How packets reach a viewer.
#[derive(Clone, Copy, PartialEq)]
pub enum Path {
    /// Desktop viewer.
    Iroh,
    /// Any viewer on the user's own relay.
    OwnRelay,
    /// Browser that is connected directly, bypassing iroh.
    WebDirect,
    /// Browser on a public relay. Those are slow, so it must not decide
    /// about the quality for the others.
    WebRelay,
}

pub struct Viewer {
    guest: Guest,
    conn: Connection,
    path: Path,
    /// Tells pictures apart by their numbers. Older viewers get the first one.
    pub numbered: bool,
    /// Round-trip time in ms on a direct web path.
    pub direct_rtt: AtomicU32,
    audio: mpsc::Sender<AudioPacket>,
    /// The sounds it has asked for, see [`proto::SOUNDS`].
    asked: Mutex<Vec<u8>>,
    /// What it can choose from, and what it gets at the moment.
    sounds: Mutex<(Vec<Sound>, Vec<u8>)>,
    /// The pictures this viewer may see, with their names.
    lanes: Mutex<Vec<(Arc<Lane>, String)>>,
    /// Tells whoever sends them that the lanes are different ones.
    pub changed: Notify,
    /// What this viewer can make use of, see [`Wish::Size`].
    sizes: Mutex<Vec<(u8, Option<Limit>)>>,
}

/// A viewer who is in the list until this is dropped. That way nobody stays there
/// for good, no matter how serving them ends.
pub struct Joined {
    share: Arc<Share>,
    viewer: Arc<Viewer>,
}

impl Deref for Joined {
    type Target = Arc<Viewer>;

    fn deref(&self) -> &Arc<Viewer> {
        &self.viewer
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        self.share.viewers.lock().unwrap().retain(|v| !Arc::ptr_eq(v, &self.viewer));
        (self.share.repaint)();
    }
}

/// One picture on its way to one viewer.
pub struct Lane {
    pub picture: u8,
    video: mpsc::Sender<(VideoPacket, bool)>,
    packets: Mutex<Option<Packets>>,
    /// Set while the viewer waits for the next keyframe.
    skipping: AtomicBool,
    overruns: AtomicU32,
    /// When a slow viewer last caused a keyframe, in µs.
    key_asked: AtomicU64,
    pub abort_epoch: Notify,
}

/// What to send. A new epoch starts wherever the second part is set.
pub type Packets = mpsc::Receiver<(VideoPacket, bool)>;

impl Lane {
    fn new(picture: u8) -> Self {
        // Room for the highest frame rate, `queue_limit` stops earlier.
        let (video, packets) = mpsc::channel(queue_limit(*FPS.end()));
        Self {
            picture,
            video,
            packets: Mutex::new(Some(packets)),
            skipping: AtomicBool::new(true),
            overruns: AtomicU32::new(0),
            key_asked: AtomicU64::new(0),
            abort_epoch: Notify::new(),
        }
    }

    /// For whoever sends them. There is only one, everybody else gets nothing.
    pub fn take_packets(&self) -> Option<Packets> {
        self.packets.lock().unwrap().take()
    }

    fn queued(&self) -> usize {
        self.video.max_capacity() - self.video.capacity()
    }
}

impl Viewer {
    /// Disconnects somebody who may not watch any more.
    fn check(&self) {
        if let Some(code) = self.guest.refusal() {
            self.conn.close(code, b"");
        }
    }

    /// Opens lanes for new pictures and gives up those that are gone.
    fn update(&self, pictures: &[Arc<Picture>]) {
        let first_only = !self.numbered || self.guest.first_only();
        let seen = &pictures[..if first_only { pictures.len().min(1) } else { pictures.len() }];
        let mut lanes = self.lanes.lock().unwrap();
        let old = std::mem::take(&mut *lanes);
        for p in seen {
            let known = old.iter().find(|(l, _)| l.picture == p.number).map(|(l, _)| l.clone());
            let lane = known.unwrap_or_else(|| {
                p.request_key();
                Arc::new(Lane::new(p.number))
            });
            lanes.push((lane, p.status.lock().unwrap().name.clone()));
        }
        self.changed.notify_one();
    }

    pub fn lanes(&self) -> Vec<Arc<Lane>> {
        self.lanes.lock().unwrap().iter().map(|(l, _)| l.clone()).collect()
    }

    /// The content of a message about them, see [`proto::PICTURES`].
    pub fn pictures_text(&self) -> String {
        let lanes = self.lanes.lock().unwrap();
        proto::pictures_text(&lanes.iter().map(|(l, name)| (l.picture, name.clone())).collect::<Vec<_>>())
    }

    /// The content of a message about the sounds, see [`proto::SOUNDS`].
    pub fn sounds_text(&self) -> String {
        let list: Vec<_> = self.sounds.lock().unwrap().0.iter().map(|s| (s.number, s.whole, s.name.clone())).collect();
        proto::sounds_text(if list.len() > 1 { &list } else { &[] })
    }

    /// Finds out what it gets of all `sounds`. Returns whatever is needed for that.
    fn choose_sounds(&self, sounds: &[Sound]) -> Vec<(u8, AudioSelection)> {
        let asked = self.asked.lock().unwrap().clone();
        let wanted: Vec<_> =
            sounds.iter().filter(|s| asked.contains(&s.number)).map(|s| (s.number, s.selection.clone())).collect();
        // Whoever only knows a single sound gets everything in it. The same goes for a
        // moment if the pictures have changed.
        let wanted = match audio_select::together(sounds) {
            Some(all) if asked.is_empty() || (wanted.is_empty() && asked != [0]) => vec![(0, all)],
            _ => wanted,
        };
        let mut current = self.sounds.lock().unwrap();
        let changed = current.0 != sounds;
        *current = (sounds.to_vec(), wanted.iter().map(|(number, _)| *number).collect());
        drop(current);
        if changed {
            self.changed.notify_one();
        }
        wanted
    }

    fn lane(&self, picture: u8) -> Option<Arc<Lane>> {
        self.lanes.lock().unwrap().iter().find(|(l, _)| l.picture == picture).map(|(l, _)| l.clone())
    }

    /// The largest useful size of a picture, or nothing if it is not needed.
    fn size(&self, picture: u8) -> Option<Limit> {
        let sizes = self.sizes.lock().unwrap();
        let find = |number| sizes.iter().find(|(n, _)| *n == number).map(|(_, size)| *size);
        find(picture).or_else(|| find(0)).unwrap_or(Some(Limit::NONE))
    }

    /// How many pictures are on their way to this viewer.
    pub fn watched(&self) -> usize {
        self.lanes().iter().filter(|l| self.size(l.picture).is_some()).count()
    }
}

/// Half a second of video; beyond that a viewer skips to a keyframe.
fn queue_limit(fps: u32) -> usize {
    (fps as usize / 2).max(10)
}

enum Request {
    Open(Vec<SourceId>, Option<String>),
    Cancel,
}

pub struct Share {
    settings: Mutex<Settings>,
    sources: Mutex<Vec<SourceId>>,
    request: Mutex<Option<Request>>,
    /// Without the pictures, which have their own.
    status: Mutex<ShareStatus>,
    /// In the order the host has chosen. Locked before `viewers` if both are needed.
    pictures: Mutex<Vec<Arc<Picture>>>,
    /// How many numbers have been given to pictures.
    last_number: AtomicU32,
    viewers: Mutex<Vec<Arc<Viewer>>>,
    /// What each encoder is told to produce at the moment.
    bitrate: AtomicU32,
    closed: AtomicBool,
    stopped: Notify,
    repaint: Box<dyn Fn() + Send + Sync>,
    pub door: Door,
    pub remote: remote::Host,
}

impl Share {
    pub fn start(
        rt: &tokio::runtime::Handle,
        cfg: ShareConfig,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let share = Arc::new(Self {
            bitrate: AtomicU32::new(cfg.settings.bitrate),
            settings: Mutex::new(cfg.settings),
            sources: Mutex::new(cfg.sources),
            request: Default::default(),
            status: Default::default(),
            pictures: Default::default(),
            last_number: AtomicU32::new(0),
            viewers: Default::default(),
            closed: AtomicBool::new(false),
            stopped: Notify::new(),
            repaint: Box::new(repaint),
            door: Default::default(),
            remote: remote::Host::new(Box::new(|target| Box::pin(platform::open_device(target)))),
        });
        rt.spawn(supervise(share.clone(), cfg.remember));
        share
    }

    pub fn stop(&self) {
        self.closed.store(true, Relaxed);
        self.stopped.notify_one();
        self.door.end();
        for p in self.pictures.lock().unwrap().iter() {
            p.ctl.stop.store(true, Relaxed);
        }
        for v in self.viewers.lock().unwrap().drain(..) {
            v.conn.close(CLOSE_ENDED, b"ended");
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Used after a moment, while viewers stay connected.
    pub fn set_settings(&self, settings: Settings) {
        *self.settings.lock().unwrap() = settings;
    }

    /// The sources that were asked for last.
    pub fn sources(&self) -> Vec<SourceId> {
        self.sources.lock().unwrap().clone()
    }

    /// Opens other sources. The current ones go on until that has worked, and
    /// those that are still wanted are not interrupted at all.
    pub fn change_sources(&self, sources: Vec<SourceId>, remember: Option<String>) {
        *self.sources.lock().unwrap() = sources.clone();
        *self.request.lock().unwrap() = Some(Request::Open(sources, remember));
        let mut s = self.status.lock().unwrap();
        s.picking = true;
        s.source_error = None;
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn cancel_change(&self) {
        *self.request.lock().unwrap() = Some(Request::Cancel);
    }

    fn opened(&self, captures: Vec<(SourceId, Capture)>) {
        let restore_token = captures.iter().find_map(|(_, c)| c.restore_token().map(str::to_owned));
        self.show(captures);
        let picking = self.request.lock().unwrap().is_some();
        let mut s = self.status.lock().unwrap();
        s.ready = true;
        s.opened += 1;
        s.picking = picking;
        s.error = None;
        s.restore_token = restore_token;
        drop(s);
        (self.repaint)();
    }

    /// Replaces the pictures.
    fn show(&self, captures: Vec<(SourceId, Capture)>) {
        let mut pictures = self.pictures.lock().unwrap();
        let mut old = std::mem::take(&mut *pictures);
        let taken: Vec<u8> = old.iter().map(|p| p.number).collect();
        // The ones that are already there simply go on.
        let kept: Vec<_> = captures
            .iter()
            .map(|(source, _)| {
                let same = |p: &Arc<Picture>| source.is_fixed() && p.source == *source;
                old.iter().position(same).map(|i| old.remove(i))
            })
            .collect();
        // New ones take the places of those that are gone.
        let mut free: VecDeque<u8> = old.iter().map(|p| p.number).collect();
        for (i, ((source, capture), kept)) in captures.into_iter().zip(kept).enumerate() {
            pictures.push(kept.unwrap_or_else(|| {
                // Not one that was in use a moment ago. Viewers could mix them up.
                let mut unused = std::iter::repeat_with(|| (self.last_number.fetch_add(1, Relaxed) % 255 + 1) as u8);
                let number = free.pop_front().or_else(|| unused.find(|n| !taken.contains(n))).unwrap();
                let name = capture.name().unwrap_or_else(|| format!("Bild {}", i + 1));
                Arc::new(Picture::new(number, source, capture, name))
            }));
        }
        drop(pictures);
        self.update_viewers();
    }

    fn update_viewers(&self) {
        let pictures = self.pictures.lock().unwrap();
        for v in self.viewers.lock().unwrap().iter() {
            v.update(&pictures);
        }
    }

    fn not_opened(&self, error: String) {
        let picking = self.request.lock().unwrap().is_some();
        let mut s = self.status.lock().unwrap();
        s.picking = picking;
        s.source_error = Some(error);
        drop(s);
        (self.repaint)();
    }

    pub fn repaint(&self) {
        (self.repaint)();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Relaxed)
    }

    pub fn status(&self) -> ShareStatus {
        let status = |p: &Arc<Picture>| {
            let watched = self.demand(p.number).is_some();
            PictureStatus { watched, natural: Some(p.natural.clone()), ..p.status.lock().unwrap().clone() }
        };
        let pictures = self.pictures.lock().unwrap().iter().map(status).collect();
        ShareStatus { pictures, ..self.status.lock().unwrap().clone() }
    }

    /// What viewers get to see of a picture. It is encoded for that even if there
    /// are none, but only as long as this is called again and again.
    pub fn preview(&self, picture: u8) -> Option<Arc<Frame>> {
        self.pictures.lock().unwrap().iter().find(|p| p.number == picture)?.preview.look()
    }

    pub fn close_previews(&self) {
        self.pictures.lock().unwrap().iter().for_each(|p| p.preview.close());
    }

    pub fn viewers(&self) -> Vec<ViewerInfo> {
        let viewers = self.viewers.lock().unwrap();
        viewers
            .iter()
            .map(|v| {
                let (relay, rtt_ms) = if v.path == Path::WebDirect {
                    (false, v.direct_rtt.load(Relaxed))
                } else {
                    crate::net::path_info(&v.conn)
                };
                ViewerInfo { name: v.guest.name(), token: v.guest.token, relay, rtt_ms }
            })
            .collect()
    }

    /// Applies changed rights to everybody who is connected.
    pub fn recheck(&self) {
        for v in self.viewers.lock().unwrap().iter() {
            v.check();
        }
        self.update_viewers();
        self.door.recheck();
        self.remote.recheck();
    }

    /// Serves one authenticated viewer until it disconnects.
    pub async fn serve(
        self: &Arc<Self>,
        conn: Connection,
        guest: Guest,
        mut send: SendStream,
        mut control: RecvStream,
        path: Path,
    ) {
        let numbered = conn.alpn() == proto::ALPN;
        let (viewer, audio) = self.join(&conn, guest.clone(), path, numbered);
        let wishes = async {
            while let Ok(wish) = Wish::read(&mut control, numbered).await {
                self.wish(&viewer, wish);
            }
        };
        // One request at a time. Older viewers never open such a stream.
        let who = Arc::new(guest);
        let remote_control = async {
            while let Ok((send, recv)) = conn.accept_bi().await {
                let (share, viewer) = (self.clone(), viewer.clone());
                let targets = Arc::new(move |number| Some(share.seen_by(&viewer, number)?.capture.target()));
                if let Err(e) = self.remote.serve(who.clone(), send, recv, targets, &*self.repaint).await {
                    eprintln!("Fernsteuerung: {e:#}");
                }
            }
        };
        let control = async {
            tokio::select! {
                _ = wishes => {}
                _ = remote_control => {}
            }
        };
        serve_streams(&viewer, audio, &mut send, control).await;
        conn.close(VarInt::from_u32(0), b"");
    }

    /// Adds a viewer. The sound arrives in the returned queue, the pictures in
    /// those of the lanes. See [`Viewer::numbered`].
    pub fn join(
        self: &Arc<Self>,
        conn: &Connection,
        guest: Guest,
        path: Path,
        numbered: bool,
    ) -> (Joined, mpsc::Receiver<AudioPacket>) {
        let (audio, audio_rx) = mpsc::channel(100);
        // Pages say what they want as soon as they know the list. Some of them can
        // only take one picture.
        let sizes = if conn.alpn() == crate::web::ALPN { vec![(0, None)] } else { vec![] };
        let viewer = Arc::new(Viewer {
            guest,
            conn: conn.clone(),
            path,
            numbered,
            direct_rtt: AtomicU32::new(0),
            audio,
            asked: Default::default(),
            sounds: Default::default(),
            lanes: Default::default(),
            changed: Notify::new(),
            sizes: Mutex::new(sizes),
        });
        let pictures = self.pictures.lock().unwrap();
        viewer.update(&pictures);
        self.viewers.lock().unwrap().push(viewer.clone());
        drop(pictures);
        if self.is_closed() {
            conn.close(CLOSE_ENDED, b"ended");
        }
        // Something may have changed since the handshake.
        viewer.check();
        (self.repaint)();
        (Joined { share: self.clone(), viewer }, audio_rx)
    }

    /// Does what a viewer asks for.
    pub fn wish(&self, viewer: &Viewer, wish: Wish) {
        match wish {
            Wish::Keyframe(number) => {
                if let Some(p) = self.seen_by(viewer, number) {
                    p.request_key();
                }
            }
            // Taken care of by `supervise`.
            Wish::Sounds(numbers) => *viewer.asked.lock().unwrap() = numbers,
            Wish::Size(number, size) => {
                let pictures = self.pictures.lock().unwrap();
                let hidden: Vec<_> = pictures.iter().filter(|p| viewer.size(p.number).is_none()).collect();
                let mut sizes = viewer.sizes.lock().unwrap();
                sizes.retain(|(n, _)| *n != number);
                sizes.push((number, size));
                drop(sizes);
                // They can only be joined at a keyframe.
                hidden.iter().filter(|p| viewer.size(p.number).is_some()).for_each(|p| p.request_key());
            }
        }
    }

    /// What a viewer means by a number, 0 being the first picture.
    fn seen_by(&self, viewer: &Viewer, number: u8) -> Option<Arc<Picture>> {
        let lane = if number == 0 { viewer.lanes().into_iter().next() } else { viewer.lane(number) }?;
        self.pictures.lock().unwrap().iter().find(|p| p.number == lane.picture).cloned()
    }

    /// The size that viewers need, or nothing if none of them sees the picture.
    fn demand(&self, picture: u8) -> Option<Limit> {
        let viewers = self.viewers.lock().unwrap();
        let sees = |v: &&Arc<Viewer>| v.lane(picture).is_some();
        viewers.iter().filter(sees).filter_map(|v| v.size(picture)).reduce(Limit::or)
    }

    /// There is one encoder for everybody, so the most demanding viewer decides,
    /// up to what the host allows. The others scale the picture down themselves.
    /// Nothing if nobody needs the picture, not even the host.
    fn limit(&self, picture: &Picture) -> Option<Limit> {
        let host = self.settings.lock().unwrap().limit;
        let preview = picture.preview.is_open().then_some(preview::SIZE);
        // The host makes do with what viewers get.
        Some(host.and(self.demand(picture.number).or(preview)?))
    }

    /// Viewers in the browser may change their name at any time.
    pub fn rename(&self, guest: &Guest, name: String) {
        guest.rename(name);
        (self.repaint)();
    }

    /// Whether there are viewers and all of them are reached this way.
    fn only(&self, path: Path) -> bool {
        let viewers = self.viewers.lock().unwrap();
        !viewers.is_empty() && viewers.iter().all(|v| v.path == path)
    }

    /// What each encoder is told to produce at the moment.
    pub fn bitrate(&self) -> u32 {
        self.bitrate.load(Relaxed)
    }

    /// Whether viewers had to skip something since the last call, and how full
    /// the longest queue is.
    fn congestion(&self, limit: usize) -> (bool, f32) {
        let only_relays = self.only(Path::WebRelay);
        let (mut overrun, mut backlog) = (false, 0f32);
        for v in self.viewers.lock().unwrap().iter().filter(|v| only_relays || v.path != Path::WebRelay) {
            for lane in v.lanes() {
                overrun |= lane.overruns.swap(0, Relaxed) > 0;
                backlog = backlog.max(lane.queued() as f32 / limit as f32);
            }
        }
        (overrun, backlog)
    }

    /// Passes a sound on to those who get it. It is recorded once for all of them,
    /// even if they know it by different numbers.
    fn push_audio(&self, selection: &AudioSelection, packet: AudioPacket) {
        for v in self.viewers.lock().unwrap().iter() {
            let (sounds, gets) = &*v.sounds.lock().unwrap();
            let together = gets.contains(&0).then(|| audio_select::together(sounds)).flatten();
            let single = sounds.iter().find(|s| gets.contains(&s.number) && s.selection == *selection);
            let number = match single {
                Some(s) => s.number,
                None if together.as_ref() == Some(selection) => 0,
                None => continue,
            };
            let _ = v.audio.try_send(AudioPacket { sound: number, ..packet.clone() });
        }
    }

    /// Tells every viewer what there is to hear, and returns what has to be recorded.
    fn update_sounds(&self, settings: &Settings) -> Vec<AudioSelection> {
        let of = |p: &Arc<Picture>| {
            let name = p.status.lock().unwrap().name.clone();
            let selection = match settings.audio.mode {
                Mode::Auto => {
                    let chosen = settings.sounds.iter().find(|(n, _)| *n == name).map(|(_, s)| s);
                    audio_select::of_picture(&settings.audio, chosen, &p.natural)
                }
                // The same for all of them.
                _ => settings.audio.clone(),
            };
            (p.number, name, selection)
        };
        let pictures: Vec<_> = self.pictures.lock().unwrap().iter().map(of).collect();
        let mut needed: Vec<AudioSelection> = Vec::new();
        for v in self.viewers.lock().unwrap().iter() {
            // Nobody hears what belongs to pictures that they may not see.
            let sounds = audio_select::sounds(pictures.iter().filter(|(n, ..)| v.lane(*n).is_some()).cloned());
            for (_, selection) in v.choose_sounds(&sounds) {
                if !needed.contains(&selection) {
                    needed.push(selection);
                }
            }
        }
        needed
    }
}

#[cfg(test)]
impl Share {
    /// Without sound, and on Windows without a picture, too.
    pub fn for_test(rt: &tokio::runtime::Handle) -> Arc<Self> {
        #[cfg(windows)]
        let source = SourceId::Monitor(0);
        #[cfg(target_os = "linux")]
        let source = SourceId::TestPattern(360);
        let audio = AudioSelection { mode: Mode::Off, ..Default::default() };
        let settings = Settings { fps: 30, bitrate: 1_000_000, limit: Limit::NONE, audio, sounds: vec![] };
        Self::start(rt, ShareConfig { sources: vec![source], settings, remember: None }, || {})
    }

    /// Waits for the encoders. See `main` for what happens if the process ends too early.
    pub fn wait_for_end(self: Arc<Self>) {
        self.stop();
        let start = Instant::now();
        while Arc::strong_count(&self) > 1 {
            assert!(start.elapsed() < Duration::from_secs(5), "an encoder goes on");
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Where the encoder of a picture delivers to.
struct Sink {
    share: Arc<Share>,
    picture: Arc<Picture>,
}

impl VideoSink for Sink {
    fn started(&self, width: u32, height: u32, encoder: &str) {
        let mut s = self.picture.status.lock().unwrap();
        s.format = Some((width, height, encoder.to_owned()));
        s.error = None;
        drop(s);
        (self.share.repaint)();
    }

    fn packet(&self, packet: VideoPacket) {
        let Self { share, picture } = self;
        picture.frames.fetch_add(1, Relaxed);
        picture.bytes.fetch_add(packet.data.len() as u64, Relaxed);
        // Decoders can only join at keyframes that carry their parameter sets.
        let joinable = packet.key && annexb_has_nal(&packet.data[..packet.data.len().min(256)], NAL_SPS);
        let host = Arc::downgrade(share);
        let repaint = move || {
            if let Some(share) = host.upgrade() {
                (share.repaint)();
            }
        };
        let mut need_key = picture.preview.push(&packet, joinable, repaint);
        let limit = queue_limit(share.settings.lock().unwrap().fps);
        for v in share.viewers.lock().unwrap().iter() {
            let Some(lane) = v.lane(picture.number) else { continue };
            if v.size(picture.number).is_none() {
                lane.skipping.store(true, Relaxed);
                continue;
            }
            let new_epoch = lane.skipping.load(Relaxed);
            let slow = v.path == Path::WebRelay;
            if new_epoch && !joinable {
                // Slow relays overflow often, and keyframes are large.
                let now = now_us();
                if slow && now > lane.key_asked.load(Relaxed) + 3_000_000 {
                    lane.key_asked.store(now, Relaxed);
                    need_key = true;
                }
                continue;
            }
            if lane.queued() < limit && lane.video.try_send((packet.clone(), new_epoch)).is_ok() {
                lane.skipping.store(false, Relaxed);
            } else {
                if !new_epoch {
                    lane.overruns.fetch_add(1, Relaxed);
                }
                lane.skipping.store(true, Relaxed);
                lane.abort_epoch.notify_one();
                need_key |= !slow;
            }
        }
        if need_key {
            picture.request_key();
        }
    }
}

/// Sends pictures and sound over the connection until `control` or the connection
/// ends. The list of pictures goes to `send`.
pub async fn serve_streams(
    viewer: &Arc<Viewer>,
    audio: mpsc::Receiver<AudioPacket>,
    send: &mut SendStream,
    control: impl Future<Output = ()>,
) {
    tokio::select! {
        // Browsers read the streams in this order, and one of video may never end.
        biased;
        _ = write_audio(&viewer.conn, audio) => {}
        _ = write_pictures(viewer, send) => {}
        _ = control => {}
        _ = viewer.conn.closed() => {}
    }
}

/// Sends the list of pictures, and each of them as streams of its own.
async fn write_pictures(viewer: &Arc<Viewer>, send: &mut SendStream) -> Result<()> {
    let mut writers = JoinSet::new();
    let mut running = Vec::new();
    loop {
        tokio::select! {
            // Also right after joining.
            _ = viewer.changed.notified() => {}
            Some(end) = writers.join_next() => match end {
                Err(e) if e.is_cancelled() => continue,
                end => {
                    end??;
                    continue;
                }
            },
        }
        let lanes = viewer.lanes();
        if viewer.numbered {
            send.write_all(&proto::message(proto::PICTURES, viewer.pictures_text().as_bytes())).await?;
            send.write_all(&proto::message(proto::SOUNDS, viewer.sounds_text().as_bytes())).await?;
        }
        running.retain(|(lane, writer): &(Arc<Lane>, tokio::task::AbortHandle)| {
            let stays = lanes.iter().any(|l| Arc::ptr_eq(l, lane));
            if !stays {
                writer.abort();
            }
            stays
        });
        for lane in lanes {
            if let Some(packets) = lane.take_packets() {
                let writer = writers.spawn(write_video(viewer.clone(), lane.clone(), packets));
                running.push((lane, writer));
            }
        }
    }
}

/// A stream with one epoch of a picture. What has not arrived when this is
/// dropped is not needed any more.
struct Epoch(SendStream);

impl Drop for Epoch {
    fn drop(&mut self) {
        let _ = self.0.reset(VarInt::from_u32(0));
    }
}

async fn write_video(viewer: Arc<Viewer>, lane: Arc<Lane>, mut packets: Packets) -> Result<()> {
    let mut epoch = None;
    while let Some((packet, new_epoch)) = packets.recv().await {
        if new_epoch {
            // Viewers finish the old one first.
            drop(epoch.take());
            let mut s = Epoch(viewer.conn.open_uni().await?);
            let head = [proto::STREAM_VIDEO, lane.picture];
            s.0.write_all(if viewer.numbered { &head } else { &head[..1] }).await?;
            epoch = Some(s);
        }
        let Some(Epoch(s)) = &mut epoch else { continue };
        let header = proto::media_header(packet.pts_us, packet.key as u8, packet.data.len());
        let write = async {
            s.write_all(&header).await?;
            s.write_chunk(packet.data).await
        };
        let aborted = tokio::select! {
            r = write => { r?; false }
            _ = lane.abort_epoch.notified() => true,
        };
        if aborted {
            // Discards everything still queued for this viewer.
            epoch = None;
        }
    }
    Ok(())
}

async fn write_audio(conn: &Connection, mut rx: mpsc::Receiver<AudioPacket>) -> Result<()> {
    let mut s = conn.open_uni().await?;
    s.set_priority(1)?;
    s.write_all(&[proto::STREAM_AUDIO]).await?;
    while let Some(p) = rx.recv().await {
        s.write_all(&proto::media_header(p.pts_us, p.sound, p.data.len())).await?;
        s.write_chunk(p.data).await?;
    }
    Ok(())
}

/// How long settings have to stay the same before they are used, so that
/// dragging a slider or ticking several boxes counts as one change.
const SETTLE: Duration = Duration::from_millis(300);
/// How long encoders and sound go on without anybody who needs them.
const LINGER: Duration = Duration::from_secs(3);

/// Keeps a picture encoded as long as somebody needs it.
struct Encoder {
    picture: Arc<Picture>,
    thread: Option<JoinHandle<Result<()>>>,
    needed: Instant,
    retry_at: Instant,
    /// The size that was wanted last, and since when.
    wanted: (Limit, Instant),
}

impl Encoder {
    fn new(picture: Arc<Picture>) -> Self {
        let now = Instant::now();
        Self { picture, thread: None, needed: now, retry_at: now, wanted: (Limit::NONE, now) }
    }

    fn start(&mut self, share: &Arc<Share>, fps: u32) {
        let picture = self.picture.clone();
        picture.ctl.stop.store(false, Relaxed);
        picture.ctl.want_key.store(true, Relaxed);
        picture.ctl.bitrate.store(share.bitrate(), Relaxed);
        *picture.ctl.limit.lock().unwrap() = share.limit(&picture).unwrap_or(share.settings().limit);
        let sink = Arc::new(Sink { share: share.clone(), picture: picture.clone() });
        let run = move || platform::run_video(&picture.capture, &VideoConfig { fps }, &picture.ctl, sink);
        self.thread = Some(std::thread::Builder::new().name("encode".into()).spawn(run).expect("spawn encoder thread"));
    }

    fn is_running(&self) -> bool {
        self.thread.is_some()
    }

    async fn stop(&mut self) {
        self.picture.ctl.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            wait_for(&thread).await;
        }
    }

    /// Has to be called often. With `restart` viewers stay connected and go on
    /// with the first picture of a new encoder.
    async fn update(&mut self, share: &Arc<Share>, fps: u32, restart: bool) {
        self.picture.preview.tidy();
        let limit = share.limit(&self.picture);
        if limit.is_some() {
            self.needed = Instant::now();
        }
        if let Some(thread) = self.thread.take_if(|t| t.is_finished()) {
            let error = match thread.join() {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(_) => Some("Encoder abgestürzt".to_owned()),
            };
            let mut s = self.picture.status.lock().unwrap();
            (s.format, s.error) = (None, error);
            drop(s);
            // Another frame rate may work right away.
            self.retry_at = Instant::now() + if restart { Duration::ZERO } else { Duration::from_secs(2) };
            (share.repaint)();
        }
        if !self.is_running() {
            if limit.is_some() && Instant::now() >= self.retry_at {
                self.start(share, fps);
            }
            return;
        }
        if self.needed.elapsed() > LINGER {
            self.stop().await;
            self.picture.status.lock().unwrap().format = None;
            (share.repaint)();
            return;
        }
        if restart {
            self.stop().await;
            self.start(share, fps);
        }
        self.picture.ctl.bitrate.store(share.bitrate(), Relaxed);
        // A new viewer says a moment later what it needs. Without the pause
        // the picture would change twice for everybody.
        let limit = limit.unwrap_or(self.wanted.0);
        if limit != self.wanted.0 {
            self.wanted = (limit, Instant::now());
        } else if self.wanted.1.elapsed() >= SETTLE {
            *self.picture.ctl.limit.lock().unwrap() = limit;
        }
    }
}

/// Records one of the sounds.
struct AudioTask {
    needed: Instant,
    error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

async fn wait_for<T>(thread: &JoinHandle<T>) {
    while !thread.is_finished() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl AudioTask {
    fn start(share: &Arc<Share>, selection: &AudioSelection) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let (share, selection) = (Arc::downgrade(share), selection.clone());
        let (stop2, error2) = (stop.clone(), error.clone());
        let thread = std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || run_audio(share, &selection, &stop2, &error2))
            .expect("spawn audio thread");
        Self { needed: Instant::now(), error, stop, thread }
    }

    async fn stop(self) {
        self.stop.store(true, Relaxed);
        wait_for(&self.thread).await;
    }
}

/// Opens everything, which may need an answer from the user.
async fn open_all(sources: Vec<SourceId>, remember: Option<String>) -> Result<Vec<(SourceId, Capture)>> {
    let mut captures = Vec::new();
    for source in sources {
        captures.extend(platform::open_source(source, remember.as_deref()).await?.into_iter().map(|c| (source, c)));
    }
    ensure!(!captures.is_empty(), "Kein Bild ausgewählt");
    captures.truncate(MAX_PICTURES);
    Ok(captures)
}

/// New sources on their way. Dropping this closes the picker.
struct Opening(tokio::task::JoinHandle<Result<Vec<(SourceId, Capture)>>>);

impl Opening {
    /// Returns once the picker is being closed, so that the next one waits for it.
    async fn cancel(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs encoders and sound only while someone is watching, adapts the bitrate and
/// follows changed settings.
async fn supervise(share: Arc<Share>, remember: Option<String>) {
    let opened = tokio::select! {
        opened = open_all(share.sources(), remember) => opened,
        // Dropping the request closes the picker.
        _ = share.stopped.notified() => return,
    };
    match opened {
        Ok(captures) => share.opened(captures),
        Err(e) => {
            share.status.lock().unwrap().error = Some(format!("{e:#}"));
            share.stop();
            (share.repaint)();
            return;
        }
    }
    let mut encoders: Vec<Encoder> = Vec::new();
    let mut audio: Vec<(AudioSelection, AudioTask)> = Vec::new();
    let mut last_viewer = Instant::now();
    // Whether there are viewers, or were a moment ago.
    let mut serving = false;
    let mut last_rate = Instant::now();
    let mut opening: Option<Opening> = None;
    let mut active = share.settings();
    let mut wanted = active.clone();
    let mut wanted_since = Instant::now();
    let mut rate = RateControl::new(active.bitrate);

    while !share.is_closed() {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let watched = !share.viewers.lock().unwrap().is_empty();
        if watched {
            last_viewer = Instant::now();
        }
        let first = watched && !serving;
        serving = watched || (serving && last_viewer.elapsed() <= LINGER);

        let request = share.request.lock().unwrap().take();
        match request {
            Some(Request::Open(sources, remember)) => {
                if let Some(previous) = opening.take() {
                    previous.cancel().await;
                }
                opening = Some(Opening(tokio::spawn(open_all(sources, remember))));
            }
            Some(Request::Cancel) => {
                opening = None;
                share.status.lock().unwrap().picking = false;
                (share.repaint)();
            }
            None => {}
        }
        if opening.as_ref().is_some_and(|o| o.0.is_finished())
            && let Some(mut o) = opening.take()
        {
            match (&mut o.0).await {
                Ok(Ok(captures)) => share.opened(captures),
                // The previous pictures go on.
                Ok(Err(e)) => share.not_opened(format!("{e:#}")),
                Err(e) => share.not_opened(e.to_string()),
            }
        }

        let now = share.settings();
        if now != wanted {
            wanted = now;
            wanted_since = Instant::now();
        }
        let mut new_video = false;
        if wanted != active && wanted_since.elapsed() >= SETTLE {
            if wanted.bitrate != active.bitrate {
                rate = RateControl::new(wanted.bitrate);
            }
            new_video = wanted.fps != active.fps;
            active = wanted.clone();
        }

        let pictures = share.pictures.lock().unwrap().clone();
        let (stay, mut gone): (Vec<_>, Vec<_>) =
            encoders.into_iter().partition(|e| pictures.iter().any(|p| Arc::ptr_eq(p, &e.picture)));
        encoders = stay;
        // Graphics cards only run a few encoders at once, so these end first.
        gone.iter().for_each(|e| e.picture.ctl.stop.store(true, Relaxed));
        for e in &mut gone {
            e.stop().await;
        }
        for p in pictures {
            if !encoders.iter().any(|e| Arc::ptr_eq(&e.picture, &p)) {
                encoders.push(Encoder::new(p));
            }
        }

        // Encoders may already run for a preview.
        if first || !serving || !encoders.iter().any(Encoder::is_running) {
            if share.only(Path::OwnRelay) {
                rate.current = rate.current.min(OWN_RELAY_START / encoders.len().max(1) as u32);
            } else if !watched {
                rate = RateControl::new(active.bitrate);
            }
        }
        // Nobody could receive more anyway.
        let most = if share.only(Path::WebRelay) { RELAY_BITRATE } else { u32::MAX };
        share.bitrate.store(rate.current.min(most), Relaxed);
        for e in &mut encoders {
            e.update(&share, active.fps, new_video).await;
        }

        let needed = share.update_sounds(&active);
        audio.iter_mut().filter(|(s, _)| needed.contains(s)).for_each(|(_, task)| task.needed = Instant::now());
        for i in (0..audio.len()).rev().filter(|&i| audio[i].1.needed.elapsed() > LINGER).collect::<Vec<_>>() {
            audio.remove(i).1.stop().await;
        }
        for selection in needed {
            if !audio.iter().any(|(s, _)| *s == selection) {
                let task = AudioTask::start(&share, &selection);
                audio.push((selection, task));
            }
        }
        let error = audio.iter().find_map(|(_, task)| task.error.lock().unwrap().clone());
        share.status.lock().unwrap().audio_error = error;

        let elapsed = last_rate.elapsed();
        if elapsed >= Duration::from_secs(1) {
            last_rate = Instant::now();
            encoders.iter().for_each(|e| e.picture.measure(elapsed.as_secs_f32()));
            if encoders.iter().any(Encoder::is_running) {
                let (overrun, backlog) = share.congestion(queue_limit(active.fps));
                rate.update(overrun, backlog);
                (share.repaint)();
            }
        }
    }
    encoders.iter().for_each(|e| e.picture.ctl.stop.store(true, Relaxed));
    for (_, a) in audio {
        a.stop.store(true, Relaxed);
    }
}

fn run_audio(share: Weak<Share>, selection: &AudioSelection, stop: &AtomicBool, error: &Mutex<Option<String>>) {
    let mut encoder = match OpusBlocks::new() {
        Ok(e) => e,
        Err(e) => {
            *error.lock().unwrap() = Some(format!("{e:#}"));
            return;
        }
    };
    while !stop.load(Relaxed) {
        let result = platform::run_audio(selection, stop, &mut |samples, pts| {
            encoder.push(samples, pts, |p| {
                if let Some(s) = share.upgrade() {
                    s.push_audio(selection, p);
                }
            })
        });
        *error.lock().unwrap() = result.err().map(|e| format!("{e:#}"));
        if share.strong_count() == 0 {
            return;
        }
        for _ in 0..20 {
            if !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Cuts a stream of interleaved stereo samples into 20 ms Opus packets.
struct OpusBlocks {
    encoder: opus::Encoder,
    pending: Vec<f32>,
    pending_pts: u64,
    out: Vec<u8>,
}

const BLOCK_SAMPLES: usize = 960 * 2;

impl OpusBlocks {
    fn new() -> Result<Self> {
        let mut encoder = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio)?;
        encoder.set_bitrate(opus::Bitrate::Bits(160_000))?;
        Ok(Self { encoder, pending: Vec::new(), pending_pts: 0, out: vec![0; 4000] })
    }

    fn push(&mut self, samples: &[f32], pts: u64, mut emit: impl FnMut(AudioPacket)) {
        let expected = self.pending_pts + samples_to_us(self.pending.len());
        if self.pending.is_empty() || expected.abs_diff(pts) > 40_000 {
            self.pending.clear();
            self.pending_pts = pts;
        }
        self.pending.extend_from_slice(samples);
        let mut used = 0;
        while self.pending.len() - used >= BLOCK_SAMPLES {
            let block = &self.pending[used..used + BLOCK_SAMPLES];
            if let Ok(n) = self.encoder.encode_float(block, &mut self.out) {
                emit(AudioPacket { sound: 0, pts_us: self.pending_pts, data: Bytes::copy_from_slice(&self.out[..n]) });
            }
            used += BLOCK_SAMPLES;
            self.pending_pts += samples_to_us(BLOCK_SAMPLES);
        }
        self.pending.drain(..used);
        // Follow the capture clock so rounding never accumulates.
        if !self.pending.is_empty() {
            let end = pts + samples_to_us(samples.len());
            self.pending_pts = end.saturating_sub(samples_to_us(self.pending.len()));
        }
    }
}

fn samples_to_us(interleaved: usize) -> u64 {
    interleaved as u64 / 2 * 1_000_000 / 48_000
}

/// Lowers the bitrate quickly on congestion and recovers slowly.
struct RateControl {
    target: u32,
    current: u32,
    calm_secs: u32,
    /// Whether there was congestion before. Until then the bitrate rises quickly.
    congested: bool,
}

impl RateControl {
    fn new(target: u32) -> Self {
        Self { target, current: target, calm_secs: 0, congested: false }
    }

    fn update(&mut self, overrun: bool, backlog: f32) -> u32 {
        let factor = match (overrun, backlog) {
            (true, _) => 0.7,
            (_, b) if b > 0.5 => 0.85,
            _ => 1.0,
        };
        if factor < 1.0 {
            self.calm_secs = 0;
            self.congested = true;
            self.current = ((self.current as f32 * factor) as u32).max(MIN_BITRATE.min(self.target));
        } else {
            self.calm_secs += 1;
            let (wait, pause, growth) = if self.congested { (8, 4, 1.15) } else { (2, 2, 1.3) };
            if self.calm_secs >= wait && self.current < self.target {
                self.calm_secs = wait - pause;
                self.current = ((self.current as f32 * growth) as u32).min(self.target);
            }
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_rises_quickly_until_the_first_congestion() {
        let mut r = RateControl::new(15_000_000);
        r.current = OWN_RELAY_START;
        for _ in 0..6 {
            r.update(false, 0.0);
        }
        assert!(r.current > 8_000_000);
        let low = r.update(true, 1.0);
        for _ in 0..6 {
            assert_eq!(r.update(false, 0.0), low);
        }
    }

    #[test]
    fn bitrate_drops_on_congestion_and_recovers_to_target() {
        let mut r = RateControl::new(10_000_000);
        assert_eq!(r.update(false, 0.0), 10_000_000);
        let low = r.update(true, 1.0);
        assert!(low < 7_100_000);
        for _ in 0..20 {
            r.update(true, 1.0);
        }
        assert_eq!(r.current, MIN_BITRATE);
        for _ in 0..200 {
            r.update(false, 0.0);
        }
        assert_eq!(r.current, 10_000_000);
    }

    #[test]
    fn audio_blocks_are_contiguous_and_resync_after_gaps() {
        let mut enc = OpusBlocks::new().unwrap();
        let mut pts = Vec::new();
        // 10 ms chunks: every second push completes one block.
        for i in 0..10u64 {
            enc.push(&[0.0; 960], 1_000_000 + i * 10_000, |p| pts.push(p.pts_us));
        }
        assert_eq!(pts, [1_000_000, 1_020_000, 1_040_000, 1_060_000, 1_080_000]);
        enc.push(&[0.0; 1920], 5_000_000, |p| pts.push(p.pts_us));
        assert_eq!(pts.last(), Some(&5_000_000));
    }

    /// Run by ci/e2e-linux.sh, which plays a tone as `mpv`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs PipeWire and a tone"]
    fn settings_change_while_someone_watches() {
        use crate::{net::Node, watch::*};
        let rt = crate::runtime();
        let (host, viewer) = (Node::for_test(&rt, "host"), Node::for_test(&rt, "viewer"));
        let only = |app: &str| AudioSelection {
            mode: Mode::Only,
            include: vec![app.into()],
            exclude: vec![],
            ..Default::default()
        };
        let mut settings =
            Settings { fps: 30, bitrate: 5_000_000, limit: Limit::NONE, audio: only("firefox"), sounds: vec![] };
        let sources = vec![SourceId::TestPattern(720)];
        let share =
            Share::start(rt.handle(), ShareConfig { sources, settings: settings.clone(), remember: None }, || {});
        host.set_share(Some(share.clone()));
        let watch = Watch::start(rt.handle(), viewer, host.first_code(), || {});
        watch.set_volume(0.0);

        let started = std::cell::Cell::new(false);
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                let limit = if started.get() { 6 } else { 25 };
                assert!(
                    start.elapsed() < Duration::from_secs(limit),
                    "{what}: {:?} {:?}",
                    watch.stats(),
                    share.status()
                );
                // Nobody is thrown out by a change.
                assert!(!started.get() || watch.status() == WatchStatus::Playing);
                std::thread::sleep(Duration::from_millis(100));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        let width = || size(&watch, 0).0;
        let fps = || watch.pictures().first().map_or(0.0, |p| p.fps());
        wait("start", &|| width() == 1280 && (25.0..35.0).contains(&fps()));
        started.set(true);
        wait("silence", &|| watch.audio_packets.load(Relaxed) > 100);
        assert!(watch.take_peak() < 0.01);

        settings.audio = only("mpv");
        share.set_settings(settings.clone());
        wait("sound of another application", &|| watch.take_peak() > 0.2);
        settings.fps = 60;
        share.set_settings(settings.clone());
        wait("frame rate", &|| fps() > 45.0);
        share.change_sources(vec![SourceId::TestPattern(360)], None);
        wait("another picture", &|| width() == 640 && fps() > 45.0);
        assert_eq!((share.status().opened, share.status().picking), (2, false));
        settings.bitrate = 3_000_000;
        settings.audio.mode = Mode::Off;
        share.set_settings(settings.clone());
        std::thread::sleep(Duration::from_secs(1));
        let packets = watch.audio_packets.load(Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(watch.audio_packets.load(Relaxed), packets);
        watch.take_peak();
        assert_eq!(share.pictures.lock().unwrap()[0].ctl.bitrate.load(Relaxed), 3_000_000);
        settings.audio = only("mpv");
        share.set_settings(settings);
        wait("sound again", &|| watch.take_peak() > 0.2);

        assert_eq!(share.viewers().len(), 1);
        watch.stop();
        host.set_share(None);
        share.wait_for_end();
    }

    /// Run by ci/e2e-linux.sh. Slow pictures, so that any computer can keep up.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an encoder"]
    fn the_most_demanding_viewer_decides_the_size() {
        use crate::{net::Node, watch::*};
        let rt = crate::runtime();
        let node = |name: &str| Node::for_test(&rt, name);
        let audio = AudioSelection { mode: Mode::Off, ..Default::default() };
        let mut settings = Settings { fps: 10, bitrate: 3_000_000, limit: Limit::NONE, audio, sounds: vec![] };
        let sources = vec![SourceId::TestPattern(1440)];
        let cfg = ShareConfig { sources, settings: settings.clone(), remember: None };
        let share = Share::start(rt.handle(), cfg, || {});
        let host = node("host");
        host.set_share(Some(share.clone()));
        let join = |name: &str, limit| {
            let watch = Watch::new(host.first_code(), || {});
            watch.set_limit(limit);
            rt.spawn(run(watch.clone(), node(name)));
            watch
        };
        // Also notices when the picture takes a detour.
        let sizes = Mutex::new(vec![]);
        let format = || share.status().pictures.first()?.format.clone();
        let wait = |what: &str, wanted: (u32, u32), watches: &[&Arc<Watch>]| {
            let start = Instant::now();
            let mut good = 0;
            while good < 12 {
                let encoded = format().map(|(w, h, _)| (w, h));
                let shown = |w: &&Arc<Watch>| size(w, 0) == wanted;
                good = if encoded == Some(wanted) && watches.iter().all(shown) { good + 1 } else { 0 };
                let mut sizes = sizes.lock().unwrap();
                if encoded.is_some() && sizes.last() != Some(&encoded) {
                    sizes.push(encoded);
                }
                assert!(start.elapsed() < Duration::from_secs(25), "{what}: {sizes:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        let a = join("a", Limit(1920, 1080));
        wait("smaller screen", (1920, 1080), &[&a]);
        let b = join("b", Limit(1280, 720));
        wait("even smaller screen", (1920, 1080), &[&a, &b]);
        b.set_limit(Limit::NONE);
        wait("no limit", (2560, 1440), &[&a, &b]);
        settings.limit = Limit::from_height(720);
        share.set_settings(settings.clone());
        wait("limit of the host", (1280, 720), &[&a, &b]);
        settings.limit = Limit::NONE;
        share.set_settings(settings);
        wait("no limit again", (2560, 1440), &[&a, &b]);
        b.stop();
        wait("only the smaller screen is left", (1920, 1080), &[&a]);
        a.set_limit(Limit(1080, 1920));
        wait("upright screen", (1080, 608), &[&a]);
        println!("encoder: {:?}", format());
        let widths: Vec<_> = sizes.lock().unwrap().iter().map(|s| s.unwrap().0).collect();
        assert_eq!(widths, [1920, 2560, 1280, 2560, 1920, 1080]);
        a.stop();
        host.set_share(None);
        share.wait_for_end();
    }

    /// Run by ci/e2e-linux.sh.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an encoder"]
    fn the_host_sees_a_preview_without_viewers() {
        use crate::{net::Node, watch::*};
        let rt = crate::runtime();
        let audio = AudioSelection { mode: Mode::System, ..Default::default() };
        let settings = Settings { fps: 10, bitrate: 3_000_000, limit: Limit::NONE, audio, sounds: vec![] };
        let sources = vec![SourceId::TestPattern(720)];
        let share = Share::start(rt.handle(), ShareConfig { sources, settings, remember: None }, || {});
        let host = Node::for_test(&rt, "host");
        host.set_share(Some(share.clone()));
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(15), "{what}: {:?}", share.status());
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        let picture = || share.status().pictures[0].clone();
        let encoded = || picture().format.map(|(w, h, _)| (w, h));
        let seen = || share.preview(1).map(|f| (f.width, f.height));
        wait("ready", &|| share.status().ready);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(encoded(), None, "nobody needs it");

        wait("preview", &|| seen() == Some((640, 360)));
        assert!(encoded() == Some((640, 360)) && !picture().watched);
        let first = share.preview(1).unwrap();
        wait("it moves on", &|| !Arc::ptr_eq(&first, &share.preview(1).unwrap()));

        // The preview follows what viewers get, and does not end with them.
        let watch = Watch::start(rt.handle(), Node::for_test(&rt, "viewer"), host.first_code(), || {});
        watch.set_volume(0.0);
        wait("with a viewer", &|| size(&watch, 0) == (1280, 720) && seen() == Some((1280, 720)));
        assert!(picture().watched);
        watch.stop();
        wait("alone again", &|| seen() == Some((640, 360)) && !picture().watched);

        // It ends by itself when nobody looks at it any more.
        wait("end", &|| encoded().is_none());
        assert!(!share.pictures.lock().unwrap()[0].preview.is_open());
        assert!(share.preview(1).is_none(), "an old picture is still there");
        host.set_share(None);
        share.wait_for_end();
    }

    /// What a viewer sees of one of the pictures.
    #[cfg(target_os = "linux")]
    fn size(watch: &crate::watch::Watch, picture: usize) -> (u32, u32) {
        let frame = watch.pictures().get(picture).and_then(|p| p.frame());
        frame.map_or((0, 0), |f| (f.width, f.height))
    }

    /// Like version 0.3, which knows neither numbers nor lists. Reports the widths it gets.
    #[cfg(target_os = "linux")]
    async fn old_viewer(
        [node, host]: [Arc<crate::net::Node>; 2],
        token: proto::Token,
        widths: Arc<Mutex<Vec<u32>>>,
    ) -> Result<()> {
        let conn = node.ep.connect(host.ep.addr(), proto::ALPN_1).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        proto::write_hello(&mut send, &token, "old").await?;
        proto::read_name(&mut recv).await?;
        let mut decoder = platform::Decoder::new(Box::new(move |frame| {
            let mut widths = widths.lock().unwrap();
            if widths.last() != Some(&frame.width) {
                widths.push(frame.width);
            }
        }))?;
        let mut others = Vec::new();
        loop {
            let mut stream = conn.accept_uni().await?;
            let mut kind = [0];
            stream.read_exact(&mut kind).await?;
            if kind[0] != proto::STREAM_VIDEO {
                others.push(stream);
                continue;
            }
            while let Some((pts_us, mark, data)) = proto::read_media(&mut stream, proto::STREAM_VIDEO).await? {
                decoder.decode(&VideoPacket { pts_us, key: mark != 0, data })?;
            }
        }
    }

    /// Run by ci/e2e-linux.sh. Slow and small, so that any computer can keep up.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an encoder"]
    fn several_pictures_come_and_go() {
        use crate::{friends::Friend, net::Node, watch::*};
        let rt = crate::runtime();
        let node = |name: &str| Node::for_test(&rt, name);
        let host = node("host");
        let mut friends = ["Anna", "Ben", "Cleo"].map(|name| Friend::new(name.into()));
        friends[1].first_only = true;
        host.friends.set(friends.to_vec());
        let audio = AudioSelection { mode: Mode::Off, ..Default::default() };
        let settings = Settings { fps: 10, bitrate: 1_500_000, limit: Limit::NONE, audio, sounds: vec![] };
        let [p360, p480, p540, p720] = [360, 480, 540, 720].map(SourceId::TestPattern);
        let cfg = ShareConfig { sources: vec![p360, p720], settings, remember: None };
        let share = Share::start(rt.handle(), cfg, || {});
        host.set_share(Some(share.clone()));
        let watches = [0, 1].map(|i| Watch::new(host.code(&friends[i]), || {}));
        for (watch, name) in watches.iter().zip(["anna", "ben"]) {
            rt.spawn(run(watch.clone(), node(name)));
        }
        let [anna, ben] = &watches;
        let old = Arc::new(Mutex::new(Vec::new()));
        let old_viewer = old_viewer([node("cleo"), host.clone()], friends[2].token, old.clone());
        let old_task = rt.spawn(async { println!("the old viewer has left: {:?}", old_viewer.await) });

        let heights = |watch: &Watch| (0..watch.pictures().len()).map(|i| size(watch, i).1).collect::<Vec<_>>();
        let encoded = || share.status().pictures.iter().map(|p| p.format.is_some()).collect::<Vec<_>>();
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                let seen = watches.each_ref().map(|w| (w.status(), heights(w)));
                assert!(start.elapsed() < Duration::from_secs(20), "{what}: {seen:?} {:?} {:?}", old, share.status());
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        wait("both", &|| heights(anna) == [360, 720] && heights(ben) == [360] && *old.lock().unwrap() == [640]);
        let names: Vec<_> = anna.pictures().iter().map(|p| (p.number, p.name())).collect();
        assert_eq!(names, [(1, "Bild 1".into()), (2, "Bild 2".into())]);

        // Another picture takes the place of the first one. The second one just goes on.
        let second = (share.pictures.lock().unwrap()[1].clone(), anna.pictures()[1].clone());
        let skipped = second.1.skipped();
        share.change_sources(vec![p540, p720], None);
        wait("another first one", &|| heights(anna) == [540, 720] && heights(ben) == [540]);
        wait("the old viewer follows", &|| *old.lock().unwrap() == [640, 960]);
        assert!(Arc::ptr_eq(&second.0, &share.pictures.lock().unwrap()[1]));
        assert!(Arc::ptr_eq(&second.1, &anna.pictures()[1]));
        assert_eq!((anna.pictures()[0].number, second.1.skipped()), (1, skipped));
        assert_eq!(encoded(), [true, true]);

        // Nobody needs the second one for a while.
        anna.set_wanted(&second.1, false);
        wait("only the first one is encoded", &|| encoded() == [true, false]);
        let last = second.1.frame().unwrap();
        anna.set_wanted(&second.1, true);
        wait("both again", &|| encoded() == [true, true] && !Arc::ptr_eq(&last, &second.1.frame().unwrap()));

        // Swapped, and one more in between.
        share.change_sources(vec![p720, p480, p540], None);
        wait("three", &|| heights(anna) == [720, 480, 540] && heights(ben) == [720]);
        wait("the old viewer gets the first one", &|| *old.lock().unwrap() == [640, 960, 1280]);
        assert_eq!(anna.pictures().iter().map(|p| p.number).collect::<Vec<_>>(), [2, 3, 1]);
        friends[1].first_only = false;
        host.friends.set(friends.to_vec());
        host.recheck();
        wait("Ben may see everything", &|| heights(ben) == [720, 480, 540]);
        share.change_sources(vec![p480], None);
        wait("one is left", &|| heights(anna) == [480] && heights(ben) == [480] && encoded() == [true]);

        assert_eq!(share.viewers().len(), 3);
        assert!(!old_task.is_finished());
        watches.iter().for_each(|w| w.stop());
        old_task.abort();
        host.set_share(None);
        share.wait_for_end();
    }

    /// Run by ci/e2e-linux.sh, where Firefox is loud and mpv is quiet.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an encoder and PipeWire"]
    fn every_picture_has_its_own_sound() {
        /// Each sound with its loudest sample.
        type Peaks = [(u8, f32)];
        use crate::{friends::Friend, net::Node, watch::*};
        let rt = crate::runtime();
        let node = |name: &str| Node::for_test(&rt, name);
        let host = node("host");
        let mut friends = ["Anna", "Ben"].map(|name| Friend::new(name.into()));
        friends[1].first_only = true;
        host.friends.set(friends.to_vec());
        let only = |app: &str| AudioSelection {
            mode: Mode::Only,
            include: vec![app.into()],
            exclude: vec![],
            ..Default::default()
        };
        let sounds = vec![("Bild 2".to_owned(), only("firefox")), ("Bild 3".to_owned(), only("mpv"))];
        let mut settings =
            Settings { fps: 10, bitrate: 1_500_000, limit: Limit::NONE, audio: Default::default(), sounds };
        let sources = [360, 480, 540].map(SourceId::TestPattern).to_vec();
        let cfg = ShareConfig { sources, settings: settings.clone(), remember: None };
        let share = Share::start(rt.handle(), cfg, || {});
        host.set_share(Some(share.clone()));
        let watches = [0, 1].map(|i| Watch::new(host.code(&friends[i]), || {}));
        for (watch, name) in watches.iter().zip(["anna", "ben"]) {
            watch.set_volume(0.0);
            rt.spawn(run(watch.clone(), node(name)));
        }
        let [anna, ben] = &watches;
        // What arrives within a second, by number: the loudest sample of each sound.
        let arrives = |watch: &Watch| {
            watch.peaks.lock().unwrap().clear();
            std::thread::sleep(Duration::from_secs(1));
            let mut peaks: Vec<_> = watch.peaks.lock().unwrap().iter().map(|(n, p)| (*n, *p)).collect();
            peaks.sort_by_key(|(n, _)| *n);
            peaks
        };
        let loud = |p: f32| (0.4..0.6).contains(&p);
        let quiet = |p: f32| (0.05..0.15).contains(&p);
        let wait = |what: &str, watch: &Watch, done: &dyn Fn(&Peaks) -> bool| {
            let start = Instant::now();
            loop {
                let peaks = arrives(watch);
                if done(&peaks) {
                    println!("{what}: {} ms, {peaks:?}", start.elapsed().as_millis());
                    return;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "{what}: {peaks:?} {:?}", share.status());
            }
        };

        // The first picture is a monitor and has everything, so the others are not needed.
        wait("everything", anna, &|p| matches!(p, [(1, p)] if *p > 0.3));
        let list: Vec<_> = anna.sounds().iter().map(|s| (s.number, s.whole, s.name.clone())).collect();
        assert_eq!(list, [(1, true, "Bild 1".into()), (2, false, "Bild 2".into()), (3, false, "Bild 3".into())]);
        // Whoever only sees one picture has nothing to choose from.
        wait("a single sound", ben, &|p| matches!(p, [(0, p)] if *p > 0.3));
        assert!(ben.sounds().is_empty());

        let sounds = anna.sounds();
        anna.set_heard(&sounds[0], false);
        wait("one for each", anna, &|p| matches!(p, [(2, a), (3, b)] if loud(*a) && quiet(*b)));
        anna.set_heard(&sounds[1], false);
        wait("only the last one", anna, &|p| matches!(p, [(3, p)] if quiet(*p)));
        anna.set_heard(&sounds[2], false);
        wait("nothing", anna, &|p| p.is_empty());
        anna.set_heard(&sounds[0], true);
        wait("everything again", anna, &|p| matches!(p, [(1, p)] if *p > 0.3));
        assert!(!anna.hears(&sounds[1]) && !anna.hears(&sounds[2]));

        // Ben must not hear what belongs to pictures that he cannot see.
        settings.sounds.push(("Bild 1".into(), only("mpv")));
        share.set_settings(settings.clone());
        wait("the first picture's own sound", ben, &|p| matches!(p, [(0, p)] if quiet(*p)));
        // The same as that of the third picture, so it is there only once.
        wait("the same sound twice", anna, &|p| p.iter().all(|(n, _)| *n < 3) && !p.is_empty());
        assert_eq!(anna.sounds().iter().map(|s| s.number).collect::<Vec<_>>(), [1, 2]);
        // One for all of them, like before.
        settings.audio = only("firefox");
        share.set_settings(settings);
        wait("a common sound", anna, &|p| matches!(p, [(0, p)] if loud(*p)));
        assert!(anna.sounds().is_empty() && share.status().audio_error.is_none());
        watches.iter().for_each(|w| w.stop());
        host.set_share(None);
        share.wait_for_end();
    }

    /// Run by ci/remote-linux.sh, which checks what has arrived.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an invisible desktop"]
    fn a_viewer_controls_the_desktop() {
        use crate::{
            net::Node,
            remote::{Input, Phase, Policy, Reason},
            watch::*,
        };
        let rt = crate::runtime();
        let (host, viewer) = (Node::for_test(&rt, "host"), Node::for_test(&rt, "viewer"));
        let audio = AudioSelection { mode: Mode::Off, ..Default::default() };
        let settings = Settings { fps: 30, bitrate: 3_000_000, limit: Limit::NONE, audio, sounds: vec![] };
        let cfg = ShareConfig { sources: vec![SourceId::TestPattern(360)], settings, remember: None };
        let share = Share::start(rt.handle(), cfg, || {});
        host.set_share(Some(share.clone()));
        let watch = Watch::start(rt.handle(), viewer, host.first_code(), || {});
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                assert!(
                    start.elapsed() < Duration::from_secs(25),
                    "{what}: {:?} {:?}",
                    watch.status(),
                    share.remote.error()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        wait("picture", &|| size(&watch, 0).0 > 0);
        watch.remote.ask();
        wait("refused", &|| watch.remote.phase() == Phase::Off(Some(Reason::Refused)));
        share.remote.attend();
        let mut friends = host.friends.list();
        friends[0].control = Policy::Accept;
        host.friends.set(friends);
        host.recheck();
        watch.remote.ask();
        wait("control", &|| watch.remote.phase() == Phase::Active);
        assert_eq!(share.remote.active().as_deref(), Some("Kim („viewer“)"));
        assert!(watch.stats().delay_ms <= 150);

        let send = |inputs: &[Input]| {
            for input in inputs {
                watch.remote.send(*input);
                std::thread::sleep(Duration::from_millis(60));
            }
        };
        let tap = |code| [Input::Key(code, true), Input::Key(code, false)];
        send(&[Input::Move(16384, 32768), Input::Button(0, true), Input::Button(0, false)]);
        send(&[Input::Button(4, true), Input::Button(4, false)]);
        send(&[Input::Wheel(0, -120), Input::Wheel(120, 0), Input::Wheel(0, 40)]);
        // On a German keyboard: z, question mark and the euro sign.
        send(&tap(21));
        for (modifier, code) in [(42, 12), (100, 18)] {
            send(&[Input::Key(modifier, true)]);
            send(&tap(code));
            send(&[Input::Key(modifier, false)]);
        }
        // Still held when the host ends it.
        send(&[Input::Key(29, true), Input::Button(1, true)]);
        share.remote.end();
        wait("end", &|| watch.remote.phase() == Phase::Off(Some(Reason::Ended)));
        assert_eq!(share.remote.active(), None);
        assert_eq!(watch.status(), WatchStatus::Playing);
        watch.stop();
        host.set_share(None);
        std::thread::sleep(Duration::from_secs(2));
    }
}
