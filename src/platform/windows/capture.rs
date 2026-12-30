//! Screen and window capture. Frames stay on the GPU all the way to the
//! encoder: capture texture -> video processor (NV12) -> encoder.

use super::{create_device, encode::Encoder, init_thread};
use crate::{
    audio_select::{PictureSound, Program},
    clock::now_us,
    platform::{Limit, Source, SourceId, VideoConfig, VideoCtl, VideoSink},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::{
            Direct3D11::*,
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Dxgi::{Common::*, IDXGIDevice},
            Gdi::*,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, Interface, factory, w},
};

/// Resend an unchanged picture this often so late quality passes and new
/// viewers are served even when the screen is static.
const IDLE_REFRESH_US: u64 = 500_000;
/// Hardware H.264 encoders commonly stop at this width.
const MAX_WIDTH: u32 = 4096;

pub struct Capture(SourceId);

impl Capture {
    /// Sources are found again by name here, see `Source::key`.
    pub fn restore_token(&self) -> Option<&str> {
        None
    }

    pub fn target(&self) -> super::Target {
        self.0
    }

    pub fn sound(&self) -> PictureSound {
        let SourceId::Window(h) = self.0 else { return PictureSound::System };
        // Only the name, so that all windows of an application have the same sound.
        let program = |name| Program { names: vec![name], ..Default::default() };
        let name = process_of(HWND(h as _)).and_then(super::audio::process_name);
        PictureSound::Program(name.map(program))
    }

    /// What viewers read.
    pub fn name(&self) -> Option<String> {
        match self.0 {
            SourceId::Monitor(h) => Some(format!("Monitor {}", number(&monitor_info(HMONITOR(h as _))?))),
            SourceId::Window(h) => Some(title(HWND(h as _))),
        }
    }
}

/// Always a single picture here.
pub async fn open_source(id: SourceId, _remember: Option<&str>) -> Result<Vec<Capture>> {
    ensure!(GraphicsCaptureSession::IsSupported().unwrap_or(false), "Windows 10 1903 oder neuer nötig");
    Ok(vec![Capture(id)])
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO).as_bool().then_some(info) }
}

/// The one that the settings of Windows show.
fn number(info: &MONITORINFOEXW) -> String {
    let name = String::from_utf16_lossy(&info.szDevice);
    name.trim_end_matches('\0').trim_start_matches(r"\\.\DISPLAY").to_owned()
}

fn title(window: HWND) -> String {
    let mut title = [0u16; 256];
    let n = unsafe { GetWindowTextW(window, &mut title) } as usize;
    String::from_utf16_lossy(&title[..n])
}

fn owner(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// The process of the application in a window. Those from the store are inside of
/// one that belongs to Windows, and only as long as it is not minimized.
fn process_of(window: HWND) -> Option<u32> {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(window, &mut class) } as usize;
    if String::from_utf16_lossy(&class[..n]) != "ApplicationFrameWindow" {
        return Some(owner(window));
    }
    unsafe { FindWindowExW(Some(window), None, w!("Windows.UI.Core.CoreWindow"), None) }.ok().map(owner)
}

/// Its title if it is a window of another application, maybe on another desktop.
fn application_title(window: HWND) -> Option<String> {
    // Asking one of our own would wait for its thread.
    if owner(window) == std::process::id() || !unsafe { IsWindowVisible(window) }.as_bool() {
        return None;
    }
    let tool = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 != 0;
    let title = title(window);
    (!tool && !title.trim().is_empty() && title != "Program Manager").then_some(title)
}

/// Processes of all applications that have a window.
pub fn processes_with_windows() -> Vec<u32> {
    unsafe extern "system" fn on_window(window: HWND, out: LPARAM) -> BOOL {
        let pids = unsafe { &mut *(out.0 as *mut Vec<u32>) };
        pids.extend(application_title(window).and_then(|_| process_of(window)));
        true.into()
    }
    let mut pids = Vec::new();
    let _ = unsafe { EnumWindows(Some(on_window), LPARAM(&mut pids as *mut Vec<u32> as isize)) };
    pids
}

pub fn list_sources() -> Vec<Source> {
    let mut sources = Vec::new();
    unsafe {
        let out = LPARAM(&mut sources as *mut Vec<Source> as isize);
        let _ = EnumDisplayMonitors(None, None, Some(on_monitor), out);
        // The primary monitor sits at the origin and belongs on top.
        sources.sort_by_key(|s: &Source| !s.label.contains("Haupt"));
        let _ = EnumWindows(Some(on_window), out);
    }
    sources
}

unsafe extern "system" fn on_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
    let sources = unsafe { &mut *(out.0 as *mut Vec<Source>) };
    if let Some(info) = monitor_info(monitor) {
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        let device = windows::core::PCWSTR(info.szDevice.as_ptr());
        let _ = unsafe { EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode) };
        let main = if info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0 { "Hauptmonitor" } else { "Monitor" };
        let number = number(&info);
        sources.push(Source {
            id: SourceId::Monitor(monitor.0 as isize),
            label: format!("{main} {number} ({}×{})", mode.dmPelsWidth, mode.dmPelsHeight),
            key: format!("monitor:{number}"),
        });
    }
    true.into()
}

unsafe extern "system" fn on_window(hwnd: HWND, out: LPARAM) -> BOOL {
    let sources = unsafe { &mut *(out.0 as *mut Vec<Source>) };
    let mut cloaked = 0u32;
    let _ = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4) };
    if cloaked == 0
        && let Some(title) = application_title(hwnd)
    {
        let app = super::audio::process_name(owner(hwnd)).unwrap_or_default();
        let key = format!("window:{app}\t{}", title.replace(['\t', '\n', '\r'], " ").trim());
        sources.push(Source { id: SourceId::Window(hwnd.0 as isize), label: title, key });
    }
    true.into()
}

fn create_item(id: SourceId) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        match id {
            SourceId::Monitor(h) => interop.CreateForMonitor(HMONITOR(h as _)).context("Monitor nicht mehr vorhanden"),
            SourceId::Window(h) => interop.CreateForWindow(HWND(h as _)).context("Fenster nicht mehr vorhanden"),
        }
    }
}

/// Captures and encodes until stopped. Blocks the calling thread.
pub fn run_video(capture: &Capture, cfg: &VideoConfig, ctl: &VideoCtl, sink: Arc<dyn VideoSink>) -> Result<()> {
    init_thread()?;
    while !ctl.stop.load(Relaxed) {
        capture_one_size(capture, cfg, ctl, sink.clone())?;
    }
    Ok(())
}

/// Size to encode a picture with.
fn output_size(size: SizeInt32, limit: Limit) -> (u32, u32) {
    let (width, height) = (size.Width as u32, size.Height as u32);
    // 4:2:0 needs even dimensions; the crop is at most one pixel.
    limit.and(Limit(MAX_WIDTH, u32::MAX)).shrink(width, height).unwrap_or((width & !1, height & !1))
}

/// Returns when stopped, or when a changed limit asks for another size. Starting
/// over then delivers a first picture even if nothing moves on the screen.
fn capture_one_size(capture: &Capture, cfg: &VideoConfig, ctl: &VideoCtl, sink: Arc<dyn VideoSink>) -> Result<()> {
    let (device, ctx) = create_device()?;
    let item = create_item(capture.0)?;
    let rt_device: IDirect3DDevice =
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()? };

    let mut size = item.Size()?;
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt_device, format, 2, size)?;
    let session = pool.CreateCaptureSession(&item)?;
    let interval = 1_000_000 / cfg.fps as u64;
    // Optional niceties; missing on older Windows versions.
    let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|op| op.join());
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(true);
    let _ = session.SetMinUpdateInterval(TimeSpan { duration: interval as i64 * 10 / 2 });

    let (wake_tx, wake_rx) = mpsc::sync_channel::<()>(1);
    let source_closed = Arc::new(AtomicBool::new(false));
    pool.FrameArrived(&TypedEventHandler::new({
        let wake = wake_tx.clone();
        move |_, _| {
            let _ = wake.try_send(());
            Ok(())
        }
    }))?;
    item.Closed(&TypedEventHandler::new({
        let closed = source_closed.clone();
        move |_, _| {
            closed.store(true, Relaxed);
            let _ = wake_tx.try_send(());
            Ok(())
        }
    }))?;
    session.StartCapture()?;
    let _cleanup = Cleanup { session, pool: pool.clone() };

    let mut stage: Option<Stage> = None;
    let mut next_due = 0u64;
    let mut last_sent = 0u64;
    let mut pending: Option<Direct3D11CaptureFrame> = None;
    let mut resized_at = 0u64;
    let mut fresh = false;

    while !ctl.stop.load(Relaxed) {
        let now = now_us();
        let wait = if pending.is_some() { next_due.saturating_sub(now).min(50_000) } else { 50_000 };
        let _ = wake_rx.recv_timeout(Duration::from_micros(wait.max(500)));
        if source_closed.load(Relaxed) {
            bail!("Die Quelle wurde geschlossen");
        }
        while let Ok(frame) = pool.TryGetNextFrame() {
            let content = frame.ContentSize()?;
            if content != size {
                size = content;
                resized_at = now_us();
                pending = None;
                stage = None;
                drop(frame);
                let safe = SizeInt32 { Width: size.Width.max(1), Height: size.Height.max(1) };
                pool.Recreate(&rt_device, format, 2, safe)?;
                break;
            }
            pending = Some(frame);
        }
        let now = now_us();
        // While a window is being resized, wait for its final size.
        if now.saturating_sub(resized_at) < 300_000 && resized_at != 0 || size.Width < 64 || size.Height < 64 {
            continue;
        }
        if stage.is_none() && pending.is_some() {
            let s = Stage::new(
                &device,
                &ctx,
                size,
                output_size(size, *ctl.limit.lock().unwrap()),
                cfg.fps,
                ctl.bitrate.load(Relaxed),
                sink.clone(),
            )?;
            sink.started(s.width, s.height, s.encoder.name());
            stage = Some(s);
            fresh = true;
            next_due = 0;
            ctl.want_key.store(true, Relaxed);
        }
        let Some(stage) = &mut stage else { continue };
        if (stage.width, stage.height) != output_size(size, *ctl.limit.lock().unwrap()) {
            return Ok(());
        }
        stage.encoder.check()?;
        stage.encoder.set_bitrate(ctl.bitrate.load(Relaxed));

        // Tolerate jitter so 60 fps content does not beat against the limit.
        if pending.is_some() && now + interval * 2 / 5 >= next_due {
            if !stage.encoder.ready() {
                continue;
            }
            let frame = pending.take().unwrap();
            // Starting an encoder takes a while; do not backdate its first picture.
            let pts = if std::mem::take(&mut fresh) { now } else { (frame.SystemRelativeTime()?.duration / 10) as u64 };
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            stage.convert(&texture)?;
            let _ = frame.Close();
            stage.submit(pts, ctl.want_key.swap(false, Relaxed))?;
            next_due = (next_due + interval).max(now.saturating_sub(interval / 2));
            last_sent = now;
        } else if last_sent != 0 && stage.encoder.ready() {
            let idle = now - last_sent;
            if idle >= IDLE_REFRESH_US || (idle >= interval && ctl.want_key.load(Relaxed)) {
                stage.submit(now, ctl.want_key.swap(false, Relaxed))?;
                last_sent = now;
            }
        }
    }
    Ok(())
}

struct Cleanup {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Everything that depends on the picture size.
struct Stage {
    width: u32,
    height: u32,
    video_device: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext1,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    index: usize,
    encoder: Encoder,
}

impl Stage {
    fn new(
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        size: SizeInt32,
        (width, height): (u32, u32),
        fps: u32,
        bitrate: u32,
        sink: Arc<dyn VideoSink>,
    ) -> Result<Self> {
        let whole = (size.Width as u32 & !1, size.Height as u32 & !1);
        let video_device: ID3D11VideoDevice = device.cast()?;
        let video_ctx: ID3D11VideoContext1 = ctx.cast()?;
        let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.Width as u32,
            InputHeight: size.Height as u32,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            if (width, height) == whole {
                let crop = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
                video_ctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&crop));
            }
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video_ctx.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            video_ctx.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);

            let texture_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut ring = Vec::new();
            // One texture more than the encoder may hold at any time.
            for _ in 0..Encoder::MAX_IN_FLIGHT + 1 {
                let (mut texture, mut view) = (None, None);
                device.CreateTexture2D(&texture_desc, None, Some(&mut texture))?;
                let texture: ID3D11Texture2D = texture.unwrap();
                video_device.CreateVideoProcessorOutputView(&texture, &enumerator, &view_desc, Some(&mut view))?;
                ring.push((texture, view.unwrap()));
            }
            let encoder = Encoder::new(device, ctx, width, height, fps, bitrate, sink)?;
            Ok(Self { width, height, video_device, video_ctx, enumerator, processor, ring, index: 0, encoder })
        }
    }

    /// Converts a captured BGRA texture into the next NV12 texture.
    fn convert(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        self.index = (self.index + 1) % self.ring.len();
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        unsafe {
            let mut view = None;
            self.video_device.CreateVideoProcessorInputView(texture, &self.enumerator, &desc, Some(&mut view))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(view),
                ..Default::default()
            };
            let result = self.video_ctx.VideoProcessorBlt(
                &self.processor,
                &self.ring[self.index].1,
                0,
                std::slice::from_ref(&stream),
            );
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            result.context("Farbkonvertierung fehlgeschlagen")
        }
    }

    fn submit(&mut self, pts_us: u64, key: bool) -> Result<()> {
        self.encoder.submit(&self.ring[self.index].0, pts_us, key)
    }
}
