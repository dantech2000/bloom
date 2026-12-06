//! How long an MPEG transport stream plays, from its time stamps: the
//! first one of the file and the last one. A smaller copy of a film comes
//! from the server as one answer with no length (`download_quality`), and
//! an answer the server cut short ends like a whole one. The length says
//! which it is.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const PACKET: usize = 188;
/// How much of each end of the file is read. A picture stream has a time
/// stamp at each frame, so a few packets hold one; this much is a margin.
const WINDOW: u64 = PACKET as u64 * 22_000;
/// A time stamp has 33 bits and starts again after 26.5 hours.
const WRAP: u64 = 1 << 33;
const TICKS_PER_SECOND: f64 = 90_000.;

/// The presentation time stamp of a packet that starts a picture or sound
/// packet (PES) and has one.
fn pts(packet: &[u8]) -> Option<u64> {
    if packet.len() < PACKET || packet[0] != 0x47 || packet[1] & 0x40 == 0 {
        return None;
    }
    let payload = match (packet[3] >> 4) & 0b11 {
        0b01 => 4,
        // An adaptation field first: its length, then the payload.
        0b11 => 5 + packet[4] as usize,
        _ => return None,
    };
    let pes = packet.get(payload..)?;
    let (video, audio) = (0xE0..=0xEF, 0xC0..=0xDF);
    if pes.len() < 14 || pes[..3] != [0, 0, 1] || !(video.contains(&pes[3]) || audio.contains(&pes[3])) {
        return None;
    }
    // The flags say whether a PTS follows.
    if pes[7] & 0x80 == 0 {
        return None;
    }
    let b = &pes[9..14];
    Some(
        ((b[0] as u64 >> 1) & 0x07) << 30
            | (b[1] as u64) << 22
            | ((b[2] as u64) >> 1) << 15
            | (b[3] as u64) << 7
            | (b[4] as u64) >> 1,
    )
}

/// Reads up to `WINDOW` bytes from a place that is a whole number of packets.
fn window(file: &mut File, from: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(WINDOW).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The seconds between the first time stamp of the file and the last one.
/// None for a file with no time stamp at its start or its end (not a
/// transport stream, or empty).
pub fn duration_secs(path: &Path) -> io::Result<Option<f64>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let head = window(&mut file, 0)?;
    let Some(first) = head.chunks_exact(PACKET).find_map(pts) else {
        return Ok(None);
    };
    // The tail starts on a packet: packets count from the start of the file.
    let from = length.saturating_sub(WINDOW) / PACKET as u64 * PACKET as u64;
    let tail = if from == 0 { head } else { window(&mut file, from)? };
    // Pictures are not stored in the order they show: the latest stamp of
    // the tail is the end. One that is before the first is a wrap.
    let last = tail
        .chunks_exact(PACKET)
        .filter_map(pts)
        .map(|stamp| (stamp + WRAP - first) % WRAP)
        .filter(|ticks| *ticks < WRAP / 2)
        .max();
    Ok(last.map(|ticks| ticks as f64 / TICKS_PER_SECOND))
}

/// True when a file that plays `have` seconds is the whole of an item of
/// `runtime` seconds: the last pictures and a rounding of the server may
/// be missing, not more.
pub fn is_whole(have: f64, runtime: f64) -> bool {
    have >= runtime - (runtime * 0.02).max(3.)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A stream of `secs` seconds for a test: a time stamp at each
    /// second, and packets with none between them.
    pub(crate) fn stream(secs: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        for sec in 0..=secs {
            bytes.extend(packet(sec * 90_000, 0xE0, 0));
            for _ in 0..3 {
                bytes.extend(filler());
            }
        }
        bytes
    }

    /// A packet that starts a PES with this time stamp.
    fn packet(stamp: u64, stream: u8, adaptation: usize) -> Vec<u8> {
        let mut bytes = vec![0x47, 0x41, 0x00, if adaptation > 0 { 0x30 } else { 0x10 }];
        if adaptation > 0 {
            bytes.push(adaptation as u8 - 1);
            bytes.extend(std::iter::repeat_n(0xFF, adaptation - 1));
        }
        bytes.extend([0, 0, 1, stream, 0, 0, 0x80, 0x80, 5]);
        bytes.extend([
            0x21 | ((stamp >> 30) as u8 & 0x07) << 1,
            (stamp >> 22) as u8,
            ((stamp >> 15) as u8) << 1 | 1,
            (stamp >> 7) as u8,
            (stamp as u8) << 1 | 1,
        ]);
        bytes.resize(PACKET, 0xFF);
        bytes
    }

    /// A packet in the middle of a PES: no time stamp.
    fn filler() -> Vec<u8> {
        let mut bytes = vec![0x47, 0x01, 0x00, 0x10];
        bytes.resize(PACKET, 0xAB);
        bytes
    }

    fn file(name: &str, packets: &[Vec<u8>]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("bloom-ts-{}-{name}.ts", std::process::id()));
        let mut file = File::create(&path).unwrap();
        for packet in packets {
            file.write_all(packet).unwrap();
        }
        path
    }

    fn length(name: &str, packets: &[Vec<u8>]) -> Option<f64> {
        let path = file(name, packets);
        let secs = duration_secs(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        secs
    }

    #[test]
    fn a_time_stamp_is_read_with_and_without_an_adaptation_field() {
        for stamp in [0, 1, 90_000, 126_000, (1 << 33) - 1, 0x1_2345_6789] {
            assert_eq!(pts(&packet(stamp, 0xE0, 0)), Some(stamp));
            assert_eq!(pts(&packet(stamp, 0xC0, 8)), Some(stamp));
        }
        assert_eq!(pts(&filler()), None);
        // Another kind of stream (0xBD, private data), and a short slice.
        assert_eq!(pts(&packet(5, 0xBD, 0)), None);
        assert_eq!(pts(&[0x47, 0x40]), None);
        // An adaptation field as long as the packet leaves no payload.
        let mut full = packet(5, 0xE0, 0);
        (full[3], full[4]) = (0x30, 183);
        assert_eq!(pts(&full), None);
    }

    #[test]
    fn the_length_is_from_the_first_stamp_to_the_latest_of_the_end() {
        // Starts at 1.4 s, as ffmpeg writes; the pictures of the end are
        // not in the order they show.
        let start = 126_000;
        let mut packets = vec![filler(), packet(start, 0xE0, 0)];
        packets.extend((0..50).map(|_| filler()));
        packets.extend([packet(start + 90_000 * 20, 0xE0, 4), packet(start + 90_000 * 19, 0xE0, 0), filler()]);
        assert_eq!(length("plain", &packets), Some(20.));
        // A file longer than both windows: the middle is not read.
        let mut long = vec![packet(start, 0xE0, 0)];
        long.extend((0..50_000).map(|_| filler()));
        long.push(packet(start + 90_000 * 600, 0xC0, 0));
        assert_eq!(length("long", &long), Some(600.));
        // The last bytes of a file that was cut are not a whole packet.
        let mut cut = packets.clone();
        cut.push(filler()[..100].to_vec());
        assert_eq!(length("cut", &cut), Some(20.));
    }

    #[test]
    fn a_stamp_that_started_again_counts_on() {
        let first = WRAP - 90_000 * 5;
        assert_eq!(length("wrap", &[packet(first, 0xE0, 0), filler(), packet(90_000 * 10, 0xE0, 0)]), Some(15.));
    }

    #[test]
    fn a_file_with_no_stamp_has_no_length() {
        assert_eq!(length("empty", &[]), None);
        assert_eq!(length("filler", &[filler(), filler()]), None);
        assert_eq!(length("text", &[b"not a transport stream at all".to_vec()]), None);
    }

    #[test]
    fn a_file_is_whole_when_only_its_last_moments_can_be_missing() {
        assert!(is_whole(20., 20.023));
        assert!(is_whole(17.1, 20.));
        assert!(!is_whole(16.9, 20.));
        // Two hours: 2 % is 144 s.
        assert!(is_whole(7100., 7200.));
        assert!(!is_whole(7000., 7200.));
        assert!(!is_whole(0., 7200.));
    }

    /// A real answer of a Jellyfin 12.4 server (Sintel's 20 s test clip at
    /// 420 kbps), when the file is there: `BLOOM_TS_SAMPLE=<path>`.
    #[test]
    fn a_real_transcode_has_its_length() {
        let Ok(path) = std::env::var("BLOOM_TS_SAMPLE") else {
            return;
        };
        let secs = duration_secs(Path::new(&path)).unwrap().expect("time stamps");
        assert!((19.5..20.5).contains(&secs), "{secs}");
        assert!(is_whole(secs, 20.023));
        // The same answer cut at a third of its bytes is not the whole film.
        let bytes = std::fs::read(&path).unwrap();
        let cut = std::env::temp_dir().join(format!("bloom-ts-{}-cut.ts", std::process::id()));
        std::fs::write(&cut, &bytes[..bytes.len() / 3]).unwrap();
        let part = duration_secs(&cut).unwrap().expect("time stamps");
        std::fs::remove_file(cut).unwrap();
        assert!(part < 10. && !is_whole(part, 20.023), "{part}");
    }
}
