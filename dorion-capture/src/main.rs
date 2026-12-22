//! dorion-capture: native window and screen capture for Dorion's Go Live.
//!
//! Captures a window or a whole screen with Windows Graphics Capture (keeps delivering frames while a game is in
//! front, unlike WebView2's capture), scales it down and converts it to NV12 on the GPU, and
//! streams it to the Dorion plugin over a WebSocket on 127.0.0.1. Only pages from discord.com
//! may connect, and only windows and screens from the shareable list can be previewed or captured.
//! The plugin starts it when Go Live is used, and it exits once Dorion is closed. See setup.rs
//! for the one-time setup and removal.

#![windows_subsystem = "windows"]

mod audio;
mod convert;
mod gpu;
mod processes;
mod screens;
mod setup;
mod thumb;
mod tray;

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};
use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, GraphicsCaptureItemType,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::monitor::Monitor;
use windows_capture::window::Window;

const PORT: u16 = 47823;
const ALLOWED_ORIGINS: [&str; 3] = [
    "https://discord.com",
    "https://ptb.discord.com",
    "https://canary.discord.com",
];
/// Windows that are never worth sharing.
const HIDDEN_PROCESSES: [&str; 5] = [
    "dorion.exe",
    "msedgewebview2.exe",
    "textinputhost.exe",
    "applicationframehost.exe",
    "systemsettings.exe",
];

/// Lets the plugin see that this exe is too old. Raise it together with EXE_VERSION in the plugin.
const VERSION: u32 = 4;
/// Open connections allowed at once (the plugin uses one, plus a short one for a report).
const MAX_CLIENTS: usize = 8;
/// How often to look up the level of normal white again.
const WHITE_CHECK: Duration = Duration::from_millis(500);
/// Largest command accepted from the plugin; commands are small JSON.
const MAX_COMMAND_BYTES: usize = 256 * 1024;
/// Most windows previewed per request.
const MAX_THUMBS: usize = 40;

type Error = Box<dyn std::error::Error + Send + Sync>;

static CLIENTS: AtomicUsize = AtomicUsize::new(0);
/// Set once a plugin has connected (after the origin check).
static PLUGIN_SEEN: AtomicBool = AtomicBool::new(false);

fn main() {
    // Load DLLs from Windows only, never from the folder this exe is in (often Downloads).
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
    // Double-click: set up or remove. Started by the plugin with --background: serve Go Live.
    match std::env::args().nth(1).as_deref() {
        Some("--background") => serve(),
        _ => setup::run(),
    }
    tray::remove();
}

fn serve() {
    // A second copy just exits: the port is taken.
    if let Some(listener) = listen() {
        std::thread::spawn(exit_when_unused);
        accept(listener);
    }
}

fn listen() -> Option<TcpListener> {
    // For local testing only: another port, so a test copy can run next to the real one.
    let port = std::env::var("DORION_CAPTURE_TEST_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT);
    TcpListener::bind(("127.0.0.1", port)).ok()
}

/// Frees a connection's place when its thread ends, also after a panic.
struct Counted;
impl Drop for Counted {
    fn drop(&mut self) {
        CLIENTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ends the helper.
fn quit() -> ! {
    tray::remove();
    std::process::exit(0)
}

fn accept(listener: TcpListener) {
    tray::show();
    for stream in listener.incoming().flatten() {
        if CLIENTS.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
            CLIENTS.fetch_sub(1, Ordering::SeqCst);
            continue; // dropped: closes the connection
        }
        // A thread per connection, so a short diagnostics connection is never stuck behind a
        // running stream.
        std::thread::spawn(move || {
            let _counted = Counted;
            if let Err(e) = handle_client(stream) {
                log(&format!("client ended: {e}"));
            }
        });
    }
}

/// Exits once nobody is connected and Dorion has been closed for a while, so nothing is left
/// running. While Dorion is open it stays, ready for the next Go Live.
fn exit_when_unused() {
    let mut unused = 0;
    loop {
        std::thread::sleep(Duration::from_secs(15));
        let in_use = CLIENTS.load(Ordering::SeqCst) > 0 || dorion_running();
        unused = if in_use { 0 } else { unused + 1 };
        if unused >= 4 {
            log("Dorion is closed: exiting");
            quit();
        }
    }
}

fn dorion_running() -> bool {
    // Unknown: keep running.
    processes::list().is_none_or(|all| processes::dorion(&all).is_some())
}

fn log(msg: &str) {
    // Set DORION_CAPTURE_LOG to a file path to get a debug log.
    if let Some(path) = std::env::var_os("DORION_CAPTURE_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            // One line per entry, whatever the text contains.
            let _ = writeln!(f, "{}", msg.replace(['\r', '\n'], " "));
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
enum Command {
    List,
    Start {
        id: String,
        #[serde(default = "default_fps")]
        fps: u32,
        #[serde(default = "default_height")]
        max_height: u32,
        /// Also capture the app's sound.
        #[serde(default)]
        audio: bool,
    },
    Stop,
    /// Previews for the picker, sent back one by one as "thumb" events.
    Thumbs { ids: Vec<String> },
    /// Change the output height of the running capture (Discord asked to scale the stream down).
    Resize { max_height: u32 },
    /// Show this exe in Explorer (settings page).
    Folder,
    /// Undo the setup after asking the user (settings page).
    Uninstall,
    /// Free-form diagnostics from the plugin, written to the debug log.
    Report {
        #[serde(default)]
        text: String,
    },
    /// Timing report from the plugin, written to the debug log.
    Stats {
        #[serde(default)]
        recv: u32,
        #[serde(default)]
        draw_ms: f64,
        #[serde(default)]
        max_gap_ms: f64,
    },
}
fn default_fps() -> u32 {
    30
}
fn default_height() -> u32 {
    1080
}

enum Event {
    /// The captured window closed; carries the capture's number.
    Ended(u64),
}

struct Flags {
    frames: SyncSender<Vec<u8>>,
    events: mpsc::Sender<Event>,
    capture_no: u64,
    fps: u32,
    /// Shared with the connection, so `resize` takes effect on the next frame.
    max_height: Arc<AtomicU32>,
    source: Source,
}

struct Capture {
    flags: Flags,
    /// The level of normal white in the frames, and when it was last looked up.
    white: (f32, Instant),
    start: Instant,
    next_due: Option<Instant>,
    gpu: Option<gpu::Converter>,
    /// arrived, converted, dropped, total convert ms, since
    stats: (u32, u32, u32, f64, Instant),
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = Flags;
    type Error = Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let now = Instant::now();
        let white = (ctx.flags.source.white().unwrap_or(1.0), now);
        Ok(Self { flags: ctx.flags, white, start: now, next_due: None, gpu: None, stats: (0, 0, 0, 0.0, now) })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        // Pace to the requested fps. Frames arrive at the game's own rate; keep a schedule so
        // that e.g. a 55 fps game still gives an even 30 fps (and skipped frames cost nothing).
        self.stats.0 += 1;
        if self.stats.4.elapsed() >= Duration::from_secs(1) {
            let s = self.stats;
            let avg = if s.1 > 0 { s.3 / s.1 as f64 } else { 0.0 };
            log(&format!("arrived={} converted={} dropped={} avg_ms={avg:.1}", s.0, s.1, s.2));
            self.stats = (0, 0, 0, 0.0, Instant::now());
        }
        let interval = Duration::from_secs_f64(1.0 / self.flags.fps.max(1) as f64);
        let now = Instant::now();
        match self.next_due {
            Some(due) if now < due => return Ok(()),
            Some(due) if now < due + interval => self.next_due = Some(due + interval),
            _ => self.next_due = Some(now + interval),
        }
        // The window can move to another screen, and the brightness or HDR itself can be changed.
        if self.white.1.elapsed() >= WHITE_CHECK {
            self.white = (self.flags.source.white().unwrap_or(self.white.0), Instant::now());
        }
        let src = (frame.width(), frame.height());
        let dst = convert::target_size(src.0, src.1, self.flags.max_height.load(Ordering::Relaxed));
        if !self.gpu.as_ref().is_some_and(|g| g.matches(src, dst)) {
            // First frame, or the window changed size: (re)build the GPU pipeline.
            self.gpu = None;
            self.gpu = Some(gpu::Converter::new(frame.device(), frame.device_context(), frame.desc().Format, src, dst)?);
            log(&format!("pipeline {}x{} -> {}x{}", src.0, src.1, dst.0, dst.1));
        }
        let ts = self.start.elapsed().as_micros() as u64;

        let mut msg = Vec::with_capacity(16 + convert::nv12_len(dst.0, dst.1));
        msg.extend_from_slice(&dst.0.to_le_bytes());
        msg.extend_from_slice(&dst.1.to_le_bytes());
        msg.extend_from_slice(&[0; 8]); // timestamp, filled in below
        let ready = self.gpu.as_mut().unwrap().push(frame.as_raw_texture(), self.white.0, ts, &mut msg)?;
        self.stats.1 += 1;
        self.stats.3 += now.elapsed().as_secs_f64() * 1000.0;

        if let Some(frame_ts) = ready {
            msg[8..16].copy_from_slice(&frame_ts.to_le_bytes());
            // If the sender is still busy with the previous frame, drop this one.
            if self.flags.frames.try_send(msg).is_err() {
                self.stats.2 += 1;
            }
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        let _ = self.flags.events.send(Event::Ended(self.flags.capture_no));
        Ok(())
    }
}

type Running = CaptureControl<Capture, Error>;

fn check_origin(req: &Request, resp: Response) -> Result<Response, ErrorResponse> {
    let origin = req
        .headers()
        .get("origin")
        .and_then(|o| o.to_str().ok())
        .unwrap_or("");
    // For local testing only: one extra origin from an environment variable (unset normally),
    // and only a page served from this computer.
    let extra = std::env::var("DORION_CAPTURE_TEST_ORIGIN")
        .ok()
        .filter(|o| o.starts_with("http://127.0.0.1:") || o.starts_with("http://localhost:"));
    if ALLOWED_ORIGINS.contains(&origin) || extra.as_deref() == Some(origin) {
        Ok(resp)
    } else {
        let mut err = ErrorResponse::new(Some("forbidden".into()));
        *err.status_mut() = StatusCode::FORBIDDEN;
        Err(err)
    }
}

fn handle_client(stream: TcpStream) -> Result<(), Error> {
    stream.set_nodelay(true)?;
    // A connection that never finishes the handshake must not hold a thread forever.
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_COMMAND_BYTES))
        .max_frame_size(Some(MAX_COMMAND_BYTES));
    let mut ws = tungstenite::accept_hdr_with_config(stream, check_origin, Some(config))?;
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(5)))?;
    PLUGIN_SEEN.store(true, Ordering::SeqCst);

    let mut running: Option<Running> = None;
    let mut frames: Option<Receiver<Vec<u8>>> = None;
    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let (mut sent, mut sent_since) = (0u32, Instant::now());
    let height = Arc::new(AtomicU32::new(default_height()));
    let (thumb_tx, thumb_rx) = mpsc::channel::<String>();
    let thumb_job = Arc::new(AtomicU64::new(0));
    let mut capture_no = 0u64;
    let mut sound: Option<audio::AudioCapture> = None;
    let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<u8>>(64);

    let result = (|| -> Result<(), Error> {
        loop {
            // 1. Commands from the plugin.
            match ws.read() {
                Ok(Message::Text(t)) => {
                    match serde_json::from_str::<Command>(t.as_str()) {
                        Ok(Command::List) => send_json(&mut ws, &list_windows())?,
                        Ok(Command::Start { id, fps, max_height, audio }) => {
                            stop(&mut running);
                            sound = None;
                            let (tx, rx) = mpsc::sync_channel(1);
                            height.store(max_height.clamp(144, 2160), Ordering::Relaxed);
                            capture_no += 1;
                            let flags = |source| Flags {
                                source,
                                frames: tx,
                                events: ev_tx.clone(),
                                capture_no,
                                fps: fps.clamp(1, 60),
                                max_height: height.clone(),
                            };
                            match start_capture(&id, flags) {
                                Ok((c, target)) => {
                                    running = Some(c);
                                    frames = Some(rx);
                                    send_json(&mut ws, &json!({ "event": "started" }))?;
                                    if audio {
                                        match audio::start(target, Instant::now(), audio_tx.clone()) {
                                            Ok(a) => sound = Some(a),
                                            Err(e) => {
                                                log(&format!("audio failed: {e}"));
                                                send_json(&mut ws, &json!({ "event": "audio_error", "message": e.to_string() }))?;
                                            }
                                        }
                                    }
                                }
                                Err(e) => send_json(&mut ws, &json!({ "event": "error", "message": e.to_string() }))?,
                            }
                        }
                        Ok(Command::Thumbs { ids }) => {
                            // One window at a time on a separate thread; results are forwarded
                            // below as they come in. A newer request (Refresh) or a closed
                            // connection stops the job, so only one runs per connection.
                            let tx = thumb_tx.clone();
                            let job = thumb_job.fetch_add(1, Ordering::SeqCst) + 1;
                            let current = thumb_job.clone();
                            std::thread::spawn(move || {
                                let sources = shareable();
                                for id in ids.iter().take(MAX_THUMBS) {
                                    if current.load(Ordering::SeqCst) != job {
                                        break;
                                    }
                                    let source = sources.iter().find(|(s, _, _)| s.id() == *id);
                                    let msg = match source.and_then(|(s, _, _)| thumb::capture(*s)) {
                                        Some((w, h, nv12)) => json!({ "event": "thumb", "id": id, "width": w, "height": h, "nv12": convert::base64(&nv12) }),
                                        None => json!({ "event": "thumb", "id": id }),
                                    };
                                    if tx.send(msg.to_string()).is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                        Ok(Command::Resize { max_height }) => {
                            height.store(max_height.clamp(144, 2160), Ordering::Relaxed);
                            log(&format!("resize: max_height={max_height}"));
                        }
                        Ok(Command::Folder) => setup::show_in_folder(),
                        Ok(Command::Uninstall) => {
                            if setup::ask_and_remove() {
                                send_json(&mut ws, &json!({ "event": "removed" }))?;
                                setup::show_in_folder(); // to delete this exe
                                std::thread::sleep(Duration::from_millis(500));
                                quit();
                            }
                            send_json(&mut ws, &json!({ "event": "kept" }))?;
                        }
                        Ok(Command::Report { text }) => {
                            log(&format!("report {}", text.chars().take(4000).collect::<String>()));
                        }
                        Ok(Command::Stats { recv, draw_ms, max_gap_ms }) => {
                            log(&format!("plugin: received={recv} draw_ms={draw_ms:.1} max_gap_ms={max_gap_ms:.0}"));
                        }
                        Ok(Command::Stop) => {
                            stop(&mut running);
                            sound = None;
                            frames = None;
                        }
                        Err(e) => send_json(&mut ws, &json!({ "event": "error", "message": e.to_string() }))?,
                    }
                }
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(e.into()),
            }

            // 2. Capture events (an end reported by an earlier, replaced capture is ignored).
            if let Ok(Event::Ended(no)) = ev_rx.try_recv()
                && no == capture_no
                && running.is_some()
            {
                stop(&mut running);
                sound = None;
                frames = None;
                send_json(&mut ws, &json!({ "event": "ended" }))?;
            }

            // Sound to the plugin (small, frequent messages).
            while let Ok(a) = audio_rx.try_recv() {
                ws.send(Message::Binary(a.into()))?;
            }

            // Previews to the plugin.
            while let Ok(t) = thumb_rx.try_recv() {
                ws.send(Message::Text(t.into()))?;
            }

            // 3. Frames to the plugin.
            if let Some(rx) = &frames {
                match rx.try_recv() {
                    Ok(f) => {
                        let t = Instant::now();
                        ws.send(Message::Binary(f.into()))?;
                        let ms = t.elapsed().as_millis();
                        if ms > 20 {
                            log(&format!("slow send: {ms} ms"));
                        }
                        sent += 1;
                        if sent_since.elapsed() >= Duration::from_secs(1) {
                            log(&format!("helper: sent={sent}"));
                            sent = 0;
                            sent_since = Instant::now();
                        }
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => frames = None,
                }
            }
        }
    })();
    stop(&mut running);
    result
}

fn send_json(ws: &mut WebSocket<TcpStream>, v: &serde_json::Value) -> Result<(), Error> {
    ws.send(Message::Text(v.to_string().into()))?;
    Ok(())
}

fn stop(running: &mut Option<Running>) {
    if let Some(c) = running.take() {
        let _ = c.stop();
    }
}

/// Starts capturing source id; also returns what its sound is.
fn start_capture(id: &str, flags: impl FnOnce(Source) -> Flags) -> Result<(Running, audio::Target), Error> {
    let source = shareable()
        .into_iter()
        .find(|(s, _, _)| s.id() == id)
        .map(|(s, _, _)| s)
        .ok_or("that window is gone or can't be shared")?;
    let (format, flags) = (source.format(), flags(source));
    match source {
        Source::Window(w) => Ok((capture_item(w, format, flags)?, audio::Target::App(w.process_id()?))),
        Source::Screen(m) => Ok((capture_item(m, format, flags)?, everything_but_dorion())),
    }
}

fn capture_item<T>(item: T, format: ColorFormat, flags: Flags) -> Result<Running, Error>
where
    T: TryInto<GraphicsCaptureItemType> + Send + 'static,
{
    let settings = Settings::new(
        item,
        CursorCaptureSettings::WithCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        format,
        flags,
    );
    Ok(Capture::start_free_threaded(settings)?)
}

/// The sound for a whole screen. Dorion plays the voice chat through WebView2, so that is the
/// process to leave out: viewers would hear themselves otherwise.
fn everything_but_dorion() -> audio::Target {
    let all = processes::list().unwrap_or_default();
    let dorion = processes::dorion(&all);
    let webview = dorion.and_then(|pid| processes::webviews_of(&all, pid).first().copied());
    audio::Target::AllBut(webview.or(dorion).unwrap_or_else(std::process::id))
}

/// Something that can be shared.
#[derive(Clone, Copy)]
enum Source {
    Window(Window),
    Screen(Monitor),
}

impl Source {
    fn id(&self) -> String {
        match self {
            Source::Window(w) => (w.as_raw_hwnd() as usize).to_string(),
            Source::Screen(m) => format!("screen:{}", m.as_raw_hmonitor() as usize),
        }
    }

    /// The format to capture in. With HDR, only the full brightness range gives the right colors:
    /// otherwise Windows cuts off everything above 80 nits, and HDR games look washed out.
    /// A window can move to an HDR screen while it is shared, so any HDR screen counts for it.
    fn format(&self) -> ColorFormat {
        let hdr = match self {
            Source::Screen(m) => screens::hdr_white(m).is_some(),
            Source::Window(_) => Monitor::enumerate().unwrap_or_default().iter().any(|m| screens::hdr_white(m).is_some()),
        };
        if hdr { ColorFormat::Rgba16F } else { ColorFormat::Bgra8 }
    }

    /// The level of normal white on the screen this is on now. None if it is on no screen (minimized).
    fn white(&self) -> Option<f32> {
        let monitor = match self {
            Source::Screen(m) => *m,
            Source::Window(w) => w.monitor()?,
        };
        Some(screens::hdr_white(&monitor).unwrap_or(1.0))
    }
}

/// What the plugin may list, preview and capture: (source, title, process). Capture and previews
/// only accept ids from this list, so nothing else can be captured by id.
fn shareable() -> Vec<(Source, String, String)> {
    // For local testing only: just sources whose title contains this text (unset normally).
    let only = std::env::var("DORION_CAPTURE_TEST_ONLY").ok().map(|s| s.to_lowercase());
    let screens = screens::list().into_iter().map(|(m, title)| (Source::Screen(m), title, "Whole screen".to_string()));
    let windows = Window::enumerate().unwrap_or_default().into_iter().filter_map(|w| {
        let title = w.title().ok()?;
        let process = process_name(&w);
        let hidden = title.trim().is_empty() || HIDDEN_PROCESSES.contains(&process.to_lowercase().as_str());
        (!hidden).then_some((Source::Window(w), title, process))
    });
    screens
        .chain(windows)
        .filter(|(_, title, _)| only.as_ref().is_none_or(|o| title.to_lowercase().contains(o)))
        .collect()
}

/// The exe name of the window's process. Asks only for the limited query right, which also
/// works for games running as admin (windows-capture's own lookup needs more and fails there).
fn process_name(w: &Window) -> String {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let Ok(pid) = w.process_id() else { return "unknown".into() };
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return "unknown".into() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return "unknown".into();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or(&path).to_string()
    }
}

fn list_windows() -> serde_json::Value {
    let out: Vec<_> = shareable()
        .iter()
        .map(|(s, title, process)| json!({ "id": s.id(), "title": title, "process": process }))
        .collect();
    json!({ "event": "windows", "version": VERSION, "windows": out })
}
