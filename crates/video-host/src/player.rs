// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GStreamer's player as the host's loop plays with it (`arke_video::host::Player`).
//!
//! `playbin` picks the demuxer, the decoders and the sound sink (PulseAudio, PipeWire, ALSA:
//! what the desktop has); its picture goes to an `appsink` that asks for NV12 at no more than the
//! size Quick Look shows, and [`GstPlayer::tick`] copies the newest frame into the ring of frames
//! shared with Arke (`arke_video::ring`). GStreamer keeps time: the appsink hands a frame over
//! when it is due, and the sound plays on its own.
//!
//! Decoding is on the GPU where the system can (`hardware.rs` ranks its decoders first). Frames
//! still reach the appsink in system memory: a VA-API decoder hands them over at the video's
//! size and `playbin`'s converter scales them; behind NVDEC, CUDA scales them on the GPU first
//! (`cudaconvertscale`, when installed). VA's own scaler (`vapostproc`) isn't used: GStreamer
//! 1.24's aborts or hangs copying most frame sizes into system memory.
//!
//! A hardware decoder that fails (a broken driver: an error, the picture stopping or the video
//! ending early) is replaced by software for the rest of this host's life: the video loads again
//! and goes on where it was, so Quick Look neither falls back to its poster nor freezes.

use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_video::host::{Event, OpenError, OpenRequest, Opened, Player};
use arke_video::ring::{Color, Matrix, Writer};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_pbutils as gst_pbutils;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use parking_lot::Mutex;

use crate::hardware;

/// Longest a video may take to load before it counts as unplayable (Arke gives up on the host
/// after 15 s).
const LOAD_TIMEOUT: Duration = Duration::from_secs(10);
/// ... with a hardware decoder, before the host tries software instead (which may take
/// [`LOAD_TIMEOUT`] more).
const HARDWARE_LOAD_TIMEOUT: Duration = Duration::from_secs(4);
/// While it plays, a hardware decoder that gives no frame for this long counts as stuck (well
/// before Quick Look gives up on a video that makes no progress, after 5 s).
const HARDWARE_STALL: Duration = Duration::from_secs(2);
/// A hardware decoder whose video ends more than this before its length counts as failed (a
/// decoder that drops every frame lets the video run to its end at once).
const EARLY_END: f64 = 1.;

/// A video open in GStreamer.
pub(crate) struct GstPlayer {
    pipeline: Pipeline,
    /// What the pipeline loads, to load it again in software.
    uri: String,
    max: (u32, u32),
    duration: Option<f64>,
    /// The ring the frames go into; `None` for a file without a picture.
    ring: Option<Writer>,
    /// A frame written into a new ring, reported after the ring (`Resized`) is.
    held: Option<(usize, f64)>,
    playing: Cell<bool>,
    /// At the end: playing again starts over.
    ended: Cell<bool>,
    /// The last frame's position, for when GStreamer can't say.
    position: Cell<f64>,
    /// When the last frame came, or playing (re)started: a hardware decoder's stall is counted
    /// from it.
    shown_at: Cell<Instant>,
    /// The volume and muting asked for, for a pipeline loaded again.
    volume: Cell<f64>,
    muted: Cell<bool>,
    /// Events of the commands, for [`Player::events`].
    said: RefCell<Vec<Event>>,
    /// An error was reported: GStreamer often posts several for one failure.
    failed: bool,
}

/// The video decoder `playbin` picked.
#[derive(Clone)]
struct Decoder {
    /// Its factory's name (`vah264dec`, `avdec_h264`...).
    name: String,
    /// GStreamer's description of it (VA's names the GPU).
    description: String,
    hardware: bool,
    element: gst::glib::WeakRef<gst::Element>,
}

/// One `playbin` playing the video, with its picture's sink.
struct Pipeline {
    playbin: gst::Element,
    sink: gst_app::AppSink,
    bus: gst::Bus,
    /// Set when the appsink has a new preroll frame: the frame a seek while paused lands on.
    prerolled: Arc<AtomicBool>,
    /// Set from GStreamer's thread when the decoder is added.
    decoder: Arc<Mutex<Option<Decoder>>>,
}

/// Why a pipeline didn't load, and whether a hardware decoder was in it.
struct Failed {
    error: OpenError,
    hardware: bool,
}

impl Pipeline {
    /// A `playbin` for `uri`, its picture no larger than `max` (0: any).
    fn new(uri: &str, max: (u32, u32)) -> Result<Self, OpenError> {
        let playbin = gst::ElementFactory::make("playbin").build().map_err(|e| {
            OpenError::Unavailable(format!(
                "GStreamer's player (playbin, in its base plugins) is missing: {e}"
            ))
        })?;
        let (picture, sink, prerolled) = picture_sink(max)?;
        playbin.set_property("uri", uri);
        playbin.set_property("video-sink", &picture);
        let decoder = Arc::new(Mutex::new(None));
        let found = Arc::clone(&decoder);
        let picture = picture.downgrade();
        playbin.connect("deep-element-added", false, move |args| {
            let element = args.get(2).and_then(|a| a.get::<gst::Element>().ok())?;
            let factory = element.factory()?;
            let klass = factory.klass();
            if klass.contains("Decoder") && klass.contains("Video") {
                let plugin = factory.plugin_name();
                if plugin.as_deref() == Some("nvcodec")
                    && let Some(picture) = picture.upgrade()
                {
                    scale_in_cuda(&picture);
                }
                *found.lock() = Some(Decoder {
                    name: factory.name().to_string(),
                    description: factory.longname().to_owned(),
                    hardware: hardware::is_hardware(klass),
                    element: element.downgrade(),
                });
            }
            None
        });
        let bus = playbin
            .bus()
            .ok_or_else(|| OpenError::CantPlay("GStreamer's player has no bus".into()))?;
        Ok(Self {
            playbin,
            sink,
            bus,
            prerolled,
            decoder,
        })
    }

    /// Loads `uri` paused, with its first frame, waiting no longer than [`LOAD_TIMEOUT`] (or
    /// [`HARDWARE_LOAD_TIMEOUT`] with a hardware decoder).
    fn load(uri: &str, max: (u32, u32)) -> Result<Self, Failed> {
        let pipeline = Self::new(uri, max).map_err(|error| Failed {
            error,
            hardware: false,
        })?;
        let fail = |pipeline: Self, error: OpenError| {
            let hardware = pipeline.hardware();
            pipeline.discard();
            Err(Failed { error, hardware })
        };
        if pipeline.playbin.set_state(gst::State::Paused).is_err() {
            let error = pipeline.why_not();
            return fail(pipeline, error);
        }
        let started = Instant::now();
        loop {
            match pipeline.playbin.state(gst::ClockTime::from_mseconds(100)).0 {
                Ok(gst::StateChangeSuccess::Async) => {
                    let waited = started.elapsed();
                    if waited >= LOAD_TIMEOUT
                        || (waited >= HARDWARE_LOAD_TIMEOUT && pipeline.hardware())
                    {
                        let error = OpenError::CantPlay(format!(
                            "GStreamer took too long to load it ({})",
                            pipeline.decoder_name()
                        ));
                        return fail(pipeline, error);
                    }
                }
                Ok(_) => return Ok(pipeline),
                Err(_) => {
                    let error = pipeline.why_not();
                    return fail(pipeline, error);
                }
            }
        }
    }

    /// Why the video doesn't load: a decoder or demuxer GStreamer lacks (said with what it is,
    /// so the log names what to install), or GStreamer's own error.
    fn why_not(&self) -> OpenError {
        let (missing, error) = drain(&self.bus);
        OpenError::CantPlay(match (missing.is_empty(), error) {
            (false, _) => missing_text(&missing),
            (true, Some(error)) => error,
            (true, None) => "GStreamer can't play it".into(),
        })
    }

    /// Whether the video decodes on a GPU.
    fn hardware(&self) -> bool {
        self.decoder.lock().as_ref().is_some_and(|d| d.hardware)
    }

    fn decoder_name(&self) -> String {
        self.decoder
            .lock()
            .as_ref()
            .map_or_else(|| "no video decoder yet".to_owned(), |d| d.name.clone())
    }

    /// Says (in the debug log) which decoder plays the video, how its frames come out, and at
    /// what size they reach Arke.
    fn log_decoder(&self, width: u32, height: u32) {
        let Some(decoder) = self.decoder.lock().clone() else {
            return;
        };
        let output = decoder
            .element
            .upgrade()
            .and_then(|e| e.static_pad("src"))
            .and_then(|pad| pad.current_caps())
            .map_or_else(String::new, |caps| {
                let memory = caps
                    .features(0)
                    .map(ToString::to_string)
                    .filter(|f| !f.is_empty() && f != "memory:SystemMemory")
                    .unwrap_or_else(|| "system memory".to_owned());
                match gst_video::VideoInfo::from_caps(&caps) {
                    Ok(info) => format!(
                        ", {} x {} {} in {memory}",
                        info.width(),
                        info.height(),
                        info.format().to_str()
                    ),
                    Err(_) => format!(", in {memory}"),
                }
            });
        log::debug!(
            "video decoder: {} ({}, {}){output}; frames {width} x {height}",
            decoder.name,
            if decoder.hardware {
                "hardware"
            } else {
                "software"
            },
            decoder.description,
        );
    }

    /// Ends the pipeline on a thread of its own: a stuck decoder may never let it stop.
    fn discard(self) {
        // When no thread can start, the closure (and the pipeline) is dropped here instead.
        let _ = std::thread::Builder::new()
            .name("video-host-discard".into())
            .spawn(move || drop(self));
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

impl GstPlayer {
    /// Copies a sample's picture into the ring (a new ring when its size changed) and returns the
    /// slot and position to report.
    fn show(&mut self, sample: &gst::Sample) -> Option<(usize, f64)> {
        let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
        let buffer = sample.buffer()?;
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
        let position = stream_time(sample).unwrap_or_else(|| self.position());
        let (width, height) = (info.width(), info.height());
        self.shown_at.set(Instant::now());
        let resized = self
            .ring
            .as_ref()
            .is_none_or(|r| (r.layout().width, r.layout().height) != (width, height));
        if resized {
            match Writer::new(width, height) {
                Ok(ring) => self.ring = Some(ring),
                Err(err) => {
                    self.said.get_mut().push(Event::Error(format!(
                        "can't share frames of {width} x {height}: {err}"
                    )));
                    return None;
                }
            }
        }
        let ring = self.ring.as_mut()?;
        let strides = frame.plane_stride();
        let (Ok(y), Ok(cb_cr)) = (frame.plane_data(0), frame.plane_data(1)) else {
            return None;
        };
        let stride = |i: usize| {
            strides
                .get(i)
                .map_or(0, |&s| usize::try_from(s).unwrap_or(0))
        };
        let index = ring.write(position, color(&info), |mut planes| {
            planes.copy_from(y, stride(0), cb_cr, stride(1));
        })?;
        self.position.set(position);
        if resized {
            let handles = vec![ring.fd().as_raw_fd() as u64];
            self.said.get_mut().push(Event::Resized {
                width,
                height,
                handles,
            });
            self.held = Some((index, position));
            return None;
        }
        Some((index, position))
    }

    /// Moves to `seconds`, accurately (not to the keyframe before).
    fn seek_to(&self, seconds: f64) {
        let at = gst::ClockTime::from_seconds_f64(seconds.max(0.));
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
        if self.pipeline.playbin.seek_simple(flags, at).is_ok() {
            self.position.set(seconds.max(0.));
        }
        self.shown_at.set(Instant::now());
    }

    /// The hardware decoder failed (`why`): turns hardware decoding off, loads the video again
    /// in software and goes on from the last frame, as it was (playing or paused, its volume).
    /// False when the video wasn't decoded on a GPU, or loading it again failed (then said as an
    /// error).
    fn fall_back(&mut self, why: &str) -> bool {
        if !self.pipeline.hardware() || !hardware::enabled() {
            return false;
        }
        log::debug!(
            "video decoder {} failed ({why}); going on in software",
            self.pipeline.decoder_name()
        );
        hardware::disable();
        let at = self.position.get();
        let pipeline = match Pipeline::load(&self.uri, self.max) {
            Ok(pipeline) => pipeline,
            Err(failed) => {
                let text = match failed.error {
                    OpenError::CantPlay(text) | OpenError::Unavailable(text) => text,
                };
                self.failed = true;
                self.playing.set(false);
                self.said.get_mut().push(Event::Error(text));
                return false;
            }
        };
        std::mem::replace(&mut self.pipeline, pipeline).discard();
        let (width, height) = self
            .ring
            .as_ref()
            .map_or((0, 0), |r| (r.layout().width, r.layout().height));
        self.pipeline.log_decoder(width, height);
        self.pipeline
            .playbin
            .set_property("volume", self.volume.get());
        self.pipeline.playbin.set_property("mute", self.muted.get());
        if at > 0. {
            self.seek_to(at);
        }
        if self.playing.get() {
            let _ = self.pipeline.playbin.set_state(gst::State::Playing);
        }
        self.shown_at.set(Instant::now());
        true
    }
}

impl Player for GstPlayer {
    fn open(request: &OpenRequest<'_>) -> Result<(Self, Opened), OpenError> {
        crate::init().map_err(OpenError::Unavailable)?;
        hardware::prefer();
        let uri = crate::uri(request.path).map_err(OpenError::CantPlay)?;
        let max = (request.max_width, request.max_height);
        let pipeline = match Pipeline::load(&uri, max) {
            Ok(pipeline) => pipeline,
            Err(Failed {
                error,
                hardware: true,
            }) if hardware::enabled() => {
                log::debug!(
                    "the hardware decoder failed to load the video ({error:?}); trying software"
                );
                hardware::disable();
                Pipeline::load(&uri, max).map_err(|f| f.error)?
            }
            Err(failed) => return Err(failed.error),
        };
        let n_video = pipeline.playbin.property::<i32>("n-video");
        let n_audio = pipeline.playbin.property::<i32>("n-audio");
        let (missing, _) = drain(&pipeline.bus);
        // A picture it can't decode, with or without sound: as unplayable, so Quick Look keeps
        // the poster frame rather than play sound over nothing.
        if !missing.is_empty() && n_video == 0 {
            return Err(OpenError::CantPlay(missing_text(&missing)));
        }
        if n_video == 0 && n_audio == 0 {
            return Err(OpenError::CantPlay(
                "GStreamer finds nothing to play".into(),
            ));
        }
        let mut handles = Vec::new();
        let (mut width, mut height) = (0, 0);
        let mut ring = None;
        let caps = pipeline
            .sink
            .static_pad("sink")
            .and_then(|pad| pad.current_caps());
        if let Some(info) = caps.and_then(|c| gst_video::VideoInfo::from_caps(&c).ok()) {
            (width, height) = (info.width(), info.height());
            let writer = Writer::new(width, height)
                .map_err(|e| OpenError::CantPlay(format!("can't share frames: {e}")))?;
            handles.push(writer.fd().as_raw_fd() as u64);
            ring = Some(writer);
        }
        pipeline.log_decoder(width, height);
        let duration = pipeline
            .playbin
            .query_duration::<gst::ClockTime>()
            .map(gst::ClockTime::seconds_f64)
            .filter(|s| *s > 0.);
        let player = Self {
            pipeline,
            uri,
            max,
            duration,
            ring,
            held: None,
            playing: Cell::new(false),
            ended: Cell::new(false),
            position: Cell::new(0.),
            shown_at: Cell::new(Instant::now()),
            volume: Cell::new(1.),
            muted: Cell::new(false),
            said: RefCell::default(),
            failed: false,
        };
        let opened = Opened {
            width,
            height,
            duration,
            has_audio: n_audio > 0,
            handles,
            adapter_luid: 0,
        };
        Ok((player, opened))
    }

    fn play(&self) {
        if self.ended.replace(false) {
            self.seek_to(0.);
        }
        if self.pipeline.playbin.set_state(gst::State::Playing).is_ok() {
            self.playing.set(true);
            self.shown_at.set(Instant::now());
            self.said.borrow_mut().push(Event::Playing);
        }
    }

    fn pause(&self) {
        if self.pipeline.playbin.set_state(gst::State::Paused).is_ok() {
            self.playing.set(false);
            self.said.borrow_mut().push(Event::Paused);
        }
    }

    fn seek(&self, seconds: f64) {
        self.ended.set(false);
        self.seek_to(seconds);
    }

    fn set_volume(&self, level: f64) {
        let level = level.clamp(0., 1.);
        self.volume.set(level);
        self.pipeline.playbin.set_property("volume", level);
    }

    fn set_muted(&self, muted: bool) {
        self.muted.set(muted);
        self.pipeline.playbin.set_property("mute", muted);
    }

    fn playing(&self) -> bool {
        self.playing.get()
    }

    fn position(&self) -> f64 {
        self.pipeline
            .playbin
            .query_position::<gst::ClockTime>()
            .map_or_else(|| self.position.get(), gst::ClockTime::seconds_f64)
    }

    fn events(&mut self) -> Vec<Event> {
        let mut events = std::mem::take(self.said.get_mut());
        while let Some(message) = self.pipeline.bus.pop() {
            match message.view() {
                gst::MessageView::Eos(_) => {
                    // Where playback is, not the last frame: the sound may go on after the
                    // picture ends.
                    let at = self.position();
                    let early = self.duration.is_some_and(|d| at < d - EARLY_END);
                    if early && self.fall_back("the video ended early") {
                        continue;
                    }
                    // Paused at the end, so a seek from there doesn't play on by itself.
                    let _ = self.pipeline.playbin.set_state(gst::State::Paused);
                    self.playing.set(false);
                    self.ended.set(true);
                    events.push(Event::Ended);
                }
                gst::MessageView::Error(error) if !self.failed => {
                    let text = error_text(error);
                    if self.fall_back(&text) {
                        continue;
                    }
                    if !self.failed {
                        self.failed = true;
                        self.playing.set(false);
                        events.push(Event::Error(text));
                    }
                }
                _ => {}
            }
        }
        events.append(self.said.get_mut());
        events
    }

    fn tick(&mut self) -> Option<(usize, f64)> {
        if let Some(held) = self.held.take() {
            return Some(held);
        }
        // No frame for a while, though the picture hasn't ended (the sound may outlast it).
        if self.playing.get()
            && self.ring.is_some()
            && self.shown_at.get().elapsed() >= HARDWARE_STALL
            && !self.pipeline.sink.is_eos()
            && self.fall_back("no frame while playing")
        {
            return None;
        }
        let pipeline = &self.pipeline;
        let sample = if self.playing.get() {
            pipeline.prerolled.store(false, Ordering::Relaxed);
            // The newest due frame; older ones are late.
            std::iter::from_fn(|| pipeline.sink.try_pull_sample(gst::ClockTime::ZERO)).last()
        } else if pipeline.prerolled.swap(false, Ordering::AcqRel) {
            pipeline.sink.try_pull_preroll(gst::ClockTime::ZERO)
        } else {
            None
        }?;
        self.show(&sample)
    }
}

/// The sink the picture goes to: a bin around an appsink that takes NV12, no larger than `max`
/// (0: any), square pixels (the converter in playbin scales), each frame when it is due. The
/// flag is set when it has a new preroll frame.
fn picture_sink(
    max: (u32, u32),
) -> Result<(gst::Element, gst_app::AppSink, Arc<AtomicBool>), OpenError> {
    let limit = |max: u32| match max {
        0 => i32::MAX,
        max => i32::try_from(max).unwrap_or(i32::MAX),
    };
    let caps = gst_video::VideoCapsBuilder::new()
        .format(gst_video::VideoFormat::Nv12)
        .width_range(1..=limit(max.0))
        .height_range(1..=limit(max.1))
        .pixel_aspect_ratio(gst::Fraction::new(1, 1))
        .build();
    let prerolled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&prerolled);
    let sink = gst_app::AppSink::builder()
        .caps(&caps)
        .max_buffers(2)
        .drop(true)
        .sync(true)
        .callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_preroll(move |_| {
                    flag.store(true, Ordering::Release);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build();
    let bin = gst::Bin::with_name("arke-picture");
    let built = (|| {
        bin.add(&sink)?;
        let pad = sink
            .static_pad("sink")
            .ok_or_else(|| gst::glib::bool_error!("the appsink has no pad"))?;
        let ghost = gst::GhostPad::with_target(&pad)?;
        bin.add_pad(&ghost)
    })();
    built.map_err(|e| OpenError::CantPlay(format!("can't make the picture's sink: {e}")))?;
    Ok((bin.upcast(), sink, prerolled))
}

/// Behind NVDEC: puts CUDA's scaler and its copy to system memory in front of the appsink in
/// `picture` (the bin of [`picture_sink`]), so the decoder's frames stay on the GPU until they
/// are at Quick Look's size. Called as the decoder is added, before the bin is linked; without
/// those elements (or once linked) the bin stays as it is, and playbin's converter scales.
fn scale_in_cuda(picture: &gst::Element) {
    let Some(bin) = picture.downcast_ref::<gst::Bin>() else {
        return;
    };
    let Some(ghost) = bin
        .static_pad("sink")
        .and_then(|p| p.downcast::<gst::GhostPad>().ok())
    else {
        return;
    };
    if ghost.is_linked() || bin.by_name("arke-cuda-scale").is_some() {
        return;
    }
    let (Ok(scale), Ok(download)) = (
        gst::ElementFactory::make("cudaconvertscale")
            .name("arke-cuda-scale")
            .build(),
        gst::ElementFactory::make("cudadownload").build(),
    ) else {
        return;
    };
    let Some(target) = ghost.target() else {
        return;
    };
    let Some(scale_sink) = scale.static_pad("sink") else {
        return;
    };
    let Some(download_src) = download.static_pad("src") else {
        return;
    };
    if bin.add_many([&scale, &download]).is_err() {
        return;
    }
    let linked = ghost.set_target(None::<&gst::Pad>).is_ok()
        && scale.link(&download).is_ok()
        && download_src.link(&target).is_ok()
        && ghost.set_target(Some(&scale_sink)).is_ok();
    if linked {
        let _ = scale.sync_state_with_parent();
        let _ = download.sync_state_with_parent();
        log::debug!("frames scaled in CUDA before they leave the GPU");
    } else {
        // Back as it was.
        let _ = download_src.unlink(&target);
        let _ = ghost.set_target(Some(&target));
        let _ = bin.remove_many([&scale, &download]);
    }
}

/// The messages waiting on `bus`: what plugins were found missing, and the first error.
fn drain(bus: &gst::Bus) -> (Vec<String>, Option<String>) {
    let (mut missing, mut error) = (Vec::new(), None);
    while let Some(message) = bus.pop() {
        if let Ok(plugin) = gst_pbutils::MissingPluginMessage::parse(&message) {
            let what = plugin.description().to_string();
            if !missing.contains(&what) {
                missing.push(what);
            }
        } else if let gst::MessageView::Error(e) = message.view() {
            error.get_or_insert_with(|| error_text(e));
        }
    }
    (missing, error)
}

/// What to say when GStreamer lacks what plays a file: with Fedora's or Debian's packages that
/// have it (H.264's decoder isn't in Fedora's own repositories).
fn missing_text(missing: &[String]) -> String {
    format!(
        "GStreamer has no {} installed (gst-libav or the good, bad and ugly plugin sets have \
         most; on Fedora, RPM Fusion's gstreamer1-libav or openh264's \
         gstreamer1-plugin-openh264)",
        missing.join(", ")
    )
}

/// An error message's text, with GStreamer's detail when it gives one.
fn error_text(error: &gst::message::Error) -> String {
    match error.debug() {
        Some(debug) => format!("{} ({debug})", error.error()),
        None => error.error().to_string(),
    }
}

/// Where a sample lies in the video, in seconds.
fn stream_time(sample: &gst::Sample) -> Option<f64> {
    let pts = sample.buffer()?.pts()?;
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    segment.to_stream_time(pts).map(gst::ClockTime::seconds_f64)
}

/// The color space Arke converts a frame's YCbCr with.
fn color(info: &gst_video::VideoInfo) -> Color {
    let colorimetry = info.colorimetry();
    Color {
        matrix: match colorimetry.matrix() {
            gst_video::VideoColorMatrix::Bt709 => Matrix::Bt709,
            gst_video::VideoColorMatrix::Bt2020 => Matrix::Bt2020,
            _ => Matrix::Bt601,
        },
        full_range: colorimetry.range() == gst_video::VideoColorRange::Range0_255,
    }
}
