//! One PipeWire video stream (a shared screen or window) read into a
//! [`FrameSlot`]. Needs libpipewire (cargo feature `pipewire`).
//!
//! Frames arrive as shared-memory buffers: the format offered has no
//! modifier, which is how a compositor knows we can't take a dmabuf, so
//! it falls back to memfd / memptr. Each frame is copied (stride removed,
//! channels put in BGRA order) into the slot; the render thread uploads
//! it. Importing dmabufs straight into Vulkan would save the copy but
//! needs the driver's modifier list negotiated per GPU.

use crate::frames::{convert_frame, FrameSlot, PixelFormat};
use anyhow::{anyhow, Result};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::Pod;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct State {
    format: VideoInfoRaw,
    slot: Arc<FrameSlot>,
    max: (usize, usize),
}

/// Map what the stream negotiated to a pixel layout we can copy.
fn pixel_format(f: VideoFormat) -> Option<PixelFormat> {
    if f == VideoFormat::BGRx {
        Some(PixelFormat::Bgrx)
    } else if f == VideoFormat::BGRA {
        Some(PixelFormat::Bgra)
    } else if f == VideoFormat::RGBx {
        Some(PixelFormat::Rgbx)
    } else if f == VideoFormat::RGBA {
        Some(PixelFormat::Rgba)
    } else {
        None
    }
}

/// The format we accept: 4-byte RGB layouts, any size, any rate.
fn enum_format() -> Result<Vec<u8>> {
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(spa::param::format::FormatProperties::MediaType, Id, spa::param::format::MediaType::Video),
        spa::pod::property!(spa::param::format::FormatProperties::MediaSubtype, Id, spa::param::format::MediaSubtype::Raw),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle { width: 1920, height: 1080 },
            spa::utils::Rectangle { width: 1, height: 1 },
            spa::utils::Rectangle { width: 16384, height: 16384 }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 1000, denom: 1 }
        ),
    );
    let bytes = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map_err(|e| anyhow!("building the format request: {e:?}"))?
        .0
        .into_inner();
    Ok(bytes)
}

/// Run the stream on this thread until `stop` is set or the stream ends.
pub fn run(fd: OwnedFd, node: u32, slot: Arc<FrameSlot>, stop: Arc<AtomicBool>, max: (usize, usize)) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "RSOverlay capture",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let ended = slot.clone();
    let _listener = stream
        .add_local_listener_with_user_data(State { format: Default::default(), slot, max })
        .state_changed(move |_, _, old, new| {
            use pw::stream::StreamState;
            match new {
                StreamState::Error(e) => {
                    tracing::info!("capture: stream error: {e}");
                    ended.end();
                }
                StreamState::Unconnected if !matches!(old, StreamState::Unconnected) => ended.end(),
                _ => {}
            }
        })
        .param_changed(|_, st, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param) else { return };
            if media_type != spa::param::format::MediaType::Video || media_subtype != spa::param::format::MediaSubtype::Raw {
                return;
            }
            if st.format.parse(param).is_ok() {
                let s = st.format.size();
                tracing::info!("capture: stream is {}x{} {:?}", s.width, s.height, st.format.format());
            }
        })
        .process(|stream, st| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let Some(format) = pixel_format(st.format.format()) else { return };
            let size = st.format.size();
            let (w, h) = (size.width as usize, size.height as usize);
            let (offset, stride, used) = {
                let c = data.chunk();
                (c.offset() as usize, c.stride(), c.size() as usize)
            };
            if used == 0 || w == 0 || h == 0 {
                // A buffer with nothing new in it (cursor-only update).
                return;
            }
            let stride = if stride > 0 { stride as usize } else { w * 4 };
            let Some(bytes) = data.data() else { return };
            let bytes = &bytes[offset.min(bytes.len())..];
            let max = st.max;
            st.slot.publish(|dst| convert_frame(bytes, stride, w, h, format, max, dst));
        })
        .register()?;

    let bytes = enum_format()?;
    let mut params = [Pod::from_bytes(&bytes).ok_or_else(|| anyhow!("malformed format request"))?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    while !stop.load(Ordering::Relaxed) {
        mainloop.loop_().iterate(pw::loop_::Timeout::Finite(Duration::from_millis(50)));
        if stop.load(Ordering::Relaxed) {
            break;
        }
    }
    let _ = stream.disconnect();
    Ok(())
}
