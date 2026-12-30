//! Audio capture through WASAPI process loopback (Windows 10 2004+).
//!
//! Unlike plain loopback this can leave out one process tree, which keeps
//! Discord voices out of the stream, or record a single application. Other
//! selections are mixed from one recording per application.

use super::{
    init_thread,
    volume_probe::{self, Recorded},
};
use crate::{
    audio_mix::{Mixer, Part, Process, Processes, plan},
    audio_select::{self, AudioSelection, Mode, is_chat},
    clock::now_us,
    watch,
};
use anyhow::{Context, Result, anyhow};
use std::{
    collections::{HashMap, VecDeque, hash_map::Entry},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, FILETIME},
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::{
            Com::{BLOB, CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, StructuredStorage::*},
            Diagnostics::ToolHelp::*,
            Threading::{
                CreateEventW, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
            },
            Variant::VT_BLOB,
        },
    },
    core::{GUID, Interface, Ref, implement},
};

pub const RATE: u32 = 48_000;

pub const FORMAT: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: 3, // IEEE float
    nChannels: 2,
    nSamplesPerSec: RATE,
    nAvgBytesPerSec: RATE * 8,
    nBlockAlign: 8,
    wBitsPerSample: 32,
    cbSize: 0,
};

/// Eight channels: front, centre, bass, back and side. Asked for stereo, Windows
/// turns everything on a surround device down to 21 %, so that all channels at
/// full scale would still fit. In this format nothing gets lost, and stereo
/// devices only fill the first two channels.
const SURROUND: WAVEFORMATEXTENSIBLE = WAVEFORMATEXTENSIBLE {
    Format: WAVEFORMATEX {
        wFormatTag: 0xfffe, // see SubFormat
        nChannels: 8,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 32,
        nBlockAlign: 32,
        wBitsPerSample: 32,
        cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
    },
    Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
    dwChannelMask: 0x63f,
    SubFormat: GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71), // IEEE float
};

fn processes() -> Processes {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return map };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]);
            let name = name.strip_suffix(".exe").unwrap_or(&name).to_owned();
            map.insert(e.th32ProcessID, Process { parent: e.th32ParentProcessID, name });
            more = Process32NextW(snapshot, &mut e).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    map
}

pub fn process_name(pid: u32) -> Option<String> {
    Some(processes().remove(&pid)?.name)
}

/// When a process was started, in a unit that only serves to compare them.
fn started(pid: u32) -> Option<u64> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
        let result = GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        result.ok()?;
        Some((start.dwHighDateTime as u64) << 32 | start.dwLowDateTime as u64)
    }
}

/// Whoever started a process may be gone, and its number may belong to another one
/// by now. Forgets such parents of these processes and of what they descend from.
fn forget_wrong_parents(map: &mut Processes, pids: &[u32]) {
    for &pid in pids {
        let mut pid = pid;
        for _ in 0..32 {
            let Some(process) = map.get_mut(&pid) else { break };
            if started(process.parent).zip(started(pid)).is_some_and(|(parent, child)| parent > child) {
                process.parent = 0;
            }
            pid = process.parent;
        }
    }
}

/// Processes that own an audio session on any output device.
fn sessions() -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..outputs.GetCount()? {
            // One broken device must not hide the others.
            let _ = (|| {
                let manager: IAudioSessionManager2 = outputs.Item(i)?.Activate(CLSCTX_ALL, None)?;
                let sessions = manager.GetSessionEnumerator()?;
                for i in 0..sessions.GetCount()? {
                    let session: IAudioSessionControl2 = sessions.GetSession(i)?.cast()?;
                    pids.push(session.GetProcessId().unwrap_or(0));
                }
                anyhow::Ok(())
            })();
        }
    }
    pids.retain(|&p| p != 0 && p != std::process::id());
    Ok(pids)
}

/// Applications that currently own an audio session.
pub fn list_audio_sources() -> Vec<String> {
    let pids = init_thread().and_then(|_| sessions()).unwrap_or_else(|e| {
        eprintln!("Audio-Apps: {e:#}");
        Vec::new()
    });
    let map = processes();
    audio_select::menu(pids.iter().filter_map(|p| Some((map.get(p)?.name.clone(), is_chat(&map.get(p)?.name)))))
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn activate(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    let blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: &mut params as *mut _ as *mut u8 };
    // The blob points at the stack, so this must never be cleared or dropped.
    let variant = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 { blob },
                ..Default::default()
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(tx).into();
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )?;
        rx.recv_timeout(Duration::from_secs(5)).context("Audioaufnahme antwortet nicht")?;
        let (mut hr, mut client) = (Default::default(), None);
        op.GetActivateResult(&mut hr, &mut client)?;
        hr.ok().context("Audioaufnahme abgelehnt (Windows 10 2004 oder neuer nötig)")?;
        Ok(client.context("Audioaufnahme leer")?.cast()?)
    }
}

/// Sound that would come out this far above full scale was never turned down.
const IMPOSSIBLE_PEAK: f32 = 3.0;

/// Largest amplification, reached when Windows is turned down to -60 dB.
const MAX_GAIN: f32 = 1000.0;

/// Learned by one recording and used by all, so that several applications keep
/// their loudness relative to each other.
static FULL_VOLUME: AtomicBool = AtomicBool::new(false);

/// The default output device and its volume control.
pub struct Output {
    pub device: IMMDevice,
    pub id: String,
    control: IAudioEndpointVolume,
    /// A guess until it has been measured.
    expected: Recorded,
}

impl Output {
    pub fn current() -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let id = device.GetId()?;
            let name = id.to_string();
            CoTaskMemFree(Some(id.0 as *const _));
            let control: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let hardware = control.QueryHardwareSupport().unwrap_or(0) & ENDPOINT_HARDWARE_SUPPORT_VOLUME != 0;
            let expected = if hardware { Recorded::BeforeVolume } else { Recorded::AfterVolume };
            Ok(Self { device, id: name?, control, expected })
        }
    }

    /// 1 is full volume.
    pub fn volume(&self) -> Option<f32> {
        unsafe { self.control.GetMasterVolumeLevel() }.ok().map(|db| 10f32.powf(db / 20.0))
    }

    pub fn is_muted(&self) -> bool {
        unsafe { self.control.GetMute() }.is_ok_and(|m| m.as_bool())
    }
}

/// Takes the Windows master volume back out of the captured sound. Otherwise
/// viewers would hear less whenever the host turns down their own speakers.
/// Not every device needs that, see `volume_probe`, and `Gain` checks the result.
pub struct MasterVolume {
    output: Option<Output>,
    gain: Gain,
}

impl MasterVolume {
    fn new() -> Self {
        Self { output: Output::current().ok(), gain: Gain::default() }
    }

    /// Follows a change of the default output device.
    fn refresh(&mut self) {
        self.output = Output::current().ok();
    }

    /// Gain that brings the sound back to its full volume.
    fn wanted(&self) -> Option<f32> {
        let output = self.output.as_ref()?;
        let volume = output.volume()?;
        let recorded = volume_probe::recorded(&output.id, volume).unwrap_or(output.expected);
        (recorded == Recorded::AfterVolume).then(|| (1.0 / volume).clamp(0.0, MAX_GAIN))
    }

    fn undo<'a>(&'a mut self, samples: &[f32]) -> &'a [f32] {
        let wanted = self.wanted().unwrap_or(1.0);
        self.gain.unneeded |= FULL_VOLUME.load(Relaxed);
        self.gain.apply(wanted, samples);
        FULL_VOLUME.fetch_or(self.gain.unneeded, Relaxed);
        &self.gain.out
    }
}

#[derive(Default)]
struct Gain {
    recent: VecDeque<f32>,
    current: Option<f32>,
    /// This device is captured at full volume already.
    unneeded: bool,
    out: Vec<f32>,
}

impl Gain {
    /// Amplifies one packet (10 ms). A higher gain is used only once it has been
    /// wanted for a few packets, because the sound follows the volume with a
    /// delay and would be far too loud until then.
    fn apply(&mut self, wanted: f32, samples: &[f32]) -> &[f32] {
        self.recent.push_back(wanted);
        if self.recent.len() > 8 {
            self.recent.pop_front();
        }
        let steady = self.recent.len() == 8 && self.recent.iter().all(|&g| g == wanted);
        let peak = samples.iter().fold(0f32, |peak, s| peak.max(s.abs()));
        self.unneeded |= steady && peak * wanted > IMPOSSIBLE_PEAK;
        let target = if self.unneeded { 1.0 } else { self.recent.iter().copied().fold(wanted, f32::min) };
        let start = self.current.replace(target).unwrap_or(target);
        let step = (target - start) / samples.len().max(1) as f32;
        self.out.clear();
        self.out.extend(samples.iter().enumerate().map(|(i, s)| (s * (start + step * i as f32)).clamp(-1.0, 1.0)));
        &self.out
    }
}

/// Turns eight channels into stereo. Only if they add up to more than full scale
/// it gets quieter, and slowly returns to full volume afterwards.
struct Downmix {
    limit: f32,
    out: Vec<f32>,
}

impl Downmix {
    fn new() -> Self {
        Self { limit: 1.0, out: Vec::new() }
    }

    fn stereo(&mut self, samples: &[f32]) -> &[f32] {
        // The bass channel is left out, as usual: small speakers would only distort.
        let mix = |front: f32, others: [f32; 3]| front + others.iter().sum::<f32>() * std::f32::consts::FRAC_1_SQRT_2;
        let frames = samples.as_chunks::<8>().0;
        self.out.clear();
        self.out.extend(frames.iter().flat_map(|&[l, r, centre, _, back_l, back_r, side_l, side_r]| {
            [mix(l, [centre, back_l, side_l]), mix(r, [centre, back_r, side_r])]
        }));
        let peak = self.out.iter().fold(1f32, |peak, s| peak.max(s.abs()));
        let limit = (1.0 / peak).min(self.limit * 1.01);
        let start = std::mem::replace(&mut self.limit, limit);
        let step = (limit - start) / self.out.len().max(1) as f32;
        for (i, s) in self.out.iter_mut().enumerate() {
            *s = (*s * (start + step * i as f32)).clamp(-1.0, 1.0);
        }
        &self.out
    }
}

/// Captures 48 kHz stereo until stopped. Blocks the calling thread.
pub fn run_audio(selection: &AudioSelection, stop: &AtomicBool, sink: &mut dyn FnMut(&[f32], u64)) -> Result<()> {
    if selection.mode == Mode::Off {
        return Ok(());
    }
    init_thread()?;
    FULL_VOLUME.store(false, Relaxed);
    let current = || {
        let (sessions, mut map) = (sessions().unwrap_or_default(), processes());
        let mut windows = Vec::new();
        if !selection.programs.is_empty() {
            forget_wrong_parents(&mut map, &sessions);
            windows = super::capture::processes_with_windows();
        }
        plan(selection, &map, &sessions, &windows, std::process::id(), watch::is_playing())
    };
    while !stop.load(Relaxed) {
        match current()[..] {
            // Outdated when Discord was started, restarted or closed, for example, or
            // when we start to play a stream ourselves.
            [part @ Part::Rest(_)] => capture(part, stop, sink, || current() != [part])?,
            _ => capture_all(stop, sink, &current)?,
        }
    }
    Ok(())
}

/// One of several recordings, on its own thread.
struct Recording {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Recording {
    fn start(part: Part, packets: mpsc::Sender<(Part, Vec<f32>, u64)>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new().name("audio-app".into()).spawn({
            let stop = stop.clone();
            move || {
                init_thread()?;
                let mut sink = |samples: &[f32], pts| {
                    let _ = packets.send((part, samples.to_vec(), pts));
                };
                capture(part, &stop, &mut sink, || !is_running(part))
            }
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Waits for the end and returns the error it ended with.
    fn finish(mut self) -> Result<()> {
        self.stop.store(true, Relaxed);
        self.thread.take().map_or(Ok(()), |t| t.join().map_err(|_| anyhow!("Audioaufnahme abgestürzt"))?)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Mixes several recordings until a single one is enough that contains the whole system.
fn capture_all(stop: &AtomicBool, sink: &mut dyn FnMut(&[f32], u64), current: &dyn Fn() -> Vec<Part>) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let mut mixer = Mixer::new(now_us());
    let mut recordings: HashMap<Part, Recording> = HashMap::new();
    let mut last_check: Option<Instant> = None;
    while !stop.load(Relaxed) {
        if last_check.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            let wanted = current();
            if let [Part::Rest(_)] = wanted[..] {
                return Ok(());
            }
            last_check = Some(Instant::now());
            let (ended, running): (HashMap<_, _>, HashMap<_, _>) =
                recordings.drain().partition(|(part, r)| r.is_finished() || !wanted.contains(part));
            recordings = running;
            for (part, recording) in ended {
                mixer.remove(part);
                if recording.is_finished()
                    && let Err(e) = recording.finish()
                {
                    // An application may quit while its recording starts.
                    if recordings.is_empty() && is_running(part) {
                        return Err(e);
                    }
                    eprintln!("Ton von {part:?}: {e:#}");
                }
            }
            for part in wanted {
                if let Entry::Vacant(e) = recordings.entry(part) {
                    e.insert(Recording::start(part, tx.clone())?);
                }
            }
        }
        if let Ok((part, samples, pts)) = rx.recv_timeout(Duration::from_millis(5))
            && recordings.contains_key(&part)
        {
            mixer.add(part, pts, &samples);
        }
        if let Some((samples, pts)) = mixer.take(now_us()) {
            sink(&samples, pts);
        }
    }
    Ok(())
}

fn is_running(part: Part) -> bool {
    let (Part::Tree(pid) | Part::Rest(pid)) = part;
    processes().contains_key(&pid)
}

/// Captures at full volume.
fn capture(
    part: Part,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(&[f32], u64),
    outdated: impl Fn() -> bool,
) -> Result<()> {
    let (pid, mode) = match part {
        Part::Tree(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
        Part::Rest(pid) => (pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
    };
    capture_with(Some(MasterVolume::new()), pid, mode, stop, sink, outdated)
}

/// Without a volume the sound is passed on as it was recorded.
pub fn capture_with(
    mut volume: Option<MasterVolume>,
    pid: u32,
    mode: PROCESS_LOOPBACK_MODE,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(&[f32], u64),
    outdated: impl Fn() -> bool,
) -> Result<()> {
    let client = activate(pid, mode)?;
    unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                200_000,
                0,
                &SURROUND.Format,
                None,
            )
            .context("Audioformat abgelehnt")?;
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let result = (|| {
            let (mut silence, mut downmix) = (Vec::new(), Downmix::new());
            let mut last_check = Instant::now();
            while !stop.load(Relaxed) {
                WaitForSingleObject(event, 100);
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0u64);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        silence.resize(frames as usize * 2, 0.0);
                        sink(&silence, qpc / 10);
                    } else {
                        let samples = std::slice::from_raw_parts(data as *const f32, frames as usize * 8);
                        let samples = downmix.stereo(samples);
                        sink(volume.as_mut().map_or(samples, |v| v.undo(samples)), qpc / 10);
                    }
                    capture.ReleaseBuffer(frames)?;
                }
                if last_check.elapsed() > Duration::from_secs(2) {
                    last_check = Instant::now();
                    if let Some(v) = &mut volume {
                        v.refresh();
                    }
                    if outdated() {
                        break;
                    }
                }
            }
            anyhow::Ok(())
        })();
        let _ = client.Stop();
        let _ = CloseHandle(event);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Left channel of two seconds of captured sound.
    fn record(run: impl FnOnce(&AtomicBool, &mut dyn FnMut(&[f32], u64)) -> Result<()>) -> Vec<f32> {
        let stop = AtomicBool::new(false);
        let mut left: Vec<f32> = Vec::new();
        run(&stop, &mut |samples, _| {
            left.extend(samples.iter().step_by(2));
            stop.store(left.len() >= RATE as usize * 3, Relaxed);
        })
        .unwrap();
        // The first second may contain the start-up of the stream.
        left[RATE as usize..][..RATE as usize * 2].to_vec()
    }

    fn tone_level(hz: u32, part: &[f32]) -> f32 {
        let (mut re, mut im) = (0f64, 0f64);
        for (i, &s) in part.iter().enumerate() {
            let phase = std::f64::consts::TAU * hz as f64 * i as f64 / RATE as f64;
            // A Hann window keeps other sounds out of the result.
            let window = 1.0 - (std::f64::consts::TAU * i as f64 / part.len() as f64).cos();
            re += s as f64 * window * phase.cos();
            im += s as f64 * window * phase.sin();
        }
        (2.0 * re.hypot(im) / part.len() as f64) as f32
    }

    const LEVEL: f32 = 0.002;

    /// Plays the tone given in the environment. Started by the tests below.
    #[test]
    #[ignore = "helper"]
    fn tone_player() {
        let Ok(hz) = std::env::var("TONE_HZ").unwrap_or_default().parse::<f32>() else { return };
        let _tone = tone(hz);
        std::thread::sleep(Duration::from_secs(45));
    }

    fn tone(hz: f32) -> cpal::Stream {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let device = cpal::default_host().default_output_device().unwrap();
        // Some devices put a filter over more channels.
        let mut config: cpal::StreamConfig = device.default_output_config().unwrap().into();
        config.channels = 2;
        let step = std::f32::consts::TAU * hz / config.sample_rate as f32;
        let (channels, mut phase) = (config.channels as usize, 0f32);
        let fill = move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            for frame in out.chunks_mut(channels) {
                phase = (phase + step) % std::f32::consts::TAU;
                frame.fill(phase.sin() * LEVEL);
            }
        };
        let stream = device.build_output_stream(config, fill, |e| eprintln!("{e}"), None).unwrap();
        stream.play().unwrap();
        stream
    }

    /// Starts a copy of this program, so that every tone is an application of its
    /// own. The shell in between keeps it out of our own process tree.
    fn play(name: &str, hz: u32) {
        let exe = std::env::temp_dir().join(format!("{name}.exe"));
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut shell = Command::new("cmd");
        shell.args(["/c", "start", "/b", ""]).arg(exe).args(["tone_player", "--ignored"]);
        assert!(shell.env("TONE_HZ", hz.to_string()).status().unwrap().success());
    }

    /// Plays tones too quiet to be noticed.
    #[test]
    #[ignore = "needs a sound device"]
    fn apps_can_be_recorded_or_left_out() {
        let tones = [("tone-a", 1000), ("tone-b", 1700), ("tone-c", 2300)];
        tones.iter().for_each(|(name, hz)| play(name, *hz));
        std::thread::sleep(Duration::from_millis(4000));
        let apps = list_audio_sources();
        assert!(["tone-a", "tone-b", "tone-c"].iter().all(|t| apps.iter().any(|a| a == t)), "{apps:?}");

        use Mode::{Only, System};
        let cases: [(Mode, &[&str], [bool; 3]); 6] = [
            (System, &[], [true, true, true]),
            (Only, &["tone-a"], [true, false, false]),
            (Only, &["tone-a", "tone-b"], [true, true, false]),
            (System, &["tone-c"], [true, true, false]),
            (System, &["tone-b", "tone-c"], [true, false, false]),
            (Only, &["tone-c", "not running"], [false, false, true]),
        ];
        for (mode, entries, expected) in cases {
            let list: Vec<_> = entries.iter().map(|s| s.to_string()).collect();
            let selection = AudioSelection { mode, include: list.clone(), exclude: list, ..Default::default() };
            let sound = record(|stop, sink| run_audio(&selection, stop, sink));
            let levels = [1000, 1700, 2300].map(|hz| tone_level(hz, &sound) / LEVEL);
            println!("{mode:?} {entries:?}: {levels:.3?}");
            for (level, expected) in levels.into_iter().zip(expected) {
                assert!(if expected { (0.8..1.2).contains(&level) } else { level < 0.05 });
            }
        }
    }

    /// Plays tones too quiet to be noticed, one of them like a stream that we watch.
    /// They differ from those above, which may still be playing.
    #[test]
    #[ignore = "needs a sound device"]
    fn our_own_playback_is_recorded_only_if_wanted() {
        [("tone-d", 1250), ("tone-e", 1950)].iter().for_each(|(name, hz)| play(name, *hz));
        let _own = (tone(2650.0), watch::Playing::new());
        std::thread::sleep(Duration::from_millis(4000));
        use Mode::{Only, System};
        let cases: [(Mode, &[&str], bool, [bool; 3]); 6] = [
            (System, &[], false, [true, true, false]),
            (System, &["tone-d"], false, [false, true, false]),
            (System, &[], true, [true, true, true]),
            (System, &["tone-d"], true, [false, true, true]),
            (System, &["tone-d", "tone-e"], true, [false, false, true]),
            (Only, &["tone-d"], true, [true, false, true]),
        ];
        for (mode, entries, own, expected) in cases {
            let list: Vec<_> = entries.iter().map(|s| s.to_string()).collect();
            let selection = AudioSelection { mode, include: list.clone(), exclude: list, own, ..Default::default() };
            let sound = record(|stop, sink| run_audio(&selection, stop, sink));
            let levels = [1250, 1950, 2650].map(|hz| tone_level(hz, &sound) / LEVEL);
            println!("{mode:?} {entries:?} {own}: {levels:.3?}");
            for (level, expected) in levels.into_iter().zip(expected) {
                assert!(if expected { (0.8..1.2).contains(&level) } else { level < 0.05 });
            }
        }
    }

    #[test]
    fn a_parent_is_older_than_its_child() {
        let mut child = Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let (own, pid) = (std::process::id(), child.id());
        let mut map = processes();
        assert_eq!(map[&pid].parent, own);
        forget_wrong_parents(&mut map, &[pid]);
        assert_eq!(map[&pid].parent, own);
        // As if we had got the number of whoever started it.
        map.get_mut(&own).unwrap().parent = pid;
        forget_wrong_parents(&mut map, &[own]);
        assert_eq!(map[&own].parent, 0);
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn surround_becomes_stereo_without_getting_quieter() {
        let mut downmix = Downmix::new();
        let near = |a: &[f32], b: [f32; 2]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.001);
        assert!(near(downmix.stereo(&[0.9, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]), [0.9, -0.5]));
        assert!(near(downmix.stereo(&[0.0, 0.0, 0.5, 0.9, 0.2, 0.0, 0.0, 0.4]), [0.495, 0.636]));

        // All channels at once would be three times too loud.
        let loud: Vec<f32> = (0..480).flat_map(|i| [if i % 2 == 0 { 1.0 } else { 0.5 }; 8]).collect();
        downmix.stereo(&loud);
        let out = downmix.stereo(&loud);
        assert!(out.as_chunks::<4>().0.iter().all(|f| near(&f[..2], [1.0; 2]) && near(&f[2..], [0.5; 2])));
        let quiet = [0.1; 8 * 480].map(|s| s / 3.1213);
        assert!(downmix.stereo(&quiet)[959] < 0.04);
        (0..150).for_each(|_| _ = downmix.stereo(&quiet));
        assert!(near(&downmix.stereo(&quiet)[958..], [0.1; 2]));
    }

    #[test]
    fn volume_changes_never_make_the_stream_louder() {
        let mut gain = Gain::default();
        // Turned down to a tenth. The captured sound follows three packets later.
        for packet in 0..40 {
            let wanted = if packet < 10 { 1.0 } else { 10.0 };
            let captured = if packet < 13 { 0.5 } else { 0.05 };
            let out = gain.apply(wanted, &[captured; 960]);
            assert!(out.iter().all(|&s| s <= 0.5001), "packet {packet}");
            if packet > 20 {
                assert!((out[959] - 0.5).abs() < 0.001);
            }
        }
        // Turned up again: the lower gain counts at once.
        assert!((gain.apply(1.0, &[0.05; 960])[959] - 0.05).abs() < 0.001);
        assert!((gain.apply(1.0, &[0.5; 960])[0] - 0.5).abs() < 0.001);
    }

    #[test]
    fn sound_that_was_not_turned_down_is_left_alone() {
        let mut gain = Gain::default();
        for _ in 0..20 {
            gain.apply(10.0, &[0.5; 960]);
        }
        assert_eq!(gain.apply(10.0, &[0.5; 960]), [0.5; 960]);
    }
}
