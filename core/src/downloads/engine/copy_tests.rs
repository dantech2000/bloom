// SPDX-License-Identifier: AGPL-3.0-or-later
//! The download of a smaller copy against a server that plays a script:
//! it sends a transport stream of a length the test names, whole or cut,
//! fast or slow, and keeps what it was asked.

use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    sync::Mutex,
};

use super::tests::{open_for, options, temp_dir, wait_for, wait_state};
use super::*;
use crate::downloads::test_http::Request;

/// The film of the tests: 100 seconds at 20 Mbps.
const RUNTIME_SECS: u64 = 100;
const SMALL: u64 = 720_000;

/// One answer to a request for the copy.
#[derive(Clone, Copy)]
struct Answer {
    /// The seconds of film it sends.
    secs: u64,
    /// It sends the start and then nothing more, for as long as the
    /// test's server lives: a test can stop the download on its way.
    held: bool,
}

const WHOLE: Answer = Answer { secs: RUNTIME_SECS, held: false };
const CUT: Answer = Answer { secs: 40, held: false };
const HELD: Answer = Answer { secs: RUNTIME_SECS, held: true };

#[derive(Default)]
struct Seen {
    /// The query of each request for the copy.
    copies: Vec<String>,
    /// The query of each request that ends a conversion.
    ended: Vec<String>,
    /// Requests for the file as it is.
    files: usize,
}

struct Server {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    /// Ends the wait of a held answer when the server goes.
    _release: std::sync::mpsc::Sender<()>,
}

impl Server {
    /// `script`: the answers to the requests for the copy, in order; the
    /// last one repeats. `bitrate` is the file's own; `may_convert` the
    /// policy of the user.
    fn start(script: &[Answer], bitrate: u64, may_convert: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let script = Arc::new(Mutex::new(script.to_vec()));
        let shared = seen.clone();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = Arc::new(Mutex::new(hold));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, script, hold) = (shared.clone(), script.clone(), hold.clone());
                thread::spawn(move || serve(stream, seen, script, hold, bitrate, may_convert));
            }
        });
        Self { port, seen, _release: release }
    }

    fn client(&self) -> Client {
        Client::new(&format!("http://127.0.0.1:{}", self.port), "device-under-test")
            .with_session("token-under-test", "user-under-test")
    }

    fn engine(&self, dir: PathBuf) -> Engine {
        open_for(self.client(), dir, options())
    }

    fn copies(&self) -> Vec<String> {
        self.seen.lock().unwrap().copies.clone()
    }

    fn ended(&self) -> Vec<String> {
        self.seen.lock().unwrap().ended.clone()
    }

    fn files(&self) -> usize {
        self.seen.lock().unwrap().files
    }
}

fn serve(
    mut stream: TcpStream,
    seen: Arc<Mutex<Seen>>,
    script: Arc<Mutex<Vec<Answer>>>,
    hold: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    bitrate: u64,
    may_convert: bool,
) {
    let Some(request) = Request::read(&mut stream) else { return };
    let path = request.path().to_string();
    let query = request.line().split_whitespace().nth(1).and_then(|t| t.split_once('?')).map_or("", |(_, q)| q).to_string();
    let reply = |stream: &mut TcpStream, status: &str, body: &[u8]| {
        let _ = write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
        let _ = stream.write_all(body);
    };
    if path.ends_with("/stream.ts") {
        seen.lock().unwrap().copies.push(query);
        let answer = {
            let mut script = script.lock().unwrap();
            if script.len() > 1 { script.remove(0) } else { script[0] }
        };
        // As the server sends a copy: no length, and the end of the
        // connection is the end of the body, cut or not.
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: video/mp2t\r\n\r\n");
        let body = crate::ts::tests::stream(answer.secs);
        if answer.held {
            let _ = stream.write_all(&body[..body.len() / 4]);
            let _ = stream.flush();
            // Until the test ends (the sender goes with its server).
            let _ = hold.lock().unwrap().recv();
            return;
        }
        let _ = stream.write_all(&body);
    } else if path == "/Videos/ActiveEncodings" {
        seen.lock().unwrap().ended.push(query);
        reply(&mut stream, "204 No Content", b"");
    } else if path.ends_with("/Download") {
        seen.lock().unwrap().files += 1;
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: \"f\"\r\nContent-Length: 5000\r\n\r\n");
        let _ = stream.write_all(&[7u8; 5000]);
    } else if path == "/Users/Me" {
        let body = serde_json::json!({ "Policy": { "EnableVideoPlaybackTranscoding": may_convert } });
        reply(&mut stream, "200 OK", body.to_string().as_bytes());
    } else if path.starts_with("/Items/") {
        let id = path.trim_start_matches("/Items/").to_string();
        let body = serde_json::json!({
            "Id": id, "Name": "Test film", "Type": "Movie", "RunTimeTicks": RUNTIME_SECS * 10_000_000,
            "MediaSources": [{
                "Id": id, "Size": 5000, "Container": "mkv", "Bitrate": bitrate,
                "MediaStreams": [{ "Type": "Video", "Codec": "h264" }],
            }],
            "ImageTags": {},
        });
        reply(&mut stream, "200 OK", body.to_string().as_bytes());
    } else if path.starts_with("/MediaSegments/") {
        reply(&mut stream, "200 OK", br#"{"Items":[]}"#);
    } else {
        reply(&mut stream, "404 Not Found", b"");
    }
}

fn film(id: &str) -> Item {
    Item { id: id.into(), name: "Hint name".into(), kind: "Movie".into(), ..Default::default() }
}

fn value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').filter_map(|pair| pair.split_once('=')).find(|(name, _)| *name == key).map(|(_, value)| value)
}

/// The size of the settings makes a copy: the request is the one of
/// `download_quality`, the file is a transport stream under its own
/// name, and the entry has the size that came.
#[test]
fn a_file_over_the_size_comes_as_a_copy() {
    let server = Server::start(&[WHOLE], 20_000_000, true);
    let dir = temp_dir("whole");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film1"), None, Some(SMALL)).unwrap();
    let entry = wait_state(&engine, "film1", EntryState::Done);
    let bytes = crate::ts::tests::stream(RUNTIME_SECS).len() as u64;
    assert_eq!((entry.file.as_deref(), entry.total, entry.done, entry.quality), (Some("video.ts"), Some(bytes), bytes, Some(SMALL)));
    let path = engine.local_path("film1").expect("the copy");
    assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
    assert!(!dir.join("server1/film1/video.ts.part").exists());
    let copies = server.copies();
    assert_eq!((copies.len(), server.files()), (1, 0));
    assert_eq!(value(&copies[0], "videoBitRate"), Some("624000"));
    assert_eq!((value(&copies[0], "maxWidth"), value(&copies[0], "maxHeight")), (Some("854"), Some("480")));
    assert_eq!((value(&copies[0], "context"), value(&copies[0], "deviceId")), (Some("Static"), Some("device-under-test")));
    // A conversion that ended by itself is not ended again.
    assert!(server.ended().is_empty());
    let _ = fs::remove_dir_all(dir);
}

/// An answer the server cut short ends like a whole one. The time stamps
/// say it is 40 seconds of 100: the copy is asked for again, from its
/// start, and the short file never gets the name of the copy.
#[test]
fn a_copy_the_server_cut_short_is_asked_for_again() {
    let server = Server::start(&[CUT, WHOLE], 20_000_000, true);
    let dir = temp_dir("cut");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film2"), None, Some(SMALL)).unwrap();
    let entry = wait_state(&engine, "film2", EntryState::Done);
    assert_eq!(entry.done, crate::ts::tests::stream(RUNTIME_SECS).len() as u64);
    let copies = server.copies();
    assert_eq!(copies.len(), 2);
    assert_ne!(value(&copies[0], "playSessionId"), value(&copies[1], "playSessionId"));
    let _ = fs::remove_dir_all(dir);
}

/// A server that cuts every answer short: the download fails with the
/// word for it, after its tries, and no file passes for the film.
#[test]
fn a_copy_that_never_comes_whole_fails() {
    let server = Server::start(&[CUT], 20_000_000, true);
    let dir = temp_dir("never");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film3"), None, Some(SMALL)).unwrap();
    let entry = wait_state(&engine, "film3", EntryState::Failed);
    assert_eq!(entry.error.as_deref(), Some("The server stopped before the end of the film"));
    assert_eq!(server.copies().len(), ATTEMPTS as usize);
    assert!(engine.local_path("film3").is_none());
    assert!(!dir.join("server1/film3/video.ts").exists() && !dir.join("server1/film3/video.ts.part").exists());
    let _ = fs::remove_dir_all(dir);
}

/// A pause ends the server's conversion, by the id of its request, and
/// keeps nothing of the copy. "Resume" asks for the copy anew.
#[test]
fn a_pause_ends_the_conversion_and_a_resume_starts_again() {
    let server = Server::start(&[HELD, WHOLE], 20_000_000, true);
    let dir = temp_dir("pause");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film4"), None, Some(SMALL)).unwrap();
    wait_for("the first bytes", || engine.entry("film4").is_some_and(|e| e.done > 2000));
    // On its way the entry shows its part of the estimate.
    let estimate = crate::download_quality::copy_bytes(SMALL, RUNTIME_SECS as i64);
    assert_eq!(engine.entry("film4").unwrap().total, Some(estimate));
    engine.cancel("film4");
    // Nothing of the copy is kept, and the entry says so.
    assert_eq!(wait_state(&engine, "film4", EntryState::Paused).done, 0);
    wait_for("the end of the conversion", || !server.ended().is_empty());
    let first = server.copies()[0].clone();
    assert_eq!(value(&server.ended()[0], "playSessionId"), value(&first, "playSessionId"));
    assert_eq!(value(&server.ended()[0], "deviceId"), Some("device-under-test"));
    assert!(!dir.join("server1/film4/video.ts.part").exists());
    engine.resume("film4");
    let entry = wait_state(&engine, "film4", EntryState::Done);
    assert_eq!(entry.done, crate::ts::tests::stream(RUNTIME_SECS).len() as u64);
    assert_eq!(server.copies().len(), 2);
    let _ = fs::remove_dir_all(dir);
}

/// A removal on the way ends the conversion too, and the folder goes.
#[test]
fn a_removal_on_the_way_ends_the_conversion() {
    let server = Server::start(&[HELD], 20_000_000, true);
    let dir = temp_dir("remove");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film5"), None, Some(SMALL)).unwrap();
    wait_for("the first bytes", || engine.entry("film5").is_some_and(|e| e.done > 2000));
    engine.remove("film5");
    wait_for("the end of the conversion", || !server.ended().is_empty());
    wait_for("the folder to go", || !dir.join("server1/film5").exists());
    assert!(engine.entry("film5").is_none());
    let _ = fs::remove_dir_all(dir);
}

/// A file at or under the size, and a user the server lets convert no
/// picture, get the file as it is: no request for a copy.
#[test]
fn a_small_file_and_a_user_who_may_not_convert_get_the_file() {
    for (name, bitrate, may_convert) in [("small", 500_000, true), ("policy", 20_000_000, false)] {
        let server = Server::start(&[WHOLE], bitrate, may_convert);
        let dir = temp_dir(name);
        let engine = server.engine(dir.clone());
        engine.add_sized(&film("film6"), None, Some(SMALL)).unwrap();
        let entry = wait_state(&engine, "film6", EntryState::Done);
        assert_eq!((entry.file.as_deref(), entry.total), (Some("video.mkv"), Some(5000)), "{name}");
        assert_eq!((server.copies().len(), server.files()), (0, 1), "{name}");
        let _ = fs::remove_dir_all(dir);
    }
}

/// A copy on the disk with no entry (the index was lost) gets its entry
/// back as done: the file's own size on the server is not the copy's.
#[test]
fn a_copy_with_no_entry_is_done_again() {
    let server = Server::start(&[WHOLE], 20_000_000, true);
    let dir = temp_dir("adopt");
    let engine = server.engine(dir.clone());
    engine.add_sized(&film("film7"), None, Some(SMALL)).unwrap();
    let done = wait_state(&engine, "film7", EntryState::Done);
    drop(engine);
    fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    let again = server.engine(dir.clone());
    wait_for("the entry", || again.entry("film7").is_some());
    let entry = again.entry("film7").unwrap();
    assert_eq!((entry.state, entry.done, entry.total, entry.quality), (EntryState::Done, done.done, done.total, Some(SMALL)));
    assert_eq!(server.copies().len(), 1);
    let _ = fs::remove_dir_all(dir);
}
