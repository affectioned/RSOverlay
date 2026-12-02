//! One PipeWire video stream (a shared screen or window) read into a
//! [`FrameSlot`]. Needs libpipewire (cargo feature `pipewire`).
//!
//! Two ways frames arrive, negotiated per stream:
//!
//! - **DMA-BUF** (zero-copy). When the GPU can import DMA-BUFs (`dma` is
//!   `Some`, see `crate::dmabuf`), the stream is offered each pixel layout
//!   with the list of DRM format modifiers the GPU can sample. If the
//!   compositor picks one, its buffers are GPU memory; each frame's
//!   descriptor is duplicated and handed to the render thread, which
//!   imports it into Vulkan. Nothing is copied here.
//! - **Shared memory**. The plain offer (no modifier) is always the last
//!   one in the list: a compositor that can't do DMA-BUF, or a GPU that
//!   can't import it, lands here. Each frame is copied (stride removed,
//!   channels put in BGRA order) into the slot; the render thread uploads
//!   it. If DMA-BUF imports keep failing, the render thread asks (through
//!   the slot) and this stream renegotiates down to shared memory.

use crate::dmabuf::{self, CapturePath, DmaCaps, ShmWhy};
use crate::frames::{convert_frame, DmaFrame, FrameSlot, PixelFormat};
use anyhow::{anyhow, Result};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::buffer::DataType;
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};

/// `SPA_VIDEO_FLAG_MODIFIER` (spa/param/video/raw.h): the negotiated
/// format carries a DRM modifier. The `pipewire` crate only names it behind
/// its `v0_3_65` feature, which would raise the libpipewire needed to build.
const VIDEO_FLAG_MODIFIER: u32 = 1 << 2;
use pw::spa::pod::Pod;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// `SPA_DATA_DmaBuf` is 3; `dataType` is a bit mask of the types.
const DATA_TYPE_DMABUF_MASK: i32 = 1 << 3;

struct State {
    format: VideoInfoRaw,
    slot: Arc<FrameSlot>,
    max: (usize, usize),
    /// DMA-BUFs were offered (and not given up on yet).
    offered_dma: bool,
    /// The negotiated format carries a modifier: buffers are DMA-BUFs.
    dma_format: bool,
    /// What was last reported to the slot and the log.
    reported: Option<CapturePath>,
    /// The shared-memory-only offer, kept for the fall-back.
    plain: Vec<u8>,
}

impl State {
    fn report(&mut self, p: CapturePath) {
        if self.reported != Some(p) {
            self.reported = Some(p);
            self.slot.set_path(p);
            tracing::info!("capture: frames now arrive by {}", p.describe());
        }
    }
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

fn video_format(f: PixelFormat) -> VideoFormat {
    match f {
        PixelFormat::Bgrx => VideoFormat::BGRx,
        PixelFormat::Bgra => VideoFormat::BGRA,
        PixelFormat::Rgbx => VideoFormat::RGBx,
        PixelFormat::Rgba => VideoFormat::RGBA,
    }
}

/// Implicit sync: a DMA-BUF polls readable once the GPU work that writes
/// it has finished. Waits at most `ms`; whatever happens the frame is
/// handed over (a late one shows a torn frame at worst, and the next
/// frame fixes it).
fn wait_for_writer(fd: BorrowedFd<'_>, ms: i32) {
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut p, 1, ms) };
}

fn serialize(obj: spa::pod::Object) -> Result<Vec<u8>> {
    let bytes = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map_err(|e| anyhow!("building a stream parameter: {e:?}"))?
        .0
        .into_inner();
    Ok(bytes)
}

/// A format we accept: 4-byte RGB layouts, any size, any rate. With
/// `Some((format, modifiers))` exactly that layout, and only those DRM
/// modifiers (a DMA-BUF offer); with `None` any of the four, no modifier
/// (shared memory).
fn enum_format(dma: Option<(PixelFormat, &[u64])>) -> Result<Vec<u8>> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    let mut properties = vec![
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
    ];
    match dma {
        Some((format, modifiers)) => {
            properties.push(spa::pod::property!(FormatProperties::VideoFormat, Id, video_format(format)));
            let Some(&first) = modifiers.first() else { return Err(anyhow!("a DMA-BUF offer without modifiers")) };
            // Mandatory: a producer without one of these doesn't match
            // this offer at all (the plain offer after it does).
            properties.push(spa::pod::Property {
                key: FormatProperties::VideoModifier.as_raw(),
                flags: spa::pod::PropertyFlags::MANDATORY,
                value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Long(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Enum { default: first as i64, alternatives: modifiers.iter().map(|m| *m as i64).collect() },
                ))),
            });
        }
        None => properties.push(spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        )),
    }
    properties.push(spa::pod::property!(
        FormatProperties::VideoSize,
        Choice,
        Range,
        Rectangle,
        spa::utils::Rectangle { width: 1920, height: 1080 },
        spa::utils::Rectangle { width: 1, height: 1 },
        spa::utils::Rectangle { width: 16384, height: 16384 }
    ));
    properties.push(spa::pod::property!(
        FormatProperties::VideoFramerate,
        Choice,
        Range,
        Fraction,
        spa::utils::Fraction { num: 60, denom: 1 },
        spa::utils::Fraction { num: 0, denom: 1 },
        spa::utils::Fraction { num: 1000, denom: 1 }
    ));
    serialize(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties,
    })
}

/// The buffer requirements once a modifier was agreed on: DMA-BUFs only,
/// one memory block (single-plane modifiers only are offered).
fn dma_buffers() -> Result<Vec<u8>> {
    let int = |key: u32, v: i32| spa::pod::Property { key, flags: spa::pod::PropertyFlags::empty(), value: spa::pod::Value::Int(v) };
    serialize(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            spa::pod::Property {
                key: spa::sys::SPA_PARAM_BUFFERS_buffers,
                flags: spa::pod::PropertyFlags::empty(),
                value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Range { default: 8, min: 2, max: 16 },
                ))),
            },
            int(spa::sys::SPA_PARAM_BUFFERS_blocks, 1),
            int(spa::sys::SPA_PARAM_BUFFERS_dataType, DATA_TYPE_DMABUF_MASK),
        ],
    })
}

/// Run the stream on this thread until `stop` is set or the stream ends.
/// `dma`: the GPU's importable formats and modifiers, when DMA-BUFs may be
/// asked for.
pub fn run(fd: OwnedFd, node: u32, slot: Arc<FrameSlot>, stop: Arc<AtomicBool>, max: (usize, usize), dma: Option<DmaCaps>) -> Result<()> {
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

    let plain = enum_format(None)?;
    // DMA-BUF offers first (one per layout, each with its modifiers), the
    // shared-memory offer last.
    let mut offers: Vec<Vec<u8>> = Vec::new();
    if let Some(caps) = &dma {
        for (format, modifiers) in &caps.formats {
            offers.push(enum_format(Some((*format, modifiers)))?);
        }
    }
    let offered_dma = !offers.is_empty();
    offers.push(plain.clone());

    let ended = slot.clone();
    let _listener = stream
        .add_local_listener_with_user_data(State { format: Default::default(), slot, max, offered_dma, dma_format: false, reported: None, plain })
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
        .param_changed(|stream, st, id, param| {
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
                let modifier = st.format.modifier();
                st.dma_format = st.format.flags().bits() & VIDEO_FLAG_MODIFIER != 0 && modifier != dmabuf::DRM_FORMAT_MOD_INVALID;
                tracing::info!("capture: stream is {}x{} {:?}, modifier {}", s.width, s.height, st.format.format(), if st.dma_format { format!("{modifier:#x}") } else { "none".into() });
                if st.dma_format {
                    // Say we want DMA-BUFs for it, and nothing else.
                    match dma_buffers() {
                        Ok(bytes) => {
                            if let Some(pod) = Pod::from_bytes(&bytes) {
                                if let Err(e) = stream.update_params(&mut [pod]) {
                                    tracing::warn!("capture: buffer request: {e}");
                                }
                            }
                        }
                        Err(e) => tracing::warn!("capture: {e:#}"),
                    }
                }
            }
        })
        .process(|stream, st| {
            // The render thread gave up on DMA-BUF imports: offer memory
            // only from now on (the stream renegotiates, then sends
            // memory buffers).
            if st.offered_dma && st.slot.dmabuf_disabled() {
                st.offered_dma = false;
                st.report(CapturePath::Shm(ShmWhy::ImportFailed));
                if let Some(pod) = Pod::from_bytes(&st.plain) {
                    if let Err(e) = stream.update_params(&mut [pod]) {
                        tracing::warn!("capture: falling back to shared memory: {e}");
                    }
                }
            }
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
            if data.type_() == DataType::DmaBuf {
                // Frames from a stream we've since asked to send memory
                // are in flight for a moment: drop them.
                if !st.offered_dma || !st.dma_format || !dmabuf::plane_is_sane(w as u32, h as u32, stride as u32) {
                    return;
                }
                // SAFETY: PipeWire keeps this descriptor open while the
                // buffer is dequeued; the duplicate is ours.
                let Ok(dup) = (unsafe { BorrowedFd::borrow_raw(data.fd()) }).try_clone_to_owned() else { return };
                wait_for_writer(std::os::fd::AsFd::as_fd(&dup), 30);
                st.report(CapturePath::DmaBuf);
                st.slot.publish_dma(DmaFrame { fd: dup, format, width: w as u32, height: h as u32, offset: offset as u32, stride: stride as u32, modifier: st.format.modifier() });
                return;
            }
            // Memory buffers: either the plain offer was taken, or the
            // compositor couldn't give us a DMA-BUF.
            if st.offered_dma {
                st.report(CapturePath::Shm(ShmWhy::ProducerSendsMemory));
            }
            let Some(bytes) = data.data() else { return };
            let bytes = &bytes[offset.min(bytes.len())..];
            let max = st.max;
            st.slot.publish(|dst| convert_frame(bytes, stride, w, h, format, max, dst));
        })
        .register()?;

    let mut params: Vec<&Pod> = Vec::with_capacity(offers.len());
    for o in &offers {
        params.push(Pod::from_bytes(o).ok_or_else(|| anyhow!("malformed format request"))?);
    }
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
