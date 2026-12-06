// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sleep timer of the player: the rule is core's
//! (`bloom_core::sleep_timer`). The gear menu of the player has the
//! choices. After the minutes, playback pauses, as a click on Pause does
//! (a SyncPlay group pauses with it). "End of this item" closes the
//! player at the end of the file instead of starting the next item.

use std::time::{Duration, Instant};

use bloom_core::sleep_timer::{Choice, MINUTES};
use gpui_kit::{Context, SharedString};

use crate::{app::Bloom, ui::menu::MenuItem};

impl Bloom {
    /// Takes a choice of the menu and starts its wait.
    pub fn sleep_timer_set(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.playback.sleep.set(choice, Instant::now());
        self.sleep_timer_wait(cx);
        match choice {
            Choice::Off => self.toast("Sleep timer", "Off.", cx),
            Choice::Minutes(minutes) => self.toast("Sleep timer", format!("Playback pauses in {minutes} minutes."), cx),
            Choice::EndOfItem => self.toast("Sleep timer", "The player closes at the end of this item.", cx),
        }
    }

    /// Waits for the time of the timer on a task of its own. A choice
    /// made since makes the wait of the one before a no-op.
    fn sleep_timer_wait(&mut self, cx: &mut Context<Self>) {
        self.playback.sleep_count += 1;
        let count = self.playback.sleep_count;
        self.rebuild_track_menus(cx);
        let Some(wait) = self.playback.sleep.remaining(Instant::now()) else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                if this.playback.sleep_count == count && this.playback.sleep.due(Instant::now()) {
                    this.sleep_timer_fired(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The minutes are over: playback pauses. With no item in the player
    /// the timer ends and nothing shows.
    fn sleep_timer_fired(&mut self, cx: &mut Context<Self>) {
        self.rebuild_track_menus(cx);
        if self.playback.playing.is_none() {
            return;
        }
        log::info!("sleep timer: the time is up");
        if !self.playback.status.paused {
            self.request_toggle_pause(cx);
        }
        self.toast("Sleep timer", "Playback is paused.", cx);
        cx.notify();
    }

    /// The end of a file: true when the timer closes the player here.
    pub fn sleep_timer_ends_here(&mut self, cx: &mut Context<Self>) -> bool {
        let ends = self.playback.sleep.ends_with_item();
        if ends {
            log::info!("sleep timer: the item ended; nothing follows");
            self.rebuild_track_menus(cx);
        }
        ends
    }

    /// The entry "Sleep timer" of the gear menu, with what runs as its
    /// detail: the clock time of the pause, not a count that would be
    /// old while the menu is open.
    pub fn sleep_timer_menu_item(&self, cx: &mut Context<Self>) -> MenuItem {
        let this = cx.weak_entity();
        let now = self.playback.sleep.choice();
        let entry = |id: String, label: String, choice: Choice| {
            let handle = this.clone();
            MenuItem::new(SharedString::from(id), label).radio(now == choice).on_click(move |_, _, cx| {
                handle.update(cx, |t, cx| t.sleep_timer_set(choice, cx)).ok();
            })
        };
        let mut items = vec![entry("settings.sleep.off".into(), "Off".into(), Choice::Off)];
        for minutes in MINUTES {
            items.push(entry(format!("settings.sleep.{minutes}"), format!("{minutes} minutes"), Choice::Minutes(minutes)));
        }
        items.push(entry("settings.sleep.end".into(), "End of this item".into(), Choice::EndOfItem));
        let detail = match (now, self.playback.sleep.remaining(Instant::now())) {
            (Choice::EndOfItem, _) => "End of this item".to_string(),
            (_, Some(left)) => format!("Until {}", crate::macos::ends_at(left.as_secs() as i64)),
            _ => "Off".to_string(),
        };
        MenuItem::submenu("settings.sleep", "Sleep timer", items).detail(detail)
    }

    /// `sleep <minutes>|end|off|secs <n>|state`: the choices of the menu,
    /// and a timer of a few seconds for a test.
    pub fn sleep_timer_debug(&mut self, rest: &str, cx: &mut Context<Self>) -> String {
        match rest.split_once(' ').unwrap_or((rest, "")) {
            ("off", _) => self.sleep_timer_set(Choice::Off, cx),
            ("end", _) => self.sleep_timer_set(Choice::EndOfItem, cx),
            ("secs", secs) => match secs.parse::<f64>() {
                Ok(secs) if secs >= 0. => {
                    self.playback.sleep.set_after(Duration::from_secs_f64(secs), Instant::now());
                    self.sleep_timer_wait(cx);
                }
                _ => return "error: usage: sleep <minutes>|end|off|secs <n>|state".into(),
            },
            ("state" | "", _) => {}
            (minutes, _) => match minutes.parse::<u32>() {
                Ok(minutes) if minutes > 0 => self.sleep_timer_set(Choice::Minutes(minutes), cx),
                _ => return "error: usage: sleep <minutes>|end|off|secs <n>|state".into(),
            },
        }
        format!(
            "sleep choice={:?} left={:?} paused={} playing={}",
            self.playback.sleep.choice(),
            self.playback.sleep.remaining(Instant::now()).map(|d| d.as_secs()),
            self.playback.status.paused,
            self.playback.playing.is_some(),
        )
    }
}
