//! A smaller copy of a film for a download: the server converts the file
//! to h264 and AAC under a bitrate and sends it as one transport stream
//! (`GET /Videos/{id}/stream.ts`, a progressive transcode). The answer has
//! no length and takes no range, so such a download starts again when it
//! stops; `ts::duration_secs` says at its end whether the copy is whole.

use crate::bitrate::{self, Rung};

/// The sizes a download offers, of the ladder of the quality menu.
const SIZES: [u64; 4] = [8_000_000, 4_000_000, 1_500_000, 720_000];

/// One size of a download.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// Bits per second; none for the file as it is.
    pub bitrate: Option<u64>,
    /// "Original", "1080p · 8 Mbps".
    pub label: String,
    /// The bytes it takes: the file's size, or the bitrate over the length.
    pub bytes: Option<u64>,
}

fn rung(bitrate: u64) -> Option<Rung> {
    bitrate::LADDER.iter().copied().find(|rung| rung.bitrate == bitrate)
}

/// True when a copy under `bitrate` is smaller than the file: a rung of
/// the ladder under the file's own bitrate is at or over it. A size at or
/// over the file downloads the file as it is.
pub fn is_smaller(bitrate: u64, source_bitrate: Option<u64>, video_codec: Option<&str>) -> bool {
    bitrate > 0 && bitrate::ladder(source_bitrate, video_codec).iter().any(|rung| rung.bitrate >= bitrate)
}

/// The bytes of `bitrate` over `secs` seconds.
pub fn estimate_bytes(bitrate: u64, secs: i64) -> u64 {
    (bitrate / 8).saturating_mul(secs.max(0).unsigned_abs())
}

/// About the bytes of a copy at `bitrate` that plays `secs` seconds. The
/// packets of a transport stream add a tenth (measured on 12.4: 2.03 MB
/// for 20 s at 720 kbps, 4.12 MB at 1.5 Mbps).
pub fn copy_bytes(bitrate: u64, secs: i64) -> u64 {
    estimate_bytes(bitrate, secs) / 10 * 11
}

/// What a download of a file can be: the file as it is, then the sizes
/// under its bitrate, largest first.
pub fn choices(source_bitrate: Option<u64>, video_codec: Option<&str>, secs: Option<i64>, size: Option<u64>) -> Vec<Choice> {
    let original = Choice {
        bitrate: None,
        label: "Original".to_string(),
        bytes: size.or_else(|| source_bitrate.zip(secs).map(|(bitrate, secs)| estimate_bytes(bitrate, secs))),
    };
    let smaller = SIZES
        .iter()
        .filter(|bitrate| is_smaller(**bitrate, source_bitrate, video_codec))
        .filter_map(|bitrate| rung(*bitrate))
        .map(|rung| Choice {
            bitrate: Some(rung.bitrate),
            label: format!("{} · {}", rung.height, rung.label),
            bytes: secs.map(|secs| copy_bytes(rung.bitrate, secs)),
        });
    std::iter::once(original).chain(smaller).collect()
}

/// An id for one request of a copy: the server ends its conversion by it.
pub fn play_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!("{:024x}{:08x}", nanos & 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF, COUNT.fetch_add(1, Ordering::Relaxed) as u32)
}

/// The most lines of the picture for a bitrate, as the ladder pairs them.
fn max_height(bitrate: u64) -> u32 {
    let name = bitrate::LADDER
        .iter()
        .rev()
        .find(|rung| rung.bitrate >= bitrate)
        .map_or("4K", |rung| rung.height);
    match name {
        "4K" => 2160,
        lines => lines.trim_end_matches('p').parse().unwrap_or(1080),
    }
}

/// The bits of the sound in a copy: stereo AAC.
fn audio_bitrate(bitrate: u64) -> u64 {
    match bitrate {
        b if b >= 8_000_000 => 192_000,
        b if b >= 1_500_000 => 128_000,
        _ => 96_000,
    }
}

/// The tracks the copy takes: a stream index of the server each. With no
/// audio index the server picks the user's; a subtitle is drawn into the
/// picture, as a transport stream of the server holds no text.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tracks {
    pub audio: Option<i64>,
    pub subtitle: Option<i64>,
}

/// The query of `GET /Videos/{id}/stream.ts` for a copy under `bitrate`.
/// `context=Static` tells the server the copy is for a file, not for a
/// player that waits.
pub fn stream_query(
    source_id: &str,
    device_id: &str,
    play_session_id: &str,
    bitrate: u64,
    tracks: Tracks,
) -> Vec<(&'static str, String)> {
    let audio = audio_bitrate(bitrate);
    let mut query = vec![
        ("static", "false".to_string()),
        ("mediaSourceId", source_id.to_string()),
        ("deviceId", device_id.to_string()),
        ("playSessionId", play_session_id.to_string()),
        ("context", "Static".to_string()),
        ("videoCodec", "h264".to_string()),
        ("audioCodec", "aac".to_string()),
        ("videoBitRate", bitrate.saturating_sub(audio).to_string()),
        ("audioBitRate", audio.to_string()),
        ("maxAudioChannels", "2".to_string()),
        // The server follows the height only with a width next to it
        // (measured on 12.4: maxHeight=480 alone gave 960x540, the size
        // its own table pairs with the bitrate).
        ("maxWidth", (max_height(bitrate) * 16).div_ceil(9).to_string()),
        ("maxHeight", max_height(bitrate).to_string()),
    ];
    if let Some(index) = tracks.audio.filter(|index| *index >= 0) {
        query.push(("audioStreamIndex", index.to_string()));
    }
    if let Some(index) = tracks.subtitle.filter(|index| *index >= 0) {
        query.push(("subtitleStreamIndex", index.to_string()));
        query.push(("subtitleMethod", "Encode".to_string()));
    }
    query
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sizes_are_those_under_the_bitrate_of_the_file() {
        let labels = |bitrate, codec| {
            choices(bitrate, codec, Some(3600), Some(9_000_000_000))
                .into_iter()
                .map(|choice| choice.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(Some(20_000_000), Some("h264")),
            ["Original", "1080p · 8 Mbps", "720p · 4 Mbps", "720p · 1.5 Mbps", "480p · 720 kbps"]
        );
        assert_eq!(labels(Some(5_000_000), Some("h264")), ["Original", "720p · 4 Mbps", "720p · 1.5 Mbps", "480p · 720 kbps"]);
        // hevc packs more into its bits: 6 Mbps of it is 9 as h264.
        assert_eq!(labels(Some(6_000_000), Some("hevc")).len(), 5);
        assert_eq!(labels(Some(700_000), Some("h264")), ["Original"]);
        // No bitrate known: every size.
        assert_eq!(labels(None, None).len(), 5);
    }

    #[test]
    fn a_size_has_its_bytes() {
        let list = choices(Some(20_000_000), Some("h264"), Some(3600), Some(9_000_000_000));
        assert_eq!(list[0], Choice { bitrate: None, label: "Original".into(), bytes: Some(9_000_000_000) });
        // A copy: its bitrate over its length, and a tenth for the packets.
        assert_eq!(list[1].bytes, Some(3_960_000_000));
        assert_eq!(list[4].bytes, Some(356_400_000));
        // With no size from the server, the original's is its bitrate over its length.
        assert_eq!(choices(Some(8_000_000), None, Some(100), None)[0].bytes, Some(100_000_000));
        assert_eq!(choices(None, None, None, None)[1].bytes, None);
    }

    #[test]
    fn a_size_at_or_over_the_file_is_the_file() {
        assert!(is_smaller(4_000_000, Some(20_000_000), Some("h264")));
        assert!(!is_smaller(4_000_000, Some(4_000_000), Some("h264")));
        assert!(!is_smaller(4_000_000, Some(2_600_000), Some("h264")));
        assert!(is_smaller(1_500_000, Some(2_600_000), Some("h264")));
        assert!(!is_smaller(0, Some(20_000_000), None));
        assert!(is_smaller(720_000, None, None));
    }

    #[test]
    fn the_query_asks_for_h264_and_stereo_under_the_bitrate() {
        let query = stream_query("src", "dev", "play", 4_000_000, Tracks::default());
        let value = |key: &str| query.iter().find(|(name, _)| *name == key).map(|(_, value)| value.as_str());
        assert_eq!(value("videoBitRate"), Some("3872000"));
        assert_eq!(value("audioBitRate"), Some("128000"));
        assert_eq!(value("maxHeight"), Some("720"));
        assert_eq!(value("context"), Some("Static"));
        assert_eq!(value("static"), Some("false"));
        assert_eq!((value("audioStreamIndex"), value("subtitleMethod")), (None, None));
        let sizes = [(8_000_000, "1920", "1080"), (1_500_000, "1280", "720"), (720_000, "854", "480"), (100_000_000, "3840", "2160")];
        for (bitrate, width, lines) in sizes {
            let query = stream_query("s", "d", "p", bitrate, Tracks::default());
            let value = |key: &str| query.iter().find(|(name, _)| *name == key).unwrap().1.clone();
            assert_eq!((value("maxWidth"), value("maxHeight")), (width.to_string(), lines.to_string()), "{bitrate}");
        }
        // The tracks of the page: the sound by its index, the subtitle drawn in.
        let query = stream_query("s", "d", "p", 720_000, Tracks { audio: Some(2), subtitle: Some(3) });
        let value = |key: &str| query.iter().find(|(name, _)| *name == key).map(|(_, value)| value.as_str());
        assert_eq!((value("audioStreamIndex"), value("subtitleStreamIndex"), value("subtitleMethod")), (Some("2"), Some("3"), Some("Encode")));
        assert_eq!(value("audioBitRate"), Some("96000"));
        // -1 is "off" in the app: no subtitle in the query.
        let query = stream_query("s", "d", "p", 720_000, Tracks { audio: None, subtitle: Some(-1) });
        assert!(!query.iter().any(|(name, _)| name.starts_with("subtitle")));
    }
}
