// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the player has beyond the one item it plays: the items that follow,
//! the chapters and preview images of its timeline, and the "Up next" card.

use crate::jellyfin::SegmentKind;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use bloom_core::queue::replacement;
use gpui_kit::{Bounds, Context, Pixels};

use crate::{
    app::Bloom,
    jellyfin::{Chapter, Item, ItemKind, TimelineInfo, Trickplay},
    player::PlayState,
};

/// The "Up next" card comes up this long before the end of an item.
const UP_NEXT_SECS: f64 = 30.;
/// The next item is made ready this long before the end (`ahead_tick`).
const AHEAD_SECS: f64 = 45.;
/// "Previous" within this time from the start goes to the item before;
/// later it starts the item again.
const RESTART_AFTER_SECS: f64 = 5.;

#[derive(Default)]
pub struct PlayQueue {
    /// Items that play after the one in the player, in order.
    pub upcoming: Vec<Item>,
    /// Items that played before it, oldest first.
    pub history: Vec<Item>,
    /// Chapters and preview images of the item in the player.
    pub timeline: TimelineInfo,
    /// Place of the pointer over the timeline, from 0 to 1.
    pub hover: Option<f32>,
    /// Where the timeline was painted in the last frame.
    pub timeline_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The user sent the "Up next" card away for this item.
    pub up_next_hidden: bool,
    /// A series of the queue is being changed into its episodes.
    pub expanding: bool,
    /// The next item to start is the first of a queue the user started, so
    /// it goes on from its resume point.
    pub resume_first: bool,
    /// Counts the queues, so an answer for an old queue is dropped.
    pub epoch: u64,
    /// The preview frame painted last. It stays up while the sheet of the
    /// next one is not decoded yet.
    pub preview_last: Rc<RefCell<Option<std::sync::Arc<gpui_kit::RenderImage>>>>,
    /// The replacement of an episode the server no longer has is being
    /// looked for; the player stays open meanwhile.
    pub refinding: bool,
    /// The episode a replacement was last looked for, or the replacement
    /// itself once it plays: one look per episode, so a replacement that
    /// is gone as well does not start the search again.
    pub refind_tried: Option<String>,
}

/// One frame of the preview images: the sheet it is on and its cell there.
#[derive(Clone)]
pub struct PreviewFrame {
    pub url: String,
    pub column: u32,
    pub row: u32,
    pub columns: u32,
    pub rows: u32,
    /// Height of a frame divided by its width.
    pub aspect: f32,
}

impl Bloom {
    /// Forgets the queue; a new item chosen by the user starts a new one.
    pub fn clear_queue(&mut self) {
        self.queue.upcoming.clear();
        self.queue.history.clear();
        self.queue.expanding = false;
        self.queue.resume_first = false;
        self.queue.epoch += 1;
    }

    /// Starts a queue the user asked for: the first item plays, from its
    /// resume point, and the others follow.
    pub fn start_queue(
        &mut self,
        items: Vec<Item>,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        if self.cast_play(&items, true, cx) || self.sync_play(&items, true, cx) {
            return;
        }
        self.clear_queue();
        self.queue.upcoming = items;
        self.queue.resume_first = true;
        if self.play_next(cx) {
            window.focus(&self.playback.focus, cx);
            self.start_player_poll(cx);
        }
    }

    /// A series in the queue stands for its episodes: from the next
    /// unwatched one on, or all of them when there is none. They take its
    /// place, and the first of them starts.
    fn expand_series(&mut self, series: Item, cx: &mut Context<Self>) {
        self.queue.expanding = true;
        let epoch = self.queue.epoch;
        self.fetch(
            cx,
            move |client| client.series_queue(&series.id),
            move |this, result, cx| {
                if this.queue.epoch != epoch {
                    return;
                }
                this.queue.expanding = false;
                match result {
                    Ok(episodes) => {
                        this.queue.upcoming.splice(0..0, episodes);
                    }
                    Err(err) => log::warn!("queue: no episodes for a series: {err:#}"),
                }
                // With nothing left, the player closes at its next poll.
                this.play_next(cx);
                cx.notify();
            },
        );
    }

    /// Loads the chapters and preview images of the item in the player.
    pub fn load_timeline(&mut self, item_id: String, cx: &mut Context<Self>) {
        self.queue.timeline = TimelineInfo::default();
        self.queue.hover = None;
        self.queue.up_next_hidden = false;
        // The version in the player: the first source of its item.
        let source = self
            .playback
            .playing
            .as_ref()
            .filter(|i| i.id == item_id && i.has_versions())
            .and_then(|i| i.media_sources.first())
            .map(|s| s.id.clone());
        self.fetch(
            cx,
            {
                let item_id = item_id.clone();
                // The timeline works without them.
                move |client| Ok(client.timeline_info_for(&item_id, source.as_deref()).unwrap_or_default())
            },
            move |this, result, cx| {
                if let Ok(timeline) = result
                    && this.playback.playing.as_ref().is_some_and(|i| i.id == item_id)
                {
                    // The audio track that fits the settings of the user,
                    // unless the user chose one on the detail page. In a
                    // transcode the server chose it (see `stream`).
                    // The question is about this item: the answer of the
                    // server for the item before can still be the last one.
                    let transcoding = crate::stream::transcoding(&item_id);
                    if let Some(track) = timeline.default_audio
                        && !this.stream.explicit_audio
                        && !transcoding
                    {
                        this.player.set_audio(Some(track));
                    }
                    // The subtitle the server chose from the subtitle mode
                    // and language of the user ("no" for none).
                    if let Some(choice) = timeline.default_subtitle
                        && !this.stream.explicit_subtitle
                        && !transcoding
                    {
                        this.player.set_subtitle(choice);
                    }
                    this.queue.timeline = timeline;
                    // The gear menu lists the chapters.
                    this.rebuild_track_menus(cx);
                    this.preload_previews(cx);
                    cx.notify();
                }
            },
        );
    }

    /// Fetches the preview sheets of the timeline ahead of a drag, the sheet
    /// of the resume point first and then the ones around it.
    fn preload_previews(&mut self, cx: &mut Context<Self>) {
        let (Some(trickplay), Some(item), Some(session)) = (
            self.queue.timeline.trickplay.as_ref(),
            self.playback.playing.as_ref(),
            self.session.as_ref(),
        ) else {
            return;
        };
        // A layout with an empty sheet or no interval never gets here
        // (`timeline_info` leaves it out).
        let per_sheet = trickplay.tile_width * trickplay.tile_height;
        let sheets = trickplay.thumbnail_count.div_ceil(per_sheet);
        let frame = frame_at(trickplay, item.resume_secs().max(0) as f64);
        let start = (frame / per_sheet).min(sheets.saturating_sub(1));
        let mut order: Vec<u32> = (0..sheets).collect();
        order.sort_by_key(|sheet| sheet.abs_diff(start));
        let urls = order
            .into_iter()
            .map(|sheet| session.client.trickplay_url(&item.id, trickplay.width, sheet))
            .collect();
        crate::images::preload(urls, cx);
    }

    /// After an episode, the episodes that follow it play. This fills the
    /// queue with them, unless the caller gave the queue its own items.
    pub fn queue_followers(&mut self, item: &Item, cx: &mut Context<Self>) {
        if item.kind != ItemKind::Episode {
            return;
        }
        let Some(series_id) = item.series_id.clone() else {
            return;
        };
        let item_id = item.id.clone();
        self.fetch(
            cx,
            {
                let item_id = item_id.clone();
                move |client| client.episodes_after(&series_id, &item_id)
            },
            move |this, result, cx| {
                if let Ok(episodes) = result
                    && this.queue.upcoming.is_empty()
                    && this.playback.playing.as_ref().is_some_and(|i| i.id == item_id)
                {
                    this.queue.upcoming = episodes;
                    cx.notify();
                }
            },
        );
    }

    /// Plays the next item of the queue. False when there is none.
    pub fn play_next(&mut self, cx: &mut Context<Self>) -> bool {
        if self.queue.expanding {
            return true;
        }
        if self.queue.upcoming.is_empty() {
            return false;
        }
        let next = self.queue.upcoming.remove(0);
        if next.is_series() {
            self.expand_series(next, cx);
            return true;
        }
        // Only the first item of a queue goes on from its resume point; an
        // item that follows another starts at its beginning, as on the web.
        let first = std::mem::take(&mut self.queue.resume_first);
        if let Some(current) = self.playback.playing.take()
            && !first
        {
            self.queue.history.push(current);
        }
        self.begin(&next, first && next.resume_secs() > 0, cx);
        true
    }

    /// Goes to the item before; later than a few seconds into an item, or
    /// with no item before, it starts the item again.
    pub fn play_previous(&mut self, cx: &mut Context<Self>) {
        let early = self.playback.status.position <= RESTART_AFTER_SECS;
        let Some(previous) = early.then(|| self.queue.history.pop()).flatten() else {
            self.player.seek_absolute(0.);
            return;
        };
        if let Some(current) = self.playback.playing.take() {
            self.queue.upcoming.insert(0, current);
        }
        self.begin(&previous, false, cx);
    }

    /// The server no longer has the episode the player was to play (the
    /// load answered 404): a file replaced by a new release gets a new id,
    /// and the queue, made when the episode before it started, holds the
    /// old one. The episode with the same numbers in the same series takes
    /// its place, and the episodes after it replace the rest of the queue
    /// of that series. True while the replacement is looked for, or
    /// starts; false when there is nothing to look for, and the player
    /// closes with the error as before.
    pub fn refind_lost_episode(&mut self, cx: &mut Context<Self>) -> bool {
        if self.queue.refinding {
            return true;
        }
        if !self.playback.status.item_gone {
            return false;
        }
        let Some(lost) = self.playback.playing.clone() else { return false };
        let Some(series_id) = lost.series_id.clone().filter(|_| lost.kind == ItemKind::Episode) else {
            return false;
        };
        if lost.index_number.is_none() || self.queue.refind_tried.as_deref() == Some(&lost.id) {
            return false;
        }
        self.queue.refinding = true;
        self.queue.refind_tried = Some(lost.id.clone());
        let epoch = self.queue.epoch;
        log::info!("{} is gone from the server; looking for its replacement", lost.display_title());
        self.fetch(
            cx,
            {
                let lost = lost.clone();
                let series_id = series_id.clone();
                move |client| {
                    let episodes = client.season_episodes(&series_id, lost.parent_index_number)?;
                    let Some(found) = replacement(&lost, &episodes).cloned() else {
                        return Ok(None);
                    };
                    let after = client.episodes_after(&series_id, &found.id).unwrap_or_default();
                    Ok(Some((found, after)))
                }
            },
            move |this, result, cx| {
                this.queue.refinding = false;
                if this.queue.epoch != epoch || this.playback.playing.as_ref().is_none_or(|i| i.id != lost.id) {
                    return;
                }
                match result {
                    Ok(Some((found, after))) => {
                        log::info!("{} plays as {}", lost.display_title(), found.id);
                        // The rest of the queue of that series is as stale.
                        this.queue.upcoming.retain(|i| i.series_id.as_deref() != Some(&series_id));
                        this.queue.upcoming.splice(0..0, after);
                        this.queue.refind_tried = Some(found.id.clone());
                        this.begin(&found, false, cx);
                    }
                    Ok(None) => log::warn!("no replacement of {} on the server", lost.display_title()),
                    Err(err) => log::warn!("looking for a replacement of {}: {err:#}", lost.display_title()),
                }
                // With no replacement, the player closes at its next poll.
                cx.notify();
            },
        );
        true
    }

    /// The player reached the end of a file: the next item of the queue
    /// starts. False when playback is over and the player must close.
    pub fn advance_at_end(&mut self, cx: &mut Context<Self>) -> bool {
        // After an episode, the user's setting decides if the next starts.
        let stay = self.playback.playing.as_ref().is_some_and(|item| item.kind == ItemKind::Episode)
            && !self.prefs.auto_play_next();
        if !self.playback.status.reached_end || self.playback.status.error.is_some() || stay {
            return false;
        }
        // The sleep timer's "End of this item": nothing follows.
        if self.sleep_timer_ends_here(cx) {
            return false;
        }
        // "Are you still watching?": the next item starts paused under the
        // question (src/still_watching.rs).
        let ask = self.still_watching_asks();
        let started = self.play_next(cx);
        if ask {
            if started {
                self.still_watching_show(cx);
            } else {
                self.stream.start_paused = false;
            }
        }
        started
    }

    /// Near the end of an item, makes the one that follows ready: the
    /// server names its stream and mpv opens it (`stream::prepare_ahead`),
    /// so the change of episode has no wait. Only when the queue goes on
    /// by itself at the end (`advance_at_end`), and not for an item that
    /// plays from a file of this Mac. Away from the end, what was made
    /// ready is dropped.
    pub fn ahead_tick(&mut self) {
        let s = &self.playback.status;
        // The end itself: `advance_at_end` loads what was made ready, or
        // the player closes and drops it.
        if s.state == PlayState::Ended {
            return;
        }
        let near_end = s.state == PlayState::Playing && s.duration > 0. && s.duration - s.position <= AHEAD_SECS;
        let episode = self.playback.playing.as_ref().is_some_and(|item| item.kind == ItemKind::Episode);
        let goes_on = near_end
            && !self.sync.holds_player()
            && (!episode || self.prefs.auto_play_next())
            && self.playback.sleep.choice() != bloom_core::sleep_timer::Choice::EndOfItem;
        let next = self.queue.upcoming.first().filter(|next| goes_on && !next.is_series());
        let (Some(next), Some(session)) = (next, &self.session) else {
            self.ahead_drop();
            return;
        };
        if self.playback.ahead.as_deref() == Some(next.id.as_str()) {
            return;
        }
        self.playback.ahead = Some(next.id.clone());
        let client = session.client.clone();
        if crate::downloads::local_source(&self.player, client.server_id.as_deref(), &next.id).is_some() {
            return;
        }
        crate::stream::prepare_ahead(&self.player, client, &next.id, next.display_title());
    }

    /// Drops the item made ready ahead: nothing will load it.
    pub fn ahead_drop(&mut self) {
        if self.playback.ahead.take().is_some() {
            crate::stream::drop_ahead(&self.player);
        }
    }

    /// Puts an item in the queue of the player: right after the item that
    /// plays (`next`), or at its end. Nothing plays: false, and the
    /// caller plays the item instead.
    pub fn enqueue(&mut self, item: Item, next: bool, cx: &mut Context<Self>) -> bool {
        if self.playback.playing.is_none() {
            return false;
        }
        if self.refuse_missing(&item, cx) {
            return true;
        }
        let name = item.name.clone();
        if next {
            self.queue.upcoming.insert(0, item);
            self.toast("Plays next", name, cx);
        } else {
            self.queue.upcoming.push(item);
            self.toast("Added to the queue", name, cx);
        }
        cx.notify();
        true
    }

    /// The next item and the seconds until it starts, in the time the
    /// "Up next" card shows: the last half minute, or the credits.
    pub fn up_next(&self) -> Option<(&Item, i64)> {
        let s = &self.playback.status;
        if self.queue.up_next_hidden || s.state != PlayState::Playing || s.duration <= 0. {
            return None;
        }
        // The card is a setting of the user, and it has nothing to say when
        // the next episode does not start by itself.
        let episode = self.playback.playing.as_ref().is_some_and(|item| item.kind == ItemKind::Episode);
        if !self.prefs.up_next_card() || (episode && !self.prefs.auto_play_next()) {
            return None;
        }
        let next = self.queue.upcoming.first()?;
        let remaining = (s.duration - s.position).max(0.);
        let in_credits = self
            .playback.segments
            .iter()
            .any(|seg| seg.kind == SegmentKind::Outro && s.position >= seg.start_secs());
        (remaining <= UP_NEXT_SECS || in_credits)
            .then(|| (next, (remaining / self.playback.speed.max(0.25) as f64).ceil() as i64))
    }

    /// The time under the pointer on the timeline; during a drag, the time
    /// of the thumb.
    pub fn timeline_hover_secs(&self, cx: &gpui_kit::App) -> Option<f64> {
        let duration = self.playback.status.duration;
        if duration <= 0. {
            return None;
        }
        if self.playback.scrubbing {
            return Some(self.playback.seek_slider.read(cx).value().end() as f64);
        }
        self.queue.hover.map(|f| f as f64 * duration)
    }

    /// The chapter a time is in.
    pub fn chapter_at(&self, secs: f64) -> Option<&Chapter> {
        self.queue
            .timeline
            .chapters
            .iter()
            .rev()
            .find(|c| c.start_secs() <= secs)
    }

    /// The preview image of a time.
    pub fn preview_frame(&self, secs: f64) -> Option<PreviewFrame> {
        let trickplay = self.queue.timeline.trickplay.as_ref()?;
        let item = self.playback.playing.as_ref()?;
        let client = &self.session.as_ref()?.client;
        let index = frame_at(trickplay, secs);
        let per_sheet = trickplay.tile_width * trickplay.tile_height;
        let cell = index % per_sheet;
        Some(PreviewFrame {
            url: client.trickplay_url(&item.id, trickplay.width, index / per_sheet),
            column: cell % trickplay.tile_width,
            row: cell / trickplay.tile_width,
            columns: trickplay.tile_width,
            rows: trickplay.tile_height,
            aspect: trickplay.height as f32 / trickplay.width as f32,
        })
    }
}

/// The preview frame of a time, by its number among all the frames.
fn frame_at(trickplay: &Trickplay, secs: f64) -> u32 {
    let index = (secs.max(0.) * 1000. / trickplay.interval as f64) as u32;
    // The server may leave the count out.
    match trickplay.thumbnail_count {
        0 => index,
        count => index.min(count - 1),
    }
}

/// Where Play starts in a list of episodes in order: the first one not
/// watched, else the first; and whether it goes on from its resume point.
pub fn episodes_start(episodes: &[Item]) -> Option<(usize, bool)> {
    let at = episodes.iter().position(|e| !e.user_data.played).unwrap_or(0);
    let episode = episodes.get(at)?;
    Some((at, !episode.user_data.played && episode.resume_secs() > 0))
}

/// The words of the Play button for an episode: "Play S1:E1", "Resume
/// S1:E3"; "Play" or "Resume" when it has no numbers.
pub fn play_label(episode: Option<&Item>, resume: bool) -> String {
    let verb = if resume { "Resume" } else { "Play" };
    match episode.and_then(Item::episode_code) {
        Some(code) => format!("{verb} {code}"),
        None => verb.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(n: i32, played: bool, resume_secs: i64) -> Item {
        let mut item = Item {
            id: format!("e{n}"),
            kind: "Episode".into(),
            parent_index_number: Some(1),
            index_number: Some(n),
            ..Default::default()
        };
        item.user_data.played = played;
        item.user_data.playback_position_ticks = resume_secs * 10_000_000;
        item
    }

    #[test]
    fn play_starts_at_the_first_episode_not_watched() {
        let season = [episode(1, true, 0), episode(2, false, 0), episode(3, false, 0)];
        assert_eq!(episodes_start(&season), Some((1, false)));
        assert_eq!(play_label(Some(&season[1]), false), "Play S1:E2");
    }

    #[test]
    fn a_started_episode_resumes() {
        let season = [episode(1, true, 0), episode(2, true, 0), episode(3, false, 600)];
        assert_eq!(episodes_start(&season), Some((2, true)));
        assert_eq!(play_label(Some(&season[2]), true), "Resume S1:E3");
    }

    #[test]
    fn a_season_watched_through_starts_again_at_its_first_episode() {
        let season = [episode(1, true, 0), episode(2, true, 30)];
        assert_eq!(episodes_start(&season), Some((0, false)));
        assert_eq!(episodes_start(&[]), None);
        assert_eq!(play_label(None, false), "Play");
    }
}
