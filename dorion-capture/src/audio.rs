//! Stream audio: captures only the shared app's sound (its process and the processes it
//! started), with Windows' process loopback (Windows 10 2004 or newer), as Discord's desktop app
//! does. Other apps, and Discord's own voice chat, are not included. For a whole screen it is the
//! other way round: everything except Dorion.
//!
//! Windows leaves out the sound of apps built on WebView2 (their sound comes from WebView2's own
//! processes), so those processes are captured too and mixed in.
//!
//! Audio goes to the plugin as binary messages: a 16-byte header (u32 0 = audio, u32 sample
//! rate, u64 timestamp in µs, little endian) followed by 32-bit float stereo samples.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{implement, Interface, Ref};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoIncrementMTAUsage, IAgileObject, BLOB};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::{processes, Error};

pub const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// What to capture.
#[derive(Clone, Copy)]
pub enum Target {
    /// This process and the ones it started.
    App(u32),
    /// All sound, except this process and the ones it started.
    AllBut(u32),
}

/// WebView2 main processes followed per app.
const MAX_EXTRA: usize = 4;
/// Samples (both channels) of extra sound to have before mixing it in, so the two captures can
/// arrive a little unevenly, and the most to keep.
const READY: usize = SAMPLE_RATE as usize * 2 / 50; // 20 ms
const KEEP: usize = READY * 5;

/// Sound of a WebView2 process, waiting to be mixed in.
struct Extra {
    pid: u32,
    waiting: Arc<Mutex<Waiting>>,
    _capture: AudioCapture,
}

#[derive(Default)]
struct Waiting {
    samples: VecDeque<f32>,
    playing: bool,
}

impl Waiting {
    fn add(&mut self, samples: impl Iterator<Item = f32>) {
        self.samples.extend(samples);
        let over = self.samples.len().saturating_sub(KEEP);
        self.samples.drain(..over & !1); // whole stereo frames
    }

    /// Adds the waiting sound to `out`; waits for more after running out.
    fn mix_into(&mut self, out: &mut [f32]) {
        if !self.playing && self.samples.len() < READY.max(out.len()) {
            return;
        }
        self.playing = self.samples.len() >= out.len();
        let n = out.len().min(self.samples.len());
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = (*o + s).clamp(-1.0, 1.0);
        }
    }
}

/// A running audio capture; stops when dropped.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Starts capturing `target`. Messages go to `out`; one is dropped if the connection is behind.
/// Returns once the capture runs, or with the reason it could not start.
pub fn start(target: Target, start: Instant, out: SyncSender<Vec<u8>>) -> Result<AudioCapture, Error> {
    let mut extras: Vec<Extra> = Vec::new();
    let mut checked: Option<Instant> = None;
    let mut samples: Vec<f32> = Vec::new();
    capture(target, move |data| {
        // An app may open its web content later: look again every two seconds.
        if let Target::App(pid) = target
            && checked.is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            checked = Some(Instant::now());
            update_extras(pid, &mut extras);
        }
        samples.clear();
        samples.extend(data);
        for e in &extras {
            e.waiting.lock().unwrap_or_else(|e| e.into_inner()).mix_into(&mut samples);
        }
        let mut msg = Vec::with_capacity(16 + samples.len() * 4);
        msg.extend_from_slice(&0u32.to_le_bytes());
        msg.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        msg.extend_from_slice(&(start.elapsed().as_micros() as u64).to_le_bytes());
        for s in &samples {
            msg.extend_from_slice(&s.to_le_bytes());
        }
        let _ = out.try_send(msg);
    })
}

fn update_extras(app: u32, extras: &mut Vec<Extra>) {
    let Some(all) = processes::list() else { return };
    let now = processes::webviews_of(&all, app);
    extras.retain(|e| now.contains(&e.pid));
    for pid in now {
        if extras.len() >= MAX_EXTRA || extras.iter().any(|e| e.pid == pid) {
            continue;
        }
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let into = waiting.clone();
        match capture(Target::App(pid), move |data| into.lock().unwrap_or_else(|e| e.into_inner()).add(data)) {
            Ok(_capture) => extras.push(Extra { pid, waiting, _capture }),
            Err(e) => crate::log(&format!("audio of web content failed: {e}")),
        }
    }
}

/// Captures on a thread of its own and hands every packet's samples to `each`.
fn capture(
    target: Target,
    each: impl FnMut(&mut dyn Iterator<Item = f32>) + Send + 'static,
) -> Result<AudioCapture, Error> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        keep_com_loaded();
        let result = run(target, each, &flag, &ready_tx);
        if let Err(e) = result {
            let _ = ready_tx.send(Err(e.to_string()));
            crate::log(&format!("audio ended: {e}"));
        }
    });
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(AudioCapture { stop, thread: Some(thread) }),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            Err("audio capture did not start".into())
        }
    }
}

/// Starts COM for all threads, for as long as this exe runs. Ending it with a sound thread unloads
/// Windows' audio code while that is still busy, and crashes the next capture.
fn keep_com_loaded() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            crate::log(&format!("COM did not start: {e}"));
        }
    });
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activated(mpsc::Sender<()>);

/// Agile: Windows may call it from any thread (it has no methods of its own).
impl windows::Win32::System::Com::IAgileObject_Impl for Activated_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _op: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn activate(target: Target) -> Result<IAudioClient, Error> {
    let (pid, mode) = match target {
        Target::App(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
        Target::AllBut(pid) => (pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
    };
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // ManuallyDrop: PROPVARIANT's Drop would free the blob, which points at `params` here.
    let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: &params as *const _ as *mut u8,
                    },
                },
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(tx).into();
    unsafe {
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*prop), &handler)?;
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "Windows did not answer")?;
        let mut hr = windows::core::HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut hr, &mut unknown)?;
        hr.ok()?;
        Ok(unknown.ok_or("no audio client")?.cast()?)
    }
}

fn run(
    target: Target,
    mut each: impl FnMut(&mut dyn Iterator<Item = f32>),
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<(), String>>,
) -> Result<(), Error> {
    let client = activate(target)?;
    let block = CHANNELS as u32 * 4;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * block,
        nBlockAlign: block as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            200_000, // 20 ms buffer
            0,
            &format,
            None,
        )?;
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let _ = ready.send(Ok(()));
        crate::log(&match target {
            Target::App(pid) => format!("audio: capturing process {pid}"),
            Target::AllBut(pid) => format!("audio: capturing all but process {pid}"),
        });

        while !stop.load(Ordering::SeqCst) {
            if WaitForSingleObject(event, 100) != WAIT_OBJECT_0 {
                continue;
            }
            while capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * CHANNELS as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    each(&mut std::iter::repeat_n(0.0, count));
                } else {
                    each(&mut (0..count).map(|i| data.cast::<f32>().add(i).read_unaligned()));
                }
                capture.ReleaseBuffer(frames)?;
            }
        }
        let _ = client.Stop();
        let _ = CloseHandle(event);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_once_enough_is_waiting() {
        let mut w = Waiting::default();
        let mut out = vec![0.25; 960];
        w.add(std::iter::repeat_n(0.5, 960));
        w.mix_into(&mut out);
        assert_eq!(out[0], 0.25, "waits for 20 ms");
        w.add(std::iter::repeat_n(0.5, 960));
        w.mix_into(&mut out);
        assert!(out.iter().all(|&s| s == 0.75));
        w.mix_into(&mut out);
        assert!(out.iter().all(|&s| s == 1.0), "limited to full level");
        w.mix_into(&mut out);
        w.add(std::iter::repeat_n(0.5, 960));
        let mut quiet = vec![0.0; 960];
        w.mix_into(&mut quiet);
        assert_eq!(quiet[0], 0.0, "waits again after running out");
        w.add(std::iter::repeat_n(0.1, KEEP * 3));
        assert_eq!(w.samples.len(), KEEP);
    }
}
