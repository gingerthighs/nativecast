//! Screen capture through the desktop portal, encoded with GStreamer.
//!
//! The first pipeline that delivers a picture wins: VA-API (AMD, Intel),
//! NVENC (NVIDIA), then software encoders. With VA-API and NVENC the frames
//! are imported as DMA-BUFs and never touch system memory.

use super::{Target, has_elements, names, pipeline_error, set_property};
use crate::{
    audio_select::{PictureSound, Program},
    media::VideoPacket,
    platform::{Limit, Source, SourceId, VideoConfig, VideoCtl, VideoSink},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ashpd::{
    desktop::{
        PersistMode, Session,
        screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream},
    },
    zbus,
};
use bytes::Bytes;
use gstreamer::{self as gst, prelude::*};
use gstreamer_app::{self as gst_app, gst_base, gst_base::prelude::*};
use gstreamer_video as gst_video;
use std::{
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, time::timeout};

pub enum Capture {
    /// The session ends with the last one of its pictures.
    Portal {
        portal: Arc<Portal>,
        node: u32,
        target: Target,
        name: Option<String>,
        sound: PictureSound,
        restore_token: Option<String>,
    },
    TestPattern(u32),
}

impl Capture {
    /// Lets the next start use the same source without asking. Works once.
    pub fn restore_token(&self) -> Option<&str> {
        match self {
            Self::Portal { restore_token, .. } => restore_token.as_deref(),
            Self::TestPattern(_) => None,
        }
    }

    pub fn target(&self) -> Target {
        match self {
            Self::Portal { target, .. } => *target,
            Self::TestPattern(_) => Target { position: Some((0, 0)), window: false },
        }
    }

    pub fn sound(&self) -> PictureSound {
        match self {
            Self::Portal { sound, .. } => sound.clone(),
            Self::TestPattern(_) => PictureSound::System,
        }
    }

    /// What viewers read.
    pub fn name(&self) -> Option<String> {
        match self {
            Self::Portal { name, .. } => name.clone(),
            Self::TestPattern(_) => None,
        }
    }
}

const MAX_CLOSING: u32 = 100;
/// Every session that is being closed holds one permit.
static CLOSING: Semaphore = Semaphore::const_new(MAX_CLOSING as usize);

/// One session with the portal on a D-Bus connection of its own. Leaving the
/// bus makes the portal drop everything that belongs to it, also an open picker.
pub struct Portal {
    connection: zbus::Connection,
    proxy: Screencast,
    session: Arc<Session<Screencast>>,
    rt: tokio::runtime::Handle,
}

impl Portal {
    async fn open() -> Result<Self> {
        // Sessions that are being closed have to be gone, or their picker may
        // block the new one. One that is still in use does not matter.
        let closed = CLOSING.acquire_many(MAX_CLOSING);
        let _ = timed("previous session", timeout(Duration::from_secs(2), closed)).await;
        let connection = timed("connect", zbus::Connection::session()).await.context("D-Bus nicht erreichbar")?;
        let proxy = timed("proxy", Screencast::with_connection(connection.clone()))
            .await
            .context("Desktop-Portal nicht erreichbar (xdg-desktop-portal nötig)")?;
        let session = timed("create_session", proxy.create_session(Default::default())).await?;
        Ok(Self { connection, proxy, session: Arc::new(session), rt: tokio::runtime::Handle::current() })
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        let (connection, session) = (self.connection.clone(), self.session.clone());
        let closing = CLOSING.try_acquire().ok();
        self.rt.spawn(async move {
            // Also removes the desktop's "screen is being shared" indicator.
            let _ = timeout(Duration::from_secs(1), timed("close", session.close())).await;
            let _ = timeout(Duration::from_secs(1), connection.close()).await;
            drop(closing);
        });
    }
}

/// Reports how long a step took if NATIVECAST_DEBUG is set.
async fn timed<T>(step: &str, future: impl Future<Output = T>) -> T {
    if std::env::var_os("NATIVECAST_DEBUG").is_none() {
        return future.await;
    }
    eprintln!("Portal: {step} …");
    let start = Instant::now();
    let result = future.await;
    eprintln!("Portal: {step} {} ms", start.elapsed().as_millis());
    result
}

pub fn list_sources() -> Vec<Source> {
    vec![Source { id: SourceId::Portal, label: "Auswahl im Systemdialog".into(), key: String::new() }]
}

/// Shows the desktop's own picker and waits for the user's choice, which can be
/// more than one picture. Dropping the future closes the picker.
///
/// With `remember` the choice can be repeated later through its restore token,
/// and a token from last time skips the picker if the source still exists.
pub async fn open_source(id: SourceId, remember: Option<&str>) -> Result<Vec<Capture>> {
    gst::init()?;
    if let SourceId::TestPattern(height) = id {
        return Ok(vec![Capture::TestPattern(height)]);
    }
    let portal = Arc::new(Portal::open().await?);
    let persist = if remember.is_some() { PersistMode::ExplicitlyRevoked } else { PersistMode::DoNot };
    let options = SelectSourcesOptions::default()
        .set_cursor_mode(CursorMode::EMBEDDED)
        .set_sources(SourceType::MONITOR | SourceType::WINDOW)
        .set_multiple(true)
        .set_persist_mode(persist)
        .set_restore_token(remember.filter(|t| !t.is_empty()));
    timed("select_sources", portal.proxy.select_sources(&portal.session, options)).await?;
    let streams = timed("start", portal.proxy.start(&portal.session, super::parent_window(), Default::default()))
        .await?
        .response()
        .map_err(|_| anyhow!("Auswahl abgebrochen"))?;
    ensure!(!streams.streams().is_empty(), "Keine Quelle ausgewählt");
    let names = timed("names", names_of(streams.streams())).await;
    let capture = |(stream, (name, program)): (&Stream, (Option<String>, Option<Program>))| Capture::Portal {
        portal: portal.clone(),
        node: stream.pipe_wire_node_id(),
        target: Target { position: stream.position(), window: stream.source_type() == Some(SourceType::WINDOW) },
        name,
        // Never more than somebody meant to share.
        sound: match stream.source_type() {
            Some(SourceType::MONITOR) => PictureSound::System,
            _ => PictureSound::Program(program),
        },
        restore_token: streams.restore_token().map(str::to_owned),
    };
    Ok(streams.streams().iter().zip(names).map(capture).collect())
}

/// Sharing works without them, so nothing here may stop it.
async fn names_of(streams: &[Stream]) -> Vec<(Option<String>, Option<Program>)> {
    let hint = |stream: &Stream| names::Hint {
        node: stream.pipe_wire_node_id(),
        window: stream.source_type().map(|t| t == SourceType::WINDOW),
        position: stream.position(),
        mapping_id: stream.mapping_id().map(str::to_owned),
    };
    let hints: Vec<_> = streams.iter().map(hint).collect();
    let find = tokio::task::spawn_blocking(move || names::find(&hints));
    match timeout(Duration::from_secs(1), find).await {
        Ok(Ok(names)) => names,
        _ => vec![(None, None); streams.len()],
    }
}

struct Candidate {
    encoder: &'static str,
    needs: &'static [&'static str],
    /// Elements between source and encoder.
    convert: &'static str,
    /// Bitrate property counts bits instead of kilobits.
    bits: bool,
    settings: &'static [(&'static str, &'static str)],
}

/// BT.709 matrix and range, but the sRGB curve (7) that the picture already has.
/// With plain "bt709" the driver converts the curve and brightens dark scenes.
const VA: &str = "vapostproc ! capsfilter name=size caps=video/x-raw(memory:VAMemory),format=NV12,colorimetry=2:3:7:1";
const VA_SETTINGS: &[(&str, &str)] =
    &[("rate-control", "vbr"), ("b-frames", "0"), ("ref-frames", "1"), ("target-usage", "4")];
const NV_SETTINGS: &[(&str, &str)] = &[
    ("rc-mode", "vbr"),
    ("bframes", "0"),
    ("b-frames", "0"),
    ("zerolatency", "true"),
    ("preset", "p4"),
    ("tune", "low-latency"),
];

const CANDIDATES: &[Candidate] = &[
    Candidate { encoder: "vah264enc", needs: &["vapostproc"], convert: VA, bits: false, settings: VA_SETTINGS },
    Candidate { encoder: "vah264lpenc", needs: &["vapostproc"], convert: VA, bits: false, settings: VA_SETTINGS },
    Candidate {
        encoder: "nvh264enc",
        needs: &["glupload", "glcolorconvert", "glcolorscale"],
        convert: "glupload ! glcolorconvert ! glcolorscale name=scale \
                  ! capsfilter name=size caps=video/x-raw(memory:GLMemory),format=RGBA ! glcolorconvert \
                  ! video/x-raw(memory:GLMemory),format=NV12,colorimetry=bt709",
        bits: false,
        settings: NV_SETTINGS,
    },
    Candidate {
        encoder: "nvh264enc",
        needs: &["videoconvert", "videoscale"],
        convert: "videoscale n-threads=2 add-borders=false ! videoconvert n-threads=2 \
                  ! capsfilter name=size caps=video/x-raw,format=NV12,colorimetry=bt709",
        bits: false,
        settings: NV_SETTINGS,
    },
    Candidate {
        encoder: "x264enc",
        needs: &["videoconvert", "videoscale"],
        convert: "videoscale n-threads=2 add-borders=false ! videoconvert n-threads=2 \
                  ! capsfilter name=size caps=video/x-raw,format=NV12,colorimetry=bt709",
        bits: false,
        settings: &[("tune", "zerolatency"), ("speed-preset", "veryfast"), ("bframes", "0")],
    },
    Candidate {
        encoder: "openh264enc",
        needs: &["videoconvert", "videoscale"],
        convert: "videoscale n-threads=2 add-borders=false ! videoconvert n-threads=2 \
                  ! capsfilter name=size caps=video/x-raw,format=I420,colorimetry=bt709",
        bits: true,
        settings: &[("complexity", "low"), ("rate-control", "bitrate")],
    },
];

/// Captures and encodes until stopped. Blocks the calling thread.
pub fn run_video(capture: &Capture, cfg: &VideoConfig, ctl: &VideoCtl, sink: Arc<dyn VideoSink>) -> Result<()> {
    let mut last_error = anyhow!("Kein H.264-Encoder installiert (gst-plugins-bad oder gst-plugins-ugly)");
    for candidate in CANDIDATES {
        if ctl.stop.load(Relaxed) {
            return Ok(());
        }
        if !has_elements(&[candidate.encoder]) || !has_elements(candidate.needs) {
            continue;
        }
        match Running::start(capture, candidate, cfg, ctl, sink.clone()) {
            Ok(running) => return running.run(ctl),
            Err(e) => {
                eprintln!("{}: {e:#}", candidate.encoder);
                last_error = e.context(candidate.encoder);
            }
        }
    }
    Err(last_error)
}

struct Running {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    output: gst_app::AppSink,
    limit: Arc<Mutex<Limit>>,
    bits: bool,
    /// The portal connection has to outlive the pipeline.
    _remote: Option<OwnedFd>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Running {
    fn start(
        capture: &Capture,
        candidate: &Candidate,
        cfg: &VideoConfig,
        ctl: &VideoCtl,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Self> {
        let (source, remote) = match capture {
            Capture::Portal { portal, node, .. } => {
                let remote = portal.proxy.open_pipe_wire_remote(&portal.session, Default::default());
                let fd = portal.rt.block_on(remote)?;
                let source = format!(
                    "pipewiresrc name=src fd={} path={node} do-timestamp=true keepalive-time=500",
                    fd.as_raw_fd()
                );
                (source, Some(fd))
            }
            Capture::TestPattern(height) => {
                let width = height * 16 / 9;
                let caps = format!("video/x-raw,format=BGRx,width={width},height={height},framerate={}/1", cfg.fps);
                (format!("videotestsrc name=src is-live=true pattern=smpte ! {caps}"), None)
            }
        };
        let description = format!(
            "{source} ! queue name=q max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream \
             ! {} ! {} name=enc ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=byte-stream,alignment=au \
             ! appsink name=out sync=false max-buffers=8",
            candidate.convert, candidate.encoder
        );
        let pipeline = gst::parse::launch(&description)
            .context("Pipeline nicht baubar")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("Pipeline nicht baubar"))?;
        // Timestamps in the domain of clock::now_us(), shared with audio.
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        let encoder = pipeline.by_name("enc").context("Encoder fehlt")?;
        for (name, value) in candidate.settings {
            set_property(&encoder, name, value);
        }
        let gop = (cfg.fps * 10).to_string();
        for name in ["key-int-max", "gop-size"] {
            set_property(&encoder, name, &gop);
        }

        let queue = pipeline.by_name("q").context("Queue fehlt")?;
        pace(&queue.static_pad("sink").context("Queue fehlt")?, cfg.fps);
        let limit = Arc::new(Mutex::new(*ctl.limit.lock().unwrap()));
        let filter = pipeline.by_name("size").context("Skalierung fehlt")?;
        let scale = pipeline.by_name("scale").and_downcast::<gst_base::BaseTransform>();
        limit_size(&queue.static_pad("src").context("Queue fehlt")?, filter, scale, limit.clone());

        let output =
            pipeline.by_name("out").and_then(|e| e.downcast::<gst_app::AppSink>().ok()).context("Ausgabe fehlt")?;
        let delivered = Arc::new(AtomicBool::new(false));
        output.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample({
                    let delivered = delivered.clone();
                    let name = candidate.encoder;
                    let weak = pipeline.downgrade();
                    let mut size = None;
                    move |out| {
                        let sample = out.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let pipeline = weak.upgrade().ok_or(gst::FlowError::Eos)?;
                        let now = sample.caps().and_then(|c| size_of_picture(c.structure(0)?));
                        if !delivered.swap(true, Relaxed) || size != now {
                            size = now;
                            let (w, h) = now.unwrap_or_default();
                            sink.started(w, h, name);
                        }
                        if let Some(packet) = to_packet(&sample, &pipeline) {
                            sink.packet(packet);
                        }
                        Ok(gst::FlowSuccess::Ok)
                    }
                })
                .build(),
        );

        let running = Self { pipeline, encoder, output, limit, bits: candidate.bits, _remote: remote };
        running.set_bitrate(ctl.bitrate.load(Relaxed));
        running.pipeline.set_state(gst::State::Playing).context("Pipeline startet nicht")?;
        let start = Instant::now();
        while !delivered.load(Relaxed) && !ctl.stop.load(Relaxed) {
            if let Some(e) = pipeline_error(&running.pipeline) {
                bail!(e);
            }
            if start.elapsed() > Duration::from_secs(6) {
                bail!("liefert kein Bild");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(running)
    }

    fn run(&self, ctl: &VideoCtl) -> Result<()> {
        let mut bitrate = ctl.bitrate.load(Relaxed);
        while !ctl.stop.load(Relaxed) {
            if let Some(e) = pipeline_error(&self.pipeline) {
                bail!(e);
            }
            if ctl.want_key.swap(false, Relaxed) {
                let event = gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
                self.output.send_event(event);
            }
            *self.limit.lock().unwrap() = *ctl.limit.lock().unwrap();
            let wanted = ctl.bitrate.load(Relaxed);
            if wanted != bitrate {
                bitrate = wanted;
                self.set_bitrate(bitrate);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn set_bitrate(&self, bps: u32) {
        let value = if self.bits { bps } else { bps / 1000 };
        set_property(&self.encoder, "bitrate", &value.to_string());
        set_property(&self.encoder, "max-bitrate", &(value / 2 * 3).to_string());
    }
}

/// Scales pictures down that are larger than allowed. `pad` hands them to the
/// scaler, and `filter` holds the caps that it has to deliver.
///
/// Everything happens between two pictures. From another thread it could hit
/// one that is on its way, which ends the stream.
fn limit_size(pad: &gst::Pad, filter: gst::Element, scale: Option<gst_base::BaseTransform>, limit: Arc<Mutex<Limit>>) {
    let any_size = filter.property::<gst::Caps>("caps");
    let changing = Arc::new(AtomicBool::new(false));
    // The filter also asks the source for another format. Screen captures then
    // connect again and stand still for seconds, although nothing changes there.
    pad.add_probe(gst::PadProbeType::EVENT_UPSTREAM, {
        let changing = changing.clone();
        move |_, info| match info.event() {
            Some(e) if e.type_() == gst::EventType::Reconfigure && changing.load(Relaxed) => gst::PadProbeReturn::Drop,
            _ => gst::PadProbeReturn::Ok,
        }
    });
    let state = Mutex::new((None, None));
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER, move |_, info| {
        let mut state = state.lock().unwrap();
        let (source, current) = &mut *state;
        // The source may be a window that changes its size.
        if let Some(event) = info.event()
            && let gst::EventView::Caps(c) = event.view()
        {
            *source = c.caps().structure(0).and_then(size_of_picture);
        }
        let limit = *limit.lock().unwrap();
        let wanted = source.and_then(|(w, h)| limit.shrink(w, h));
        if wanted != *current {
            *current = wanted;
            let mut caps = any_size.clone();
            if let Some((w, h)) = wanted {
                let caps = caps.make_mut();
                caps.set("width", w as i32);
                caps.set("height", h as i32);
                // Rounding must not turn into black borders or odd pixels.
                caps.set("pixel-aspect-ratio", gst::Fraction::new(1, 1));
            }
            // While glcolorscale has nothing to do, it refuses every other size.
            if let Some(scale) = &scale {
                scale.set_passthrough(false);
            }
            changing.store(true, Relaxed);
            filter.set_property("caps", &caps);
            changing.store(false, Relaxed);
        }
        gst::PadProbeReturn::Ok
    });
}

/// Limits the frame rate and announces it to the encoder.
///
/// Compositors deliver frames on change with an unspecified rate, which would
/// make encoders assume 30 fps and miss their bitrate.
fn pace(pad: &gst::Pad, fps: u32) {
    let interval = 1_000_000_000 / fps as u64;
    let next_due = Mutex::new(0u64);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(pts) = info.buffer().and_then(|b| b.pts()).map(|t| t.nseconds()) else {
            return gst::PadProbeReturn::Ok;
        };
        let mut due = next_due.lock().unwrap();
        if pts + interval * 2 / 5 < *due {
            return gst::PadProbeReturn::Drop;
        }
        *due = (*due + interval).max(pts.saturating_sub(interval / 2));
        gst::PadProbeReturn::Ok
    });
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let replacement = info.event().and_then(|event| match event.view() {
            gst::EventView::Caps(c) => {
                let mut caps = c.caps_owned();
                let unknown = caps
                    .structure(0)
                    .and_then(|s| s.get::<gst::Fraction>("framerate").ok())
                    .is_none_or(|f| f.numer() == 0);
                unknown.then(|| {
                    caps.make_mut().set("framerate", gst::Fraction::new(fps as i32, 1));
                    gst::event::Caps::new(&caps)
                })
            }
            _ => None,
        });
        if let Some(event) = replacement {
            info.data = Some(gst::PadProbeData::Event(event));
        }
        gst::PadProbeReturn::Ok
    });
}

fn size_of_picture(s: &gst::StructureRef) -> Option<(u32, u32)> {
    Some((s.get::<i32>("width").ok()? as u32, s.get::<i32>("height").ok()? as u32))
}

fn to_packet(sample: &gst::Sample, pipeline: &gst::Pipeline) -> Option<VideoPacket> {
    let buffer = sample.buffer()?;
    let running = sample.segment()?.downcast_ref::<gst::ClockTime>()?.to_running_time(buffer.pts()?)?;
    Some(VideoPacket {
        pts_us: (pipeline.base_time()? + running).useconds(),
        key: !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT),
        data: Bytes::copy_from_slice(&buffer.map_readable().ok()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn open(rt: &tokio::runtime::Runtime, remember: Option<&str>) -> Capture {
        rt.block_on(async { timeout(Duration::from_secs(5), open_source(SourceId::Portal, remember)).await })
            .expect("the picker must open every time")
            .unwrap()
            .remove(0)
    }

    #[derive(Default)]
    struct Log {
        /// The current width, and when the last picture came.
        now: Mutex<Option<(u32, Instant)>>,
        count: AtomicU32,
        longest: Mutex<Duration>,
    }

    impl VideoSink for Log {
        fn started(&self, width: u32, _: u32, encoder: &str) {
            println!("{width} {encoder}");
            let mut now = self.now.lock().unwrap();
            let last = now.map_or(Instant::now(), |(_, t)| t);
            *now = Some((width, last));
        }
        fn packet(&self, _: VideoPacket) {
            self.count.fetch_add(1, Relaxed);
            if let Some((_, last)) = &mut *self.now.lock().unwrap() {
                let mut longest = self.longest.lock().unwrap();
                *longest = longest.max(last.elapsed());
                *last = Instant::now();
            }
        }
    }

    /// Run by ci/portal-linux.sh, which provides two PipeWire sources.
    #[test]
    #[ignore = "needs the mock portal and PipeWire"]
    fn one_session_has_two_pictures() {
        let rt = crate::runtime();
        let captures = rt.block_on(open_source(SourceId::Portal, None)).unwrap();
        let names: Vec<_> = captures.iter().map(Capture::name).collect();
        assert_eq!(names, ["test.first", "test.second"].map(|n| Some(n.to_owned())));
        // The mock knows two windows, one for each source, and which processes own them.
        let program = |name: &str, processes, others| {
            PictureSound::Program(Some(Program { names: vec![name.into()], processes, others }))
        };
        let sounds: Vec<_> = captures.iter().map(Capture::sound).collect();
        assert_eq!(
            sounds,
            [program("test.first", vec![1001], vec![1002]), program("test.second", vec![1002], vec![1001])]
        );
        let logs = [0, 1].map(|_| Arc::new(Log::default()));
        let ctls = [0, 1].map(|_| VideoCtl::default());
        std::thread::scope(|s| {
            for ((capture, log), ctl) in captures.iter().zip(&logs).zip(&ctls) {
                ctl.bitrate.store(3_000_000, Relaxed);
                s.spawn(|| super::super::run_video(capture, &VideoConfig { fps: 20 }, ctl, log.clone()));
            }
            let start = Instant::now();
            while logs.iter().any(|l| l.count.load(Relaxed) < 60) && start.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(100));
            }
            ctls.iter().for_each(|c| c.stop.store(true, Relaxed));
        });
        assert!(logs.iter().all(|l| l.count.load(Relaxed) >= 60));
        assert_eq!(logs.map(|l| l.now.lock().unwrap().map(|(width, _)| width)), [Some(1280), Some(640)]);
    }

    /// Run by ci/portal-linux.sh, which provides a PipeWire source.
    #[test]
    #[ignore = "needs the mock portal and PipeWire"]
    fn size_changes_without_a_pause() {
        let rt = crate::runtime();
        let capture = open(&rt, None);
        let (log, ctl) = (Arc::new(Log::default()), VideoCtl::default());
        ctl.bitrate.store(3_000_000, Relaxed);
        std::thread::scope(|s| {
            let video = s.spawn(|| super::super::run_video(&capture, &VideoConfig { fps: 20 }, &ctl, log.clone()));
            for (height, width) in [(0, 1280), (480, 854), (360, 640), (0, 1280), (360, 640), (1080, 1280)] {
                *ctl.limit.lock().unwrap() = Limit::from_height(height);
                std::thread::sleep(Duration::from_millis(if height == 0 { 3000 } else { 1500 }));
                let now = log.now.lock().unwrap().map(|(w, _)| w);
                if now != Some(width) {
                    ctl.stop.store(true, Relaxed);
                    panic!("{width} expected, not {now:?}: {:?}", video.join());
                }
            }
            ctl.stop.store(true, Relaxed);
            video.join().unwrap().unwrap();
        });
        let longest = *log.longest.lock().unwrap();
        println!("longest pause: {longest:?}");
        assert!(longest < Duration::from_millis(700));
    }

    /// Run by ci/portal-linux.sh, which provides ci/mock-portal.py.
    #[test]
    #[ignore = "needs the mock portal"]
    fn picker_opens_again_after_a_stream_has_ended() {
        let rt = crate::runtime();
        for _ in 0..5 {
            super::super::keep_awake(rt.handle(), true);
            drop(open(&rt, None));
            super::super::keep_awake(rt.handle(), false);
        }

        // Stopped while the picker is open.
        let hold = std::env::var_os("MOCK_PORTAL_HOLD").unwrap();
        std::fs::write(&hold, "").unwrap();
        let pending = async { timeout(Duration::from_millis(700), open_source(SourceId::Portal, None)).await };
        assert!(rt.block_on(pending).is_err());
        std::fs::remove_file(&hold).unwrap();
        let start = Instant::now();
        drop(open(&rt, None));
        assert!(start.elapsed() < Duration::from_millis(1500));

        // Another picture is chosen while the current one is still shown.
        let current = open(&rt, None);
        let start = Instant::now();
        let next = open(&rt, None);
        assert!(start.elapsed() < Duration::from_millis(1500));
        drop((current, next));

        // The picker never answers here, so only the token can succeed.
        let token = open(&rt, Some("")).restore_token().unwrap().to_owned();
        std::fs::write(&hold, "").unwrap();
        let next = open(&rt, Some(&token)).restore_token().unwrap().to_owned();
        assert_ne!(token, next);
        std::fs::remove_file(&hold).unwrap();
        assert!(open(&rt, None).restore_token().is_none());
    }
}
