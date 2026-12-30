//! Viewer side: connection, decoding, presentation and sound.

use crate::{
    clock::now_us,
    media::{AudioPacket, Frame, VideoPacket},
    net::{self, CLOSE_DENIED, CLOSE_OFFLINE, CLOSE_PAUSED, Node, OwnRelay},
    platform::{self, Decoder, Limit},
    proto::{self, ALPN, ALPN_1, ShareCode, Token, Wish},
    remote::Controller,
    share::CLOSE_ENDED,
    sync::{AudioRing, PlayClock},
};
use anyhow::{Context, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use iroh::endpoint::{ConnectOptions, Connection, ConnectionError, RecvStream, VarInt};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot},
    task::JoinSet,
    time::{sleep, timeout},
};

/// Hosts answer sooner than that, unless they have to ask somebody.
const ANSWER_TIME: Duration = Duration::from_millis(1500);

/// How long before presentation a packet is decoded. Holding back compressed
/// packets instead of decoded pictures keeps memory use small.
const DECODE_LEAD_US: u64 = 40_000;
const MIN_DELAY_US: i64 = 150_000;
/// Remote control has to react quickly, that is worth an occasional hiccup.
const CONTROL_DELAY_US: i64 = 70_000;
/// How long to look for a direct way before the relay of the host is used.
const FIND_DIRECT: Duration = Duration::from_secs(4);
const CALL_RELAY: Duration = Duration::from_secs(8);
const RETRY_RELAY: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq, Debug)]
pub enum WatchStatus {
    Connecting,
    /// The host has to agree first.
    Asking,
    /// Not playing; reconnects automatically.
    Waiting(String),
    Playing,
    Failed(String),
}

#[derive(Clone, Default, Debug)]
pub struct WatchStats {
    pub mbps: f32,
    pub relay: bool,
    pub rtt_ms: u32,
    pub delay_ms: u32,
}

/// One of the pictures that the host shares at the same time.
pub struct Picture {
    /// Tells it apart from the others. 0 if the host only knows one.
    pub number: u8,
    name: Mutex<String>,
    current: Mutex<Option<Arc<Frame>>>,
    /// Whether anybody can see it here.
    wanted: AtomicBool,
    want_key: AtomicBool,
    shown: AtomicU32,
    /// Pictures per second as f32 bits.
    fps: AtomicU32,
    skipped: AtomicU32,
}

impl Picture {
    fn new(number: u8) -> Self {
        Self {
            number,
            name: Default::default(),
            current: Default::default(),
            wanted: AtomicBool::new(true),
            want_key: AtomicBool::new(false),
            shown: AtomicU32::new(0),
            fps: AtomicU32::new(0),
            skipped: AtomicU32::new(0),
        }
    }

    /// What the host calls it. Older ones do not tell.
    pub fn name(&self) -> String {
        self.name.lock().unwrap().clone()
    }

    pub fn frame(&self) -> Option<Arc<Frame>> {
        self.current.lock().unwrap().clone()
    }

    pub fn fps(&self) -> f32 {
        f32::from_bits(self.fps.load(Relaxed))
    }

    /// How many came too late to be shown.
    pub fn skipped(&self) -> u32 {
        self.skipped.load(Relaxed)
    }
}

/// One of the sounds that the host transmits separately.
pub struct Sound {
    pub number: u8,
    pub name: String,
    /// Contains all the others. While this one is on, they are not needed.
    pub whole: bool,
    on: AtomicBool,
    volume: AtomicU32,
}

impl Sound {
    fn new(number: u8, whole: bool, name: String) -> Self {
        Self { number, name, whole, on: AtomicBool::new(true), volume: AtomicU32::new(1f32.to_bits()) }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.to_bits(), Relaxed);
    }
}

pub struct Watch {
    pub code: ShareCode,
    status: Mutex<WatchStatus>,
    pub host_name: Mutex<String>,
    /// In the order of the host. Empty while there is no connection.
    pictures: Mutex<Vec<Arc<Picture>>>,
    /// Empty if the host only has a single one.
    sounds: Mutex<Vec<Arc<Sound>>>,
    /// The host does not know yet what we want to hear.
    tell_sounds: AtomicBool,
    stats: Mutex<WatchStats>,
    volume: AtomicU32,
    /// The loudest sample of each sound that has arrived.
    #[cfg(test)]
    pub peaks: Mutex<HashMap<u8, f32>>,
    /// The largest useful size of a picture.
    limit: Mutex<Limit>,
    /// There is something to ask the host for.
    asked: Notify,
    closed: AtomicBool,
    close: Notify,
    bytes: AtomicU64,
    pub audio_packets: AtomicU32,
    /// Loudest received sample since the last reading, as f32 bits.
    peak: AtomicU32,
    repaint: Box<dyn Fn() + Send + Sync>,
    pub remote: Controller,
}

impl Watch {
    pub fn start(
        rt: &tokio::runtime::Handle,
        node: Arc<Node>,
        code: ShareCode,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let watch = Self::new(code, repaint);
        rt.spawn(run(watch.clone(), node));
        watch
    }

    /// A stream that is not connected yet.
    pub fn new(code: ShareCode, repaint: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            code,
            status: Mutex::new(WatchStatus::Connecting),
            host_name: Default::default(),
            pictures: Default::default(),
            sounds: Default::default(),
            tell_sounds: Default::default(),
            stats: Default::default(),
            volume: AtomicU32::new(1f32.to_bits()),
            #[cfg(test)]
            peaks: Default::default(),
            limit: Default::default(),
            asked: Notify::new(),
            closed: AtomicBool::new(false),
            close: Notify::new(),
            bytes: AtomicU64::new(0),
            audio_packets: AtomicU32::new(0),
            peak: AtomicU32::new(0),
            repaint: Box::new(repaint),
            remote: Default::default(),
        })
    }

    /// Asks the host for pictures that are not larger than this.
    pub fn set_limit(&self, limit: Limit) {
        if std::mem::replace(&mut *self.limit.lock().unwrap(), limit) != limit {
            self.asked.notify_one();
        }
    }

    /// Hosts do not send what is not wanted. Only older ones always do.
    pub fn set_wanted(&self, picture: &Picture, wanted: bool) {
        if picture.wanted.swap(wanted, Relaxed) != wanted {
            self.asked.notify_one();
        }
    }

    /// What the host does not know yet. `told` holds the sizes that it knows,
    /// see [`Wish::Size`].
    pub fn wishes(&self, told: &mut HashMap<u8, Option<Limit>>, numbered: bool) -> Vec<Wish> {
        let pictures = self.pictures();
        let limit = *self.limit.lock().unwrap();
        let size = |p: &Arc<Picture>| (!numbered || p.wanted.load(Relaxed)).then_some(limit);
        let sizes = pictures.iter().map(|p| (p.number, size(p)));
        let mut wishes = Vec::new();
        // The first one is for pictures that are still unknown.
        for (number, size) in std::iter::once((0, Some(limit))).chain(sizes) {
            if told.get(&number).or(told.get(&0)) != Some(&size) {
                told.insert(number, size);
                wishes.push(Wish::Size(number, size));
            }
        }
        let keys = pictures.iter().filter(|p| p.want_key.swap(false, Relaxed));
        wishes.extend(keys.map(|p| Wish::Keyframe(p.number)));
        if self.tell_sounds.swap(false, Relaxed) {
            wishes.push(Wish::Sounds(self.wanted_sounds()));
        }
        wishes
    }

    pub fn stop(&self) {
        self.closed.store(true, Relaxed);
        self.close.notify_one();
    }

    pub fn status(&self) -> WatchStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn stats(&self) -> WatchStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn pictures(&self) -> Vec<Arc<Picture>> {
        self.pictures.lock().unwrap().clone()
    }

    /// Adds a picture with a name like "Monitor 1".
    #[cfg(test)]
    pub fn pretend(&self, number: u8, width: u32, height: u32) {
        let (stride, size) = (width as usize, (width * height) as usize);
        let data = vec![0; size * 3 / 2];
        let frame = Frame { width, height, stride, pts_us: 0, uv_offset: size, data, pool: None };
        let picture = Picture::new(number);
        *picture.name.lock().unwrap() = format!("Monitor {number}");
        *picture.current.lock().unwrap() = Some(Arc::new(frame));
        self.pictures.lock().unwrap().push(Arc::new(picture));
        self.set_status(WatchStatus::Playing);
    }

    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Relaxed))
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.to_bits(), Relaxed);
    }

    /// Follows the list of the host. What was chosen before stays.
    pub fn update_sounds(&self, list: Vec<(u8, bool, String)>) {
        let mut sounds = self.sounds.lock().unwrap();
        let old = std::mem::take(&mut *sounds);
        sounds.extend(list.into_iter().map(|(number, whole, name)| {
            let new = Sound::new(number, whole, name);
            if let Some(known) = old.iter().find(|s| (s.number, s.whole) == (number, whole)) {
                new.on.store(known.on.load(Relaxed), Relaxed);
                new.set_volume(known.volume());
            }
            Arc::new(new)
        }));
        drop(sounds);
        self.tell_sounds.store(true, Relaxed);
        self.asked.notify_one();
        (self.repaint)();
    }

    pub fn sounds(&self) -> Vec<Arc<Sound>> {
        self.sounds.lock().unwrap().clone()
    }

    /// Whether this one can be heard: the first one with everything that is on, or
    /// else whatever is on.
    pub fn hears(&self, sound: &Sound) -> bool {
        let sounds = self.sounds.lock().unwrap();
        let whole = sounds.iter().find(|s| s.whole && s.on.load(Relaxed));
        whole.map_or(sound.on.load(Relaxed), |w| w.number == sound.number)
    }

    /// Switches one on or off. A sound that is already part of another one takes its
    /// place.
    pub fn set_heard(&self, sound: &Sound, on: bool) {
        if on {
            self.sounds().iter().filter(|s| s.whole).for_each(|s| s.on.store(false, Relaxed));
        }
        sound.on.store(on, Relaxed);
        self.tell_sounds.store(true, Relaxed);
        self.asked.notify_one();
    }

    /// For the host. 0 is none of them.
    fn wanted_sounds(&self) -> Vec<u8> {
        let sounds = self.sounds();
        let wanted: Vec<_> = sounds.iter().filter(|s| self.hears(s)).map(|s| s.number).collect();
        if wanted.is_empty() && !sounds.is_empty() { vec![0] } else { wanted }
    }

    /// How loud a sound is played. The number is 0 for a single one with everything.
    fn volume_of(&self, number: u8) -> f32 {
        let sound = self.sounds().into_iter().find(|s| s.number == number);
        // The host may not know for a moment that it is not wanted any more.
        self.volume() * sound.map_or(1.0, |s| if self.hears(&s) { s.volume() } else { 0.0 })
    }

    fn set_status(&self, s: WatchStatus) {
        *self.status.lock().unwrap() = s;
        (self.repaint)();
    }
}

pub async fn run(watch: Arc<Watch>, node: Arc<Node>) {
    loop {
        let end = tokio::select! {
            r = session(&watch, &node) => r,
            _ = watch.close.notified() => break,
        };
        let status = match end {
            Err(e) if e.is::<Denied>() => {
                watch.pictures.lock().unwrap().clear();
                watch.set_status(WatchStatus::Failed(
                    "Dieser Code gilt nicht mehr.\nLass dir einen neuen schicken.".into(),
                ));
                return;
            }
            Err(e) => WatchStatus::Waiting(format!("{e:#}")),
        };
        watch.pictures.lock().unwrap().clear();
        watch.set_status(status);
        tokio::select! {
            _ = sleep(Duration::from_secs(3)) => {}
            _ = watch.close.notified() => break,
        }
    }
}

#[derive(Debug)]
struct Denied;

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("denied")
    }
}

impl std::error::Error for Denied {}

/// Turns the reason a connection ended into something worth showing.
fn explain(conn: &Connection, error: anyhow::Error) -> anyhow::Error {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == CLOSE_DENIED => Denied.into(),
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == CLOSE_OFFLINE => {
            anyhow!("Stream ist gerade offline")
        }
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == CLOSE_PAUSED => {
            anyhow!("Du darfst hier gerade nicht zuschauen")
        }
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == CLOSE_ENDED => anyhow!("Stream beendet"),
        Some(_) => anyhow!("Verbindung verloren"),
        None => error,
    }
}

async fn session(watch: &Arc<Watch>, node: &Node) -> Result<std::convert::Infallible> {
    let connect = async {
        let options = ConnectOptions::new().with_additional_alpns(vec![ALPN_1.to_vec()]);
        anyhow::Ok(node.ep.connect_with_opts(watch.code.id, ALPN, options).await?.await?)
    };
    let conn = timeout(Duration::from_secs(20), connect)
        .await
        .context("Host nicht erreichbar")?
        .map_err(|_| anyhow!("Host nicht erreichbar"))?;
    // The second part proves that we may watch.
    let (mut conn, mut token) = (conn, watch.code.token);
    loop {
        // Closes the connection on every exit path, including cancellation.
        let _guard = CloseGuard(conn.clone());
        (conn, token) = play(watch, node, &conn, &token).await.map_err(|e| {
            let e = explain(&conn, e);
            // A pass is only good for this stream. The code may still be.
            if token != watch.code.token && e.is::<Denied>() { anyhow!("Verbindung verloren") } else { e }
        })?;
    }
}

/// Finishes with a better connection to the same host, if there is no direct
/// way and it has a relay of its own.
async fn change_way(
    watch: &Watch,
    node: &Node,
    conn: &Connection,
    relay: oneshot::Receiver<(OwnRelay, Token)>,
) -> (Connection, Token) {
    let Ok((relay, pass)) = relay.await else { return std::future::pending().await };
    let mut pause = FIND_DIRECT;
    loop {
        sleep(pause).await;
        if !net::path_info(conn).0 && !net::only_relays() {
            continue;
        }
        match timeout(CALL_RELAY, node.call_through(&relay, watch.code.id)).await {
            Ok(Ok(better)) => return (better, pass),
            Ok(Err(e)) => eprintln!("Relay des Hosts: {e:#}"),
            Err(_) => eprintln!("Relay des Hosts: keine Antwort"),
        }
        pause = RETRY_RELAY;
    }
}

struct CloseGuard(Connection);

impl Drop for CloseGuard {
    fn drop(&mut self) {
        self.0.close(VarInt::from_u32(0), b"");
    }
}

/// Returns a better connection once there is one.
async fn play(watch: &Arc<Watch>, node: &Node, conn: &Connection, token: &Token) -> Result<(Connection, Token)> {
    let numbered = conn.alpn() == ALPN;
    let (mut control, mut recv) = conn.open_bi().await?;
    let own_name = node.name.lock().unwrap().clone();
    proto::write_hello(&mut control, token, &own_name).await?;
    // Right away, so that the first pictures already have the right size.
    let limit = *watch.limit.lock().unwrap();
    let mut told = HashMap::from([(0, Some(limit))]);
    control.write_all(&Wish::Size(0, Some(limit)).message(numbered)).await?;
    let host_name = {
        let mut welcome = std::pin::pin!(proto::read_name(&mut recv));
        tokio::select! {
            name = &mut welcome => name?,
            // Whoever has a pass was let in before.
            _ = sleep(ANSWER_TIME), if *token == watch.code.token => {
                watch.set_status(WatchStatus::Asking);
                welcome.await?
            }
        }
    };
    *watch.host_name.lock().unwrap() = host_name;
    watch.set_status(WatchStatus::Playing);

    let clock = Arc::new(PlayClock::new(MIN_DELAY_US));
    let alive = Arc::new(AtomicBool::new(true));
    let _stop_threads = StopFlag(alive.clone());
    let feeds = Feeds { watch: watch.clone(), clock: clock.clone(), alive, list: Default::default() };
    let feeds = Arc::new(feeds);
    if !numbered {
        feeds.update(vec![(0, String::new())]);
    }
    let (audio_tx, audio_rx) = mpsc::channel::<AudioPacket>();
    {
        let (watch, clock) = (watch.clone(), clock.clone());
        spawn_thread("audio", move || audio_loop(audio_rx, &watch, &clock));
    }

    let (offer, offered) = oneshot::channel();
    let messages = async {
        let mut offer = Some(offer);
        if !numbered {
            // Older hosts never send any.
            std::future::pending::<()>().await;
        }
        loop {
            let (kind, content) = proto::read_message(&mut recv).await?;
            if kind == proto::PICTURES {
                feeds.update(proto::parse_pictures(&content));
            }
            if kind == proto::SOUNDS {
                watch.update_sounds(proto::parse_sounds(&content));
            }
            if kind == proto::OWN_RELAY
                && let (Some(relay), Some(offer)) = (OwnRelay::parse(&content), offer.take())
            {
                let _ = offer.send(relay);
            }
        }
    };
    let receive = async {
        let mut readers = JoinSet::new();
        // Told when the last stream of a picture has been read.
        let mut finished = HashMap::new();
        loop {
            let mut stream = tokio::select! {
                stream = conn.accept_uni() => stream?,
                Some(end) = readers.join_next() => {
                    end??;
                    continue;
                }
            };
            let mut byte = [0u8];
            if stream.read_exact(&mut byte).await.is_err() {
                continue;
            }
            match byte[0] {
                proto::STREAM_VIDEO => {
                    let mut number = [0u8];
                    if numbered && stream.read_exact(&mut number).await.is_err() {
                        continue;
                    }
                    let (done, end) = oneshot::channel::<()>();
                    let previous = finished.insert(number[0], end);
                    let feeds = feeds.clone();
                    readers.spawn(async move {
                        // The previous epoch was reset; finish it before the next.
                        if let Some(previous) = previous {
                            let _ = previous.await;
                        }
                        let _done = done;
                        read_video(stream, number[0], &feeds).await
                    });
                }
                proto::STREAM_AUDIO => {
                    readers.spawn(read_audio(stream, watch.clone(), clock.clone(), audio_tx.clone()));
                }
                other => bail!("Unbekannter Stream-Typ {other}"),
            }
        }
    };
    let requests = async {
        loop {
            watch.asked.notified().await;
            let wishes = watch.wishes(&mut told, numbered);
            let messages: Vec<u8> = wishes.into_iter().flat_map(|w| w.message(numbered)).collect();
            control.write_all(&messages).await?;
            sleep(Duration::from_millis(500)).await;
        }
    };
    let measure = async {
        let mut last = now_us();
        loop {
            sleep(Duration::from_secs(1)).await;
            let now = now_us();
            let secs = (now - last) as f32 * 1e-6;
            last = now;
            for p in watch.pictures() {
                p.fps.store((p.shown.swap(0, Relaxed) as f32 / secs).to_bits(), Relaxed);
            }
            let (relay, rtt_ms) = net::path_info(conn);
            let mbps = watch.bytes.swap(0, Relaxed) as f32 * 8e-6 / secs;
            *watch.stats.lock().unwrap() = WatchStats { mbps, relay, rtt_ms, delay_ms: clock.delay_ms() };
            (watch.repaint)();
        }
    };
    let set_delay = |active| clock.set_min_delay(if active { CONTROL_DELAY_US } else { MIN_DELAY_US });
    let connect = || async { Ok(conn.open_bi().await?) };
    let remote_control = watch.remote.run(connect, platform::open_clipboard, set_delay, &*watch.repaint);
    tokio::select! {
        r = receive => r,
        r = messages => r,
        r = requests => r,
        r = remote_control => Err(r.err().unwrap_or_else(|| anyhow!("Verbindung getrennt"))),
        better = change_way(watch, node, conn, offered) => Ok(better),
        () = measure => unreachable!(),
        e = conn.closed() => Err(e.into()),
    }
}

struct StopFlag(Arc<AtomicBool>);

impl Drop for StopFlag {
    fn drop(&mut self) {
        self.0.store(false, Relaxed);
    }
}

fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().name(name.into()).spawn(f).expect("spawn thread");
}

/// A picture and the way to its decoder, which ends together with this.
#[derive(Clone)]
struct Feed {
    picture: Arc<Picture>,
    packets: mpsc::Sender<VideoPacket>,
}

/// Follows the host's list of pictures. They have one clock in common, so that
/// they fit together and to the sound.
struct Feeds {
    watch: Arc<Watch>,
    clock: Arc<PlayClock>,
    alive: Arc<AtomicBool>,
    list: tokio::sync::watch::Sender<Vec<Feed>>,
}

impl Feeds {
    fn update(&self, pictures: Vec<(u8, String)>) {
        self.list.send_modify(|list| {
            let old = std::mem::take(list);
            for (number, name) in pictures {
                let known = old.iter().find(|f| f.picture.number == number).cloned();
                let feed = known.unwrap_or_else(|| self.open(number));
                *feed.picture.name.lock().unwrap() = name;
                list.push(feed);
            }
            *self.watch.pictures.lock().unwrap() = list.iter().map(|f| f.picture.clone()).collect();
        });
        (self.watch.repaint)();
    }

    fn open(&self, number: u8) -> Feed {
        let picture = Arc::new(Picture::new(number));
        let (packets, packet_rx) = mpsc::channel::<VideoPacket>();
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Frame>(2);
        {
            let (watch, picture) = (self.watch.clone(), picture.clone());
            let (clock, alive) = (self.clock.clone(), self.alive.clone());
            spawn_thread("decode", move || decode_loop(packet_rx, frame_tx, &watch, &picture, &clock, &alive));
        }
        {
            let (watch, picture) = (self.watch.clone(), picture.clone());
            let (clock, alive) = (self.clock.clone(), self.alive.clone());
            spawn_thread("present", move || present_loop(frame_rx, &watch, &picture, &clock, &alive));
        }
        Feed { picture, packets }
    }

    /// Waits for the list if the stream was faster.
    async fn get(&self, number: u8) -> Option<Feed> {
        let mut list = self.list.subscribe();
        let find = |list: &Vec<Feed>| list.iter().find(|f| f.picture.number == number).cloned();
        let list = timeout(Duration::from_secs(10), list.wait_for(|l| find(l).is_some())).await.ok()?.ok()?;
        find(&list)
    }
}

async fn read_video(mut stream: RecvStream, number: u8, feeds: &Feeds) -> Result<()> {
    let Some(feed) = feeds.get(number).await else { return Ok(()) };
    while let Some((pts_us, mark, data)) = proto::read_media(&mut stream, proto::STREAM_VIDEO).await? {
        feeds.clock.on_arrival(pts_us, now_us());
        feeds.watch.bytes.fetch_add(data.len() as u64, Relaxed);
        if feed.packets.send(VideoPacket { pts_us, key: mark != 0, data }).is_err() {
            break;
        }
    }
    Ok(())
}

async fn read_audio(
    mut stream: RecvStream,
    watch: Arc<Watch>,
    clock: Arc<PlayClock>,
    tx: mpsc::Sender<AudioPacket>,
) -> Result<()> {
    while let Some((pts_us, sound, data)) = proto::read_media(&mut stream, proto::STREAM_AUDIO).await? {
        clock.on_arrival(pts_us, now_us());
        watch.bytes.fetch_add(data.len() as u64, Relaxed);
        watch.audio_packets.fetch_add(1, Relaxed);
        if tx.send(AudioPacket { sound, pts_us, data }).is_err() {
            break;
        }
    }
    Ok(())
}

/// Sleeps until the timestamp is due (minus `lead`), following clock changes.
fn wait_until_due(clock: &PlayClock, pts_us: u64, lead: u64, alive: &AtomicBool) {
    while alive.load(Relaxed) {
        let Some(due) = clock.due(pts_us) else { return };
        let left = due.saturating_sub(lead).saturating_sub(now_us());
        if left == 0 {
            return;
        }
        std::thread::sleep(Duration::from_micros(left.min(50_000)));
    }
}

fn decode_loop(
    rx: mpsc::Receiver<VideoPacket>,
    tx: mpsc::SyncSender<Frame>,
    watch: &Watch,
    picture: &Picture,
    clock: &PlayClock,
    alive: &AtomicBool,
) {
    let want_key = || {
        picture.want_key.store(true, Relaxed);
        watch.asked.notify_one();
    };
    let mut decoder: Option<Decoder> = None;
    for packet in rx {
        if !alive.load(Relaxed) {
            return;
        }
        if decoder.is_none() && !packet.key {
            want_key();
            continue;
        }
        wait_until_due(clock, packet.pts_us, DECODE_LEAD_US, alive);
        let result = (|| {
            if decoder.is_none() {
                let tx = tx.clone();
                decoder = Some(Decoder::new(Box::new(move |frame| {
                    let _ = tx.send(frame);
                }))?);
            }
            decoder.as_mut().unwrap().decode(&packet)
        })();
        if let Err(e) = result {
            eprintln!("Decoder: {e:#}");
            decoder = None;
            want_key();
        }
    }
}

fn present_loop(rx: mpsc::Receiver<Frame>, watch: &Watch, picture: &Picture, clock: &PlayClock, alive: &AtomicBool) {
    let mut next = rx.recv().ok();
    while let Some(frame) = next {
        wait_until_due(clock, frame.pts_us, 0, alive);
        if !alive.load(Relaxed) {
            return;
        }
        next = rx.try_recv().ok();
        let late = clock.due(frame.pts_us).is_some_and(|d| now_us() > d + 50_000);
        if late && next.is_some() {
            picture.skipped.fetch_add(1, Relaxed);
            continue;
        }
        *picture.current.lock().unwrap() = Some(Arc::new(frame));
        picture.shown.fetch_add(1, Relaxed);
        (watch.repaint)();
        if next.is_none() {
            next = rx.recv().ok();
        }
    }
}

/// Plays one of the sounds.
struct Player {
    decoder: opus::Decoder,
    ring: Arc<Mutex<AudioRing>>,
    broken: Arc<AtomicBool>,
    output: Option<(cpal::Stream, Playing)>,
    retry_at: u64,
    /// When the last packet arrived.
    used: u64,
}

/// Longer than anything that waits to be played.
const UNUSED_US: u64 = 3_000_000;

impl Player {
    fn new(now: u64) -> Result<Self> {
        Ok(Self {
            decoder: opus::Decoder::new(48_000, opus::Channels::Stereo)?,
            ring: Default::default(),
            broken: Arc::new(AtomicBool::new(true)),
            output: None,
            retry_at: 0,
            used: now,
        })
    }
}

fn audio_loop(rx: mpsc::Receiver<AudioPacket>, watch: &Arc<Watch>, clock: &Arc<PlayClock>) {
    let mut pcm = vec![0f32; 5760 * 2];
    let mut players: HashMap<u8, Player> = HashMap::new();

    for packet in rx {
        // Older hosts number the only one as well.
        let number = if watch.sounds.lock().unwrap().is_empty() { 0 } else { packet.sound };
        let now = now_us();
        // Sounds that are not transmitted any more.
        players.retain(|n, p| *n == number || now < p.used + UNUSED_US);
        let player = match players.entry(number) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let Ok(player) = Player::new(now) else { return };
                e.insert(player)
            }
        };
        player.used = now;
        let Player { decoder, ring, broken, output, retry_at, .. } = player;
        if broken.load(Relaxed) && now_us() >= *retry_at {
            drop(output.take());
            *retry_at = now_us() + 1_000_000;
            broken.store(false, Relaxed);
            match open_output(number, ring, watch, clock, broken) {
                Ok(s) => *output = Some((s, Playing::new())),
                Err(e) => {
                    eprintln!("Audioausgabe: {e:#}");
                    broken.store(true, Relaxed);
                }
            }
        }
        if let Ok(n) = decoder.decode_float(&packet.data, &mut pcm, false) {
            let peak = pcm[..n * 2].iter().fold(f32::from_bits(watch.peak.load(Relaxed)), |m, s| m.max(s.abs()));
            watch.peak.store(peak.to_bits(), Relaxed);
            #[cfg(test)]
            {
                let loudest = pcm[..n * 2].iter().fold(0f32, |m, s| m.max(s.abs()));
                let mut peaks = watch.peaks.lock().unwrap();
                let peak = peaks.entry(number).or_default();
                *peak = peak.max(loudest);
            }
            ring.lock().unwrap().push(packet.pts_us, &pcm[..n * 2]);
        }
    }
}

/// How many streams we play the sound of.
static PLAYING: AtomicU32 = AtomicU32::new(0);

/// Exists as long as the sound of a stream is played.
pub struct Playing;

impl Playing {
    pub fn new() -> Self {
        PLAYING.fetch_add(1, Relaxed);
        Self
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        PLAYING.fetch_sub(1, Relaxed);
    }
}

/// Whether we play the sound of a stream. On Linux nobody has to know, because
/// every application is recorded by itself there.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_playing() -> bool {
    PLAYING.load(Relaxed) > 0
}

fn open_output(
    number: u8,
    ring: &Arc<Mutex<AudioRing>>,
    watch: &Arc<Watch>,
    clock: &Arc<PlayClock>,
    broken: &Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let device = cpal::default_host().default_output_device().context("kein Ausgabegerät")?;
    let config = device.default_output_config()?.config();
    let (channels, rate) = (config.channels as usize, config.sample_rate);
    let (ring, watch, clock, broken) = (ring.clone(), watch.clone(), clock.clone(), broken.clone());
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let t = info.timestamp();
            let latency = t.playback.duration_since(t.callback);
            let local = now_us() + latency.as_micros() as u64;
            ring.lock().unwrap().fill(out, channels, rate, local, &clock, watch.volume_of(number));
        },
        move |e| {
            eprintln!("Audioausgabe: {e}");
            if !matches!(e.kind(), cpal::ErrorKind::Xrun) {
                broken.store(true, Relaxed);
            }
        },
        None,
    )?;
    stream.play()?;
    Ok(stream)
}
