// SPDX-License-Identifier: AGPL-3.0-or-later
//! The download of a smaller copy (`download_quality`): the server
//! converts the file while it sends it, as one transport stream. The
//! answer has no length and takes no range, so a copy starts again when
//! it stops, and an answer the server cut short ends like a whole one:
//! the time stamps of the file say whether it is the whole film.

use super::*;
use crate::download_quality as quality;

/// One download of a copy under `bitrate`, from the request to the name
/// of the file. `file` is the name `meta.json` has for it.
pub(super) fn run(inner: &Arc<Inner>, job: &Job, agent: &ureq::Agent, item: &Value, file: &str, bitrate: u64) -> Result<(), Stop> {
    let Job { client, folder, cancel, options, item_id, source_id, .. } = job;
    let final_path = folder.join(file);
    let part = folder.join(format!("{file}.part"));
    // The copy has its name only when it is whole.
    if let Ok(meta) = fs::metadata(&final_path) {
        set_total(inner, job, Some(meta.len()));
        set_done(inner, job, meta.len(), 0.);
        return Ok(());
    }
    let runtime = item["RunTimeTicks"].as_f64().filter(|ticks| *ticks > 0.).map(|ticks| ticks / 10_000_000.);
    let estimate = runtime.map(|secs| quality::copy_bytes(bitrate, secs as i64));
    set_total(inner, job, estimate);
    check_space(inner, job, estimate, 0)?;

    let mut attempt = 0;
    let mut wait = options.retry_wait;
    loop {
        job.check(inner)?;
        let _ = fs::remove_file(&part);
        set_done(inner, job, 0, 0.);
        let play_session = quality::play_session_id();
        let query = quality::stream_query(
            source_id.as_deref().unwrap_or(item_id),
            &client.device_id,
            &play_session,
            bitrate,
            quality::Tracks::default(),
        );
        let url = client.url(&format!("/Videos/{item_id}/stream.ts"), &query);
        // No size is given: each read is checked against the room on the
        // disk and the limit, as the estimate can be under the copy.
        let why = match fetch_media(agent, job, &url, &part, 0, inner, None) {
            Ok(got) => {
                let whole = match (crate::ts::duration_secs(&part), runtime) {
                    (Ok(Some(have)), Some(runtime)) => crate::ts::is_whole(have, runtime),
                    // No length to hold it against: a file with time stamps passes.
                    (Ok(Some(_)), None) => true,
                    _ => false,
                };
                if whole {
                    set_total(inner, job, Some(got));
                    return finish(inner, job, &part, &final_path, got);
                }
                "The server stopped before the end of the film".to_string()
            }
            Err(stop) => {
                // The server converts on for a client that went: it is told.
                client.end_encoding(&play_session);
                let _ = fs::remove_file(&part);
                // Nothing of the copy is kept: the entry says so.
                set_done(inner, job, 0, 0.);
                match stop {
                    Stop::Failed(why) => why,
                    stop => return Err(stop),
                }
            }
        };
        let _ = fs::remove_file(&part);
        attempt += 1;
        log::info!("copy of {item_id}: try {attempt} failed: {why}");
        if attempt >= ATTEMPTS {
            return Err(Stop::Failed(why));
        }
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if cancel.load(Ordering::Acquire) {
                return Err(Stop::Cancelled);
            }
            thread::sleep(Duration::from_millis(20));
        }
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

/// The size the entry shows its progress against.
fn set_total(inner: &Arc<Inner>, job: &Job, total: Option<u64>) {
    let mut s = inner.lock();
    if let Some(entry) = s.owned_mut(job) {
        entry.total = total;
    }
    inner.bump();
}
