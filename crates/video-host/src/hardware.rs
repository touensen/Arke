// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Which video decoders `playbin` picks: the GPU's where the system has them, software otherwise.
//!
//! `playbin` takes the decoder of the highest rank that can build the pipeline. The host raises
//! the hardware decoders it knows above the software ones (GStreamer's own advice: a rank above
//! `PRIMARY`), in this order:
//!
//! 1. the `va` plugin's (VA-API: Intel, AMD, and NVIDIA through its VA driver), the default
//!    device's before the others;
//! 2. `nvcodec`'s (NVDEC, NVIDIA's proprietary driver), after VA because starting CUDA makes the
//!    first video of a process take a second or two longer to open;
//! 3. the legacy `vaapi` plugin's, which GStreamer itself no longer ranks: it plays where the `va`
//!    plugin isn't installed.
//!
//! A plugin whose device doesn't work registers no decoders, so a system without a GPU decoder
//! decodes in software as before. A decoder that is registered but fails (a broken driver) is
//! the player's to notice (`player.rs`): it then calls [`disable`], and the video goes on in
//! software, as does every video after it in this host.
//!
//! Features named in `GST_PLUGIN_FEATURE_RANK` keep the rank given there, and
//! `ARKE_VIDEO_HARDWARE=0` turns hardware decoding off.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use gstreamer as gst;
use gstreamer::prelude::*;

/// Hardware decoding is off (asked, or a hardware decoder failed in this host).
static OFF: AtomicBool = AtomicBool::new(false);

/// Raises the hardware decoders' ranks, once; GStreamer must be started.
pub(crate) fn prefer() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("ARKE_VIDEO_HARDWARE").is_some_and(|v| v == "0") {
            log::debug!("hardware video decoding is off (ARKE_VIDEO_HARDWARE=0)");
            disable();
            return;
        }
        let pinned = std::env::var("GST_PLUGIN_FEATURE_RANK").unwrap_or_default();
        let pinned: Vec<&str> = pinned
            .split(',')
            .filter_map(|pair| pair.split(':').next())
            .map(str::trim)
            .collect();
        for factory in video_decoders() {
            let name = factory.name();
            if pinned.contains(&name.as_str()) {
                continue;
            }
            let plugin = factory.plugin_name().unwrap_or_default();
            if let Some(above) = preference(&plugin, &name, factory.klass()) {
                factory.set_rank(gst::Rank::PRIMARY + above);
            }
        }
    });
}

/// How far above `PRIMARY` a decoder ranks, if it is one of the hardware decoders above.
fn preference(plugin: &str, name: &str, klass: &str) -> Option<i32> {
    if !klass.contains("Hardware") {
        return None;
    }
    match plugin {
        // `vah264dec` is the default device's, `varenderD129h264dec` another GPU's.
        "va" if name.starts_with("varender") => Some(3),
        "va" => Some(4),
        "nvcodec" => Some(2),
        // Not `vaapidecodebin`, which brings its own post-processor.
        "vaapi" if name.ends_with("dec") => Some(1),
        _ => None,
    }
}

/// Turns hardware decoding off for the rest of this host's life: every hardware video decoder
/// gets rank `NONE`, which `playbin` never picks.
pub(crate) fn disable() {
    OFF.store(true, Ordering::Relaxed);
    for factory in video_decoders() {
        if factory.klass().contains("Hardware") {
            factory.set_rank(gst::Rank::NONE);
        }
    }
}

/// Whether a hardware decoder may still be picked.
pub(crate) fn enabled() -> bool {
    !OFF.load(Ordering::Relaxed)
}

/// Whether a decoder of this klass decodes on a GPU (GStreamer's "Hardware" in the klass).
pub(crate) fn is_hardware(klass: &str) -> bool {
    klass.contains("Hardware")
}

/// Every video decoder in GStreamer's registry.
fn video_decoders() -> Vec<gst::ElementFactory> {
    gst::Registry::get()
        .features(gst::ElementFactory::static_type())
        .into_iter()
        .filter_map(|feature| feature.downcast::<gst::ElementFactory>().ok())
        .filter(|factory| {
            let klass = factory.klass();
            klass.contains("Decoder") && klass.contains("Video")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VA first (the default device's before another GPU's), then NVDEC, then the legacy VA-API
    /// plugin's decoders; software decoders and post-processors are left alone.
    #[test]
    fn hardware_decoders_rank_in_order() {
        let hw = "Codec/Decoder/Video/Hardware";
        let ranks = [
            preference("va", "vah264dec", hw),
            preference("va", "varenderD129h264dec", hw),
            preference("nvcodec", "nvh264dec", hw),
            preference("vaapi", "vaapih264dec", hw),
        ];
        assert_eq!(ranks, [Some(4), Some(3), Some(2), Some(1)]);
        assert_eq!(preference("vaapi", "vaapidecodebin", hw), None);
        assert_eq!(
            preference("libav", "avdec_h264", "Codec/Decoder/Video"),
            None
        );
        assert_eq!(preference("v4l2codecs", "v4l2slh264dec", hw), None);
        assert!(is_hardware(hw));
        assert!(!is_hardware("Codec/Decoder/Video"));
    }
}
