//! One-off previews for the picker: captures a single frame of a window or screen, shrinks it on
//! the GPU to at most 320x180 and returns it as NV12. Previews are taken one window at a time,
//! only while the picker is open.

use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::{
    CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, GraphicsCaptureItemType,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

use crate::{convert, gpu, Error, Source};

const MAX_W: u32 = 320;
const MAX_H: u32 = 180;

/// A preview: width, height, NV12 bytes.
pub type Preview = (u32, u32, Vec<u8>);

struct Thumb {
    tx: Sender<Preview>,
    white: f32,
    done: bool,
}

impl GraphicsCaptureApiHandler for Thumb {
    type Flags = (Sender<Preview>, f32);
    type Error = Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { tx: ctx.flags.0, white: ctx.flags.1, done: false })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        let src = (frame.width(), frame.height());
        let h = MAX_H.min((MAX_W as u64 * src.1 as u64 / src.0.max(1) as u64) as u32).max(2);
        let dst = convert::target_size(src.0, src.1, h);
        let mut conv = gpu::Converter::new(frame.device(), frame.device_context(), frame.desc().Format, src, dst)?;
        let mut out = Vec::with_capacity(convert::nv12_len(dst.0, dst.1));
        conv.snapshot(frame.as_raw_texture(), self.white, &mut out)?;
        let _ = self.tx.send((dst.0, dst.1, out));
        control.stop();
        Ok(())
    }
}

/// Takes a preview. None if the window is gone, minimized (no frames) or did not answer within a
/// second and a half.
pub fn capture(source: Source) -> Option<Preview> {
    match source {
        Source::Window(w) if !w.is_valid() => None,
        Source::Window(w) => take(w, &source),
        Source::Screen(m) => take(m, &source),
    }
}

fn take<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(item: T, source: &Source) -> Option<Preview> {
    let (tx, rx) = mpsc::channel();
    let (format, white) = (source.format(), source.white().unwrap_or(1.0));
    let settings = Settings::new(
        item,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        format,
        (tx, white),
    );
    let control = Thumb::start_free_threaded(settings).ok()?;
    let preview = rx.recv_timeout(Duration::from_millis(1500)).ok();
    let _ = control.stop();
    preview
}
