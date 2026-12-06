//! Links to the app from the system: `bloom://item/<id>`, `bloom://play/<id>`,
//! `bloom://search?q=<text>`, `bloom://home` (`bloom_core::link` reads them).
//! The bundle says it takes the scheme (`dev/bundle`); macOS starts the app
//! for a link, or hands the link to the app that runs.

use crate::app::Bloom;
use bloom_core::link::{Link, Target};
use gpui_kit::{App, Context, Window};
use std::sync::OnceLock;

type Channel = (async_channel::Sender<String>, async_channel::Receiver<String>);

/// From the callback of the system, which has no context of the app, to
/// the task of [`watch`].
fn channel() -> &'static Channel {
    static LINKS: OnceLock<Channel> = OnceLock::new();
    LINKS.get_or_init(async_channel::unbounded)
}

/// Takes the links the system hands to the app. A link that starts the
/// app comes before the window is open: it waits in the channel.
pub fn deliver(urls: Vec<String>) {
    for url in urls {
        let _ = channel().0.try_send(url);
    }
}

/// Opens each link as it comes. Called once, when the app runs.
pub fn watch(cx: &mut App) {
    let links = channel().1.clone();
    cx.spawn(async move |cx| {
        while let Ok(url) = links.recv().await {
            cx.update(|cx| open(&url, cx));
        }
    })
    .detach();
}

/// Opens a link in the window; the window comes back when it was closed.
/// False for a text that is no link of the app.
pub fn open(url: &str, cx: &mut App) -> bool {
    let Some(link) = bloom_core::link::parse(url) else {
        // The text comes from outside: the log gets its length alone.
        log::warn!("link: not a link of the app ({} bytes)", url.len());
        return false;
    };
    crate::reopen_window(cx);
    let Some(window) = cx.windows().into_iter().find_map(|window| window.downcast::<Bloom>()) else {
        return false;
    };
    window.update(cx, |this, window, cx| this.open_link(link, window, cx)).is_ok()
}

impl Bloom {
    /// Goes where a link leads. Before the sign-in the link waits for the
    /// session.
    pub fn open_link(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            self.pending_link = Some(link);
            return;
        };
        log::info!("link: {:?}", link.target);
        let here = session.server_id.replace('-', "");
        if link.server.as_ref().is_some_and(|server| !server.eq_ignore_ascii_case(&here)) {
            self.toast("This link is for another server", format!("You are signed in to {}.", session.server_name), cx);
            return;
        }
        if let Target::Play(id) = link.target {
            self.play_link(id, window, cx);
            return;
        }
        // A page under a video would not show.
        if self.playback.open {
            self.toast("Stop the video to open this link", "", cx);
            return;
        }
        self.close_panels();
        match link.target {
            Target::Home => self.open_home(cx),
            Target::Item(id) => self.open_item_id(&id, cx),
            Target::Search(query) => self.open_search(query, cx),
            Target::Play(_) => {}
        }
        cx.notify();
    }

    /// Plays the item of a link: a series its next episode, a folder
    /// opens its page.
    fn play_link(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.session.as_ref().map(|s| s.client.clone()) else {
            return;
        };
        let epoch = self.session_epoch;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { client.item(&id) }).await;
            this.update_in(cx, |this, window, cx| {
                if this.session_epoch != epoch {
                    return;
                }
                match result {
                    Ok(item) if item.is_series() => this.play_series(&item, window, cx),
                    Ok(item) if item.is_playable() => {
                        let resume = item.resume_secs() > 0;
                        this.play(&item, resume, window, cx);
                    }
                    Ok(item) => this.open_item(item, cx),
                    Err(err) => this.toast("Could not open the item", format!("{err:#}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the link that waited for the session, once there is one.
    /// Called at the start of each frame.
    pub(crate) fn prepare_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_some()
            && let Some(link) = self.pending_link.take()
        {
            self.open_link(link, window, cx);
        }
    }
}
