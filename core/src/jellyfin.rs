// Copyright (C) 2026 Sarat Chandra
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Minimal blocking Jellyfin REST client. Call it from a background thread.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::config::{APP_NAME, APP_VERSION, Token};

mod server;

pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// The most bytes of a JSON or text answer. The HTTP client stops at 10 MB
/// by itself, which the titles of a large library and a server log of a
/// busy day pass.
const BODY_LIMIT: u64 = 256 * 1024 * 1024;
/// A server that does not take the connection is given up after this long,
/// so the probe of the connection state starts soon; the whole request has
/// the longer time of the agent.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The answer of `/Users/Me` or its error, with the time it came. Clones
/// of a client share it.
type KeptMe = Arc<Mutex<Option<(Instant, Result<serde_json::Value, RequestError>)>>>;

/// The method of a request with no body ([`Client::send`], [`Client::call`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    pub base: Arc<str>,
    pub device_id: Arc<str>,
    pub token: Option<Arc<str>>,
    pub user_id: Option<Arc<str>>,
    /// The id the server gives itself; with the user id, the identity a
    /// playback report belongs to. Set for the client of a session.
    pub server_id: Option<Arc<str>>,
    me: KeptMe,
}

impl Client {
    pub fn new(base: &str, device_id: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            base: base.trim_end_matches('/').into(),
            device_id: device_id.into(),
            token: None,
            user_id: None,
            server_id: None,
            me: KeptMe::default(),
        }
    }

    /// The client with the token and the user of a session. Nothing else
    /// changes: a client for one request of another profile (its sign-out)
    /// or a stand-in is made the same way. See [`Self::opened`].
    pub fn with_session(mut self, token: &str, user_id: &str) -> Self {
        self.token = Some(token.into());
        self.user_id = Some(user_id.into());
        // Another user: the answer kept for the one before is not theirs.
        self.me = KeptMe::default();
        self
    }

    /// Makes this client's session the open one of its server: the image
    /// loader sends this header with the images of this server, and of no
    /// other, and tries the images that failed once more. The app calls it
    /// for the session it opens; a client made for another purpose must
    /// not take the place of that session's header.
    pub fn opened(self) -> Self {
        register_image_auth(&self.base, self.auth_header());
        self
    }

    /// The user of the session as the server has it (`/Users/Me`), from one
    /// request for all who ask within a moment: a session that opens asks
    /// four times (the admin flag, the download right, the list rights,
    /// the subtitle rights). Not for a caller that must see a change it
    /// just made; the settings read the user themselves.
    pub fn me(&self) -> Result<serde_json::Value> {
        const FRESH: Duration = Duration::from_secs(10);
        // An error is kept for a moment as well: with the server away,
        // those who wait get the one error, not a timeout each.
        const FAILED: Duration = Duration::from_secs(2);
        // The lock is held over the request, so those who ask at the same
        // time wait for the one answer. Each session has a place of its own.
        let mut kept = self.me.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*kept {
            Some((at, Ok(me))) if at.elapsed() < FRESH => return Ok(me.clone()),
            Some((at, Err(err))) if at.elapsed() < FAILED => return Err(err.clone().into()),
            _ => {}
        }
        let answer = self.get::<serde_json::Value>("/Users/Me", &[]);
        *kept = match &answer {
            Ok(me) => Some((Instant::now(), Ok(me.clone()))),
            Err(err) => err.downcast_ref::<RequestError>().map(|err| (Instant::now(), Err(err.clone()))),
        };
        answer
    }

    pub fn with_server(mut self, server_id: &str) -> Self {
        self.server_id = Some(server_id.into());
        self
    }

    /// The HTTP agent, for a request this client has no method for.
    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    pub fn user(&self) -> Result<&str> {
        self.user_id
            .as_deref()
            .ok_or_else(|| anyhow!("not signed in"))
    }

    pub fn auth_header(&self) -> String {
        let device = hostname();
        let mut value = format!(
            "MediaBrowser Client=\"{APP_NAME}\", Device=\"{device}\", DeviceId=\"{}\", Version=\"{APP_VERSION}\"",
            self.device_id
        );
        if let Some(token) = &self.token {
            value.push_str(&format!(", Token=\"{token}\""));
        }
        value
    }

    /// Header for mpv so it can fetch the stream with this session. mpv splits
    /// header lists on commas, so only the comma-free token form is used.
    pub fn mpv_auth_header(&self) -> String {
        match &self.token {
            Some(token) => format!("Authorization: MediaBrowser Token=\"{token}\""),
            None => String::new(),
        }
    }

    pub fn url(&self, path: &str, query: &[(&str, String)]) -> String {
        let mut url = format!("{}{}", self.base, path);
        let mut first = true;
        for (k, v) in query {
            if v.is_empty() {
                continue;
            }
            url.push(if first { '?' } else { '&' });
            first = false;
            url.push_str(k);
            url.push('=');
            url.push_str(&urlencode(v));
        }
        url
    }

    pub fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        json(self.empty(Method::Get, path, query)?, path)
    }

    /// POST with a JSON body; the answer as it is.
    fn post_response<B: Serialize>(&self, path: &str, body: &B) -> Result<Answer> {
        let answer = with_language(self.agent.post(&self.url(path, &[])).config().http_status_as_error(false).build())
            .header("Authorization", self.auth_header())
            .header("Accept", "application/json")
            .send_json(body);
        checked(answer, path)
    }

    pub fn post<B: Serialize>(&self, path: &str, body: &B) -> Result<ureq::Body> {
        Ok(self.post_response(path, body)?.into_body())
    }

    /// POST with a JSON body that decodes a JSON answer. An answer that
    /// breaks while it comes is a lost connection, as for [`Self::get`].
    pub fn post_json<B: Serialize, T: serde::de::DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        json(self.post_response(path, body)?, path)
    }

    /// A request with no body.
    fn empty(&self, method: Method, path: &str, query: &[(&str, String)]) -> Result<Answer> {
        let url = self.url(path, query);
        let (auth, json) = (self.auth_header(), "application/json");
        let answer = match method {
            Method::Get => with_language(self.agent.get(&url).config().http_status_as_error(false).build())
                .header("Authorization", auth)
                .header("Accept", json)
                .call(),
            Method::Post => with_language(self.agent.post(&url).config().http_status_as_error(false).build())
                .header("Authorization", auth)
                .header("Accept", json)
                .send_empty(),
            Method::Delete => with_language(self.agent.delete(&url).force_send_body().config().http_status_as_error(false).build())
                .header("Authorization", auth)
                .header("Accept", json)
                .send_empty(),
        };
        checked(answer, path)
    }

    /// Request with no body that decodes a JSON response.
    pub fn send<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        json(self.empty(method, path, query)?, path)
    }

    /// Request with no body, for calls whose answer is empty.
    pub fn call(&self, method: Method, path: &str, query: &[(&str, String)]) -> Result<()> {
        self.empty(method, path, query).map(drop)
    }

    /// GET that returns the end of a text body: at most the last `max`
    /// bytes, from the start of a line, and whether text before them was
    /// left out. The body is read as it comes and only its end is kept, so
    /// a file of any size takes `max` bytes of memory.
    pub fn get_text_tail(&self, path: &str, query: &[(&str, String)], max: usize) -> Result<(String, bool)> {
        let mut answer = self.empty(Method::Get, path, query)?;
        let reader = answer.body_mut().with_config().limit(u64::MAX).reader();
        let (bytes, cut) = tail_of(reader, max)
            .map_err(|e| map_body_err(ureq::Error::Io(e), "read", path))?;
        Ok((String::from_utf8_lossy(&bytes).into_owned(), cut))
    }

    /// GET of a text body from byte `from` on: the whole lines after it,
    /// at most the last `max` bytes of them (`log_follow::since_of`). It
    /// asks for a range; a server that answers 206 sends the new bytes
    /// alone, one that answers 200 (Jellyfin 12) the whole body, read as
    /// it comes with only its end kept.
    pub fn get_text_since(
        &self,
        path: &str,
        query: &[(&str, String)],
        from: u64,
        max: usize,
    ) -> Result<crate::log_follow::LogGrowth> {
        let url = self.url(path, query);
        let answer = self
            .agent
            .get(&url)
            .header("Authorization", self.auth_header())
            .header("Range", format!("bytes={from}-"))
            .call();
        let mut answer = match answer {
            // Nothing after `from`.
            Err(ureq::Error::StatusCode(416)) => return Ok(crate::log_follow::LogGrowth::nothing(from)),
            answer => answer.map_err(|e| map_err(e, path))?,
        };
        let partial = answer.status().as_u16() == 206;
        let reader = answer.body_mut().with_config().limit(u64::MAX).reader();
        let growth = if partial {
            crate::log_follow::since_of(reader, 0, max).map(|growth| growth.shifted(from))
        } else {
            crate::log_follow::since_of(reader, from, max)
        };
        growth.map_err(|e| map_body_err(ureq::Error::Io(e), "read", path))
    }

    /// GET that returns the body as text (log files).
    pub fn get_text(&self, path: &str, query: &[(&str, String)]) -> Result<String> {
        let url = self.url(path, query);
        let mut response = with_language(self.agent.get(&url))
            .header("Authorization", self.auth_header())
            .call()
            .map_err(|e| map_err(e, path))?;
        response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_string()
            .map_err(|e| map_body_err(e, "read", path))
    }
    /// What the server knows of the signed-in user: whether the user is an
    /// administrator, the audio language the user prefers ("eng"), and what
    /// the user may do with SyncPlay.
    pub fn user_settings(&self) -> Result<(bool, Option<String>, String)> {
        let me: Me = serde_json::from_value(self.me()?).context("decode the user")?;
        let language = me
            .configuration
            .audio_language_preference
            .filter(|language| !language.is_empty());
        Ok((me.policy.is_administrator, language, me.policy.sync_play_access))
    }

    /// Sets the picture of the signed-in user. The server takes the image
    /// as base64 text, with the type of the image as the content type.
    pub fn upload_user_image(&self, bytes: &[u8], mime: &str) -> Result<()> {
        let user = self.user()?.to_string();
        // The address since server 10.9, then the one before it.
        match self.post_image_at("/UserImage", &[("userId", user.clone())], bytes, mime) {
            Err(err) if not_this_address(&err) => {
                self.post_image(&format!("/Users/{user}/Images/Primary"), bytes, mime)
            }
            answer => answer,
        }
    }

    /// Posts an image as base64 text with its type as the content type, as
    /// the server expects for the splash screen.
    pub fn post_image(&self, path: &str, bytes: &[u8], mime: &str) -> Result<()> {
        self.post_image_at(path, &[], bytes, mime)
    }

    fn post_image_at(&self, path: &str, query: &[(&str, String)], bytes: &[u8], mime: &str) -> Result<()> {
        use base64::Engine as _;
        let body = base64::engine::general_purpose::STANDARD.encode(bytes);
        self.agent
            .post(&self.url(path, query))
            .header("Authorization", self.auth_header())
            .header("Content-Type", mime)
            .send(body.as_str())
            .map(drop)
            .map_err(|e| map_err(e, path))
    }

    /// Removes the picture of the signed-in user.
    pub fn delete_user_image(&self) -> Result<()> {
        let user = self.user()?.to_string();
        // The old address only when the server does not know the new one:
        // a server that is away would be waited for twice.
        match self.call(Method::Delete, "/UserImage", &[("userId", user.clone())]) {
            Err(err) if not_this_address(&err) => {
                self.call(Method::Delete, &format!("/Users/{user}/Images/Primary"), &[])
            }
            answer => answer,
        }
    }

    /// The tag of the picture of the signed-in user; none without a picture.
    /// Asked of the server each time: the caller has just changed it.
    pub fn user_image_tag(&self) -> Result<Option<String>> {
        Ok(self.get::<Me>("/Users/Me", &[])?.primary_image_tag)
    }

    // ----- Discovery & auth -------------------------------------------------

    pub fn public_info(&self) -> Result<PublicSystemInfo> {
        self.get("/System/Info/Public", &[])
    }

    pub fn public_users(&self) -> Result<Vec<User>> {
        self.get("/Users/Public", &[])
    }

    pub fn authenticate(&self, username: &str, password: &str) -> Result<AuthResult> {
        #[derive(Serialize)]
        #[serde(rename_all = "PascalCase")]
        struct Body<'a> {
            username: &'a str,
            pw: &'a str,
        }
        self.post_json(
            "/Users/AuthenticateByName",
            &Body {
                username,
                pw: password,
            },
        )
    }

    // ----- Browsing ---------------------------------------------------------

    /// The items of a list of the signed-in user: `userId` and `params`.
    fn item_list(&self, path: &str, params: &[(&str, String)]) -> Result<Vec<Item>> {
        let mut query = vec![("userId", self.user()?.to_string())];
        query.extend_from_slice(params);
        Ok(self.get::<ItemsResult>(path, &query)?.items)
    }

    pub fn views(&self) -> Result<Vec<Item>> {
        self.item_list("/UserViews", &[])
    }

    /// The user's home screen sections in order, as set in the web client.
    pub fn home_sections(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Prefs {
            #[serde(default)]
            custom_prefs: std::collections::HashMap<String, Option<String>>,
        }
        let user = self.user()?.to_string();
        let prefs: Prefs = self.get(
            "/DisplayPreferences/usersettings",
            &[("userId", user), ("client", "emby".to_string())],
        )?;
        // All ten slots the web client keeps; past its defaults a slot is
        // empty ("none").
        Ok((0..HOME_SECTION_SLOTS)
            .map(|i| {
                prefs
                    .custom_prefs
                    .get(&format!("homesection{i}"))
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| DEFAULT_HOME_SECTIONS.get(i).copied().unwrap_or("none").to_string())
            })
            .collect())
    }

    /// Random unwatched movies and series with a backdrop, for the home hero.
    /// The query mirrors the Media Bar plugin of the web client.
    pub fn hero_items(&self, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            "/Items",
            &[
                ("includeItemTypes", "Movie,Series".to_string()),
                ("recursive", "true".to_string()),
                ("hasOverview", "true".to_string()),
                ("imageTypes", "Logo,Backdrop".to_string()),
                ("sortBy", "Random".to_string()),
                ("isPlayed", "false".to_string()),
                ("enableUserData", "true".to_string()),
                ("limit", limit.to_string()),
                (
                    "fields",
                    format!(
                        "{ITEM_FIELDS},CommunityRating,CriticRating,OfficialRating,ChildCount,\
                         RemoteTrailers"
                    ),
                ),
                ("enableImageTypes", "Primary,Backdrop,Logo".to_string()),
            ],
        )
    }

    pub fn item(&self, id: &str) -> Result<Item> {
        let user = self.user()?.to_string();
        self.get(&format!("/Items/{id}"), &[("userId", user)])
    }

    pub fn items(&self, q: &ItemQuery) -> Result<ItemsResult> {
        let user = self.user()?.to_string();
        let mut params: Vec<(&str, String)> = vec![
            ("userId", user),
            ("parentId", q.parent_id.clone().unwrap_or_default()),
            ("includeItemTypes", q.include_types.join(",")),
            (
                "recursive",
                q.recursive.map(|b| b.to_string()).unwrap_or_default(),
            ),
            ("sortBy", q.sort_by.clone().unwrap_or_default()),
            ("sortOrder", q.sort_order.clone().unwrap_or_default()),
            ("searchTerm", q.search.clone().unwrap_or_default()),
            ("limit", q.limit.map(|n| n.to_string()).unwrap_or_default()),
            (
                "startIndex",
                q.start.map(|n| n.to_string()).unwrap_or_default(),
            ),
            ("fields", q.fields.clone().unwrap_or_else(item_fields)),
            ("enableImageTypes", "Primary,Backdrop,Thumb".to_string()),
            ("imageTypeLimit", "1".to_string()),
        ];
        if let Some(filters) = &q.filters {
            params.push(("filters", filters.clone()));
        }
        if let Some(prefix) = &q.name_starts_with {
            params.push(("nameStartsWith", prefix.clone()));
        }
        if let Some(limit) = &q.name_less_than {
            params.push(("nameLessThan", limit.clone()));
        }
        if let Some(person) = &q.person_id {
            params.push(("personIds", person.clone()));
        }
        if let Some(studio) = &q.studio_id {
            params.push(("studioIds", studio.clone()));
        }
        if !q.ids.is_empty() {
            params.push(("ids", q.ids.join(",")));
        }
        params.extend(narrowing_params(q));
        self.get("/Items", &params)
    }

    pub fn resume(&self, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            "/UserItems/Resume",
            &[
                ("limit", limit.to_string()),
                ("fields", item_fields()),
                ("mediaTypes", "Video".to_string()),
                ("enableImageTypes", "Primary,Backdrop,Thumb".to_string()),
            ],
        )
    }

    pub fn next_up(&self, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            "/Shows/NextUp",
            &[
                ("limit", limit.to_string()),
                ("fields", item_fields()),
                ("enableImageTypes", "Primary,Backdrop,Thumb".to_string()),
            ],
        )
    }

    /// The newest items of a library. The server answers with a bare list.
    pub fn latest(&self, parent_id: &str, limit: usize) -> Result<Vec<Item>> {
        let user = self.user()?.to_string();
        self.get(
            "/Items/Latest",
            &[
                ("userId", user),
                ("parentId", parent_id.to_string()),
                ("limit", limit.to_string()),
                ("fields", item_fields()),
                ("enableImageTypes", "Primary,Backdrop,Thumb".to_string()),
            ],
        )
    }

    /// The genres of the items of these kinds, inside a library or (with
    /// no parent) on the whole server, by name.
    pub fn genres(&self, parent_id: Option<&str>, include_types: &[&str]) -> Result<Vec<Item>> {
        // The sort goes first: the app's race tests know the title index by
        // "includeItemTypes=Movie,Series&recursive=true&sortBy=SortName",
        // and a genre request with that text counted as one.
        let mut params = vec![
            ("sortBy", "SortName".to_string()),
            ("includeItemTypes", include_types.join(",")),
            ("recursive", "true".to_string()),
            ("enableImageTypes", "Primary".to_string()),
        ];
        if let Some(parent) = parent_id {
            params.push(("parentId", parent.to_string()));
        }
        self.item_list("/Genres", &params)
    }

    /// The languages of the audio and subtitle tracks of the items of
    /// these kinds, inside a library or (with no parent) in every library
    /// (`/Items/Filters2`, Jellyfin 12.0). Empty lists from an older server.
    pub fn language_filters(&self, parent_id: Option<&str>, include_types: &[&str]) -> Result<LanguageChoices> {
        let mut params = vec![
            ("userId", self.user()?.to_string()),
            ("includeItemTypes", include_types.join(",")),
            ("recursive", "true".to_string()),
        ];
        if let Some(parent) = parent_id {
            params.push(("parentId", parent.to_string()));
        }
        let answer: serde_json::Value = self.get("/Items/Filters2", &params)?;
        Ok(language_choices(&answer))
    }

    pub fn seasons(&self, series_id: &str) -> Result<Vec<Item>> {
        self.item_list(&format!("/Shows/{series_id}/Seasons"), &[("fields", item_fields())])
    }

    pub fn episodes(&self, series_id: &str, season_id: &str) -> Result<Vec<Item>> {
        self.item_list(
            &format!("/Shows/{series_id}/Episodes"),
            &[("seasonId", season_id.to_string()), ("fields", item_fields())],
        )
    }

    /// The next unwatched episode of a series, if any.
    pub fn series_next_up(&self, series_id: &str) -> Result<Option<Item>> {
        let items = self.item_list(
            "/Shows/NextUp",
            &[
                ("seriesId", series_id.to_string()),
                ("limit", "1".to_string()),
                ("fields", item_fields()),
            ],
        )?;
        Ok(items.into_iter().next())
    }

    /// Titles the server ranks as close to an item ("More Like This").
    pub fn similar(&self, item_id: &str, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            &format!("/Items/{item_id}/Similar"),
            &[("limit", limit.to_string()), ("fields", item_fields())],
        )
    }

    /// The studios of the titles of a library (or, with no parent, of the
    /// server), one page of them: the query's parent, kinds, letter, start
    /// and limit. The server sorts studios by name.
    pub fn studios(&self, q: &ItemQuery) -> Result<ItemsResult> {
        let mut params: Vec<(&str, String)> = vec![
            ("userId", self.user()?.to_string()),
            ("enableImageTypes", "Primary,Thumb".to_string()),
            ("imageTypeLimit", "1".to_string()),
            ("enableTotalRecordCount", "true".to_string()),
        ];
        if let Some(parent) = &q.parent_id {
            params.push(("parentId", parent.clone()));
        }
        if !q.include_types.is_empty() {
            params.push(("includeItemTypes", q.include_types.join(",")));
        }
        if let Some(prefix) = &q.name_starts_with {
            params.push(("nameStartsWith", prefix.clone()));
        }
        if let Some(limit) = &q.name_less_than {
            params.push(("nameLessThan", limit.clone()));
        }
        if let Some(start) = q.start {
            params.push(("startIndex", start.to_string()));
        }
        if let Some(limit) = q.limit {
            params.push(("limit", limit.to_string()));
        }
        self.get("/Studios", &params)
    }

    /// The collections that hold an item ("Included in", Jellyfin 12.0).
    pub fn collections_of(&self, item_id: &str, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            &format!("/Items/{item_id}/Collections"),
            &[("limit", limit.to_string()), ("fields", item_fields())],
        )
    }

    /// Episodes that have not aired yet, the soonest first.
    pub fn upcoming(&self, limit: usize) -> Result<Vec<Item>> {
        self.item_list(
            "/Shows/Upcoming",
            &[
                ("limit", limit.to_string()),
                ("fields", item_fields()),
                ("enableImageTypes", "Primary,Backdrop,Thumb".to_string()),
                ("imageTypeLimit", "1".to_string()),
            ],
        )
    }

    /// Hides an item from "Continue Watching" or "Next Up" without a change
    /// to its played state. This needs the Jellyfin Enhanced server plugin.
    pub fn hide_from_row(&self, next_up: bool, item_id: &str) -> Result<()> {
        let row = if next_up { "next-up" } else { "continue-watching" };
        self.call(Method::Post, &format!("/JellyfinEnhanced/{row}/hide/{item_id}"), &[])
    }

    /// Intro, credits and similar ranges of an item. The Intro Skipper plugin
    /// fills these on the server.
    pub fn media_segments(&self, item_id: &str) -> Result<Vec<MediaSegment>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Page {
            #[serde(default)]
            items: Vec<MediaSegment>,
        }
        let page: Page = self.get(&format!("/MediaSegments/{item_id}"), &[])?;
        Ok(page.items)
    }

    // ----- Seerr, through the Jellyfin Enhanced plugin -----------------------

    /// True when the user has a linked Seerr account for requests.
    pub fn seerr_active(&self) -> bool {
        #[derive(Deserialize)]
        struct Status {
            #[serde(default)]
            active: bool,
            #[serde(rename = "userFound", default)]
            user_found: bool,
        }
        self.get::<Status>("/JellyfinEnhanced/jellyseerr/user-status", &[])
            .map(|s| s.active && s.user_found)
            .unwrap_or(false)
    }

    /// Titles Seerr knows for a search text, in the library or not.
    pub fn seerr_search(&self, query: &str) -> Result<Vec<SeerrItem>> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            results: Vec<SeerrItem>,
        }
        let page: Page = self.get(
            "/JellyfinEnhanced/jellyseerr/search",
            &[
                ("query", query.to_string()),
                ("page", "1".to_string()),
                ("language", "en".to_string()),
            ],
        )?;
        Ok(page
            .results
            .into_iter()
            .filter(|r| r.media_type == "movie" || r.media_type == "tv")
            .collect())
    }

    /// Asks Seerr for a movie, or for all seasons of a series.
    pub fn seerr_request(&self, item: &SeerrItem) -> Result<()> {
        let body = if item.media_type == "tv" {
            serde_json::json!({ "mediaType": "tv", "mediaId": item.id, "seasons": "all" })
        } else {
            serde_json::json!({ "mediaType": "movie", "mediaId": item.id })
        };
        self.post("/JellyfinEnhanced/jellyseerr/request", &body)?;
        Ok(())
    }

    // ----- User data --------------------------------------------------------

    pub fn set_played(&self, item_id: &str, played: bool) -> Result<UserData> {
        let user = self.user()?.to_string();
        let method = if played { Method::Post } else { Method::Delete };
        self.send(
            method,
            &format!("/UserPlayedItems/{item_id}"),
            &[("userId", user)],
        )
    }

    pub fn set_favorite(&self, item_id: &str, favorite: bool) -> Result<UserData> {
        let user = self.user()?.to_string();
        let method = if favorite { Method::Post } else { Method::Delete };
        self.send(
            method,
            &format!("/UserFavoriteItems/{item_id}"),
            &[("userId", user)],
        )
    }

    /// The user's own rating of an item: liked, not liked, or none.
    pub fn set_rating(&self, item_id: &str, likes: Option<bool>) -> Result<UserData> {
        let mut query = vec![("userId", self.user()?.to_string())];
        let method = match likes {
            Some(likes) => {
                query.push(("likes", likes.to_string()));
                Method::Post
            }
            None => Method::Delete,
        };
        self.send(method, &format!("/UserItems/{item_id}/Rating"), &query)
    }

    /// The extras of a film or a show: the special features the server
    /// found next to it (behind the scenes, deleted scenes, interviews)
    /// and its trailer files. Not the trailers of the web
    /// (`Item::remote_trailers`).
    pub fn extras(&self, item_id: &str) -> Result<Vec<Item>> {
        let user = [("userId", self.user()?.to_string())];
        let (features, trailers) = std::thread::scope(|scope| {
            let trailers = scope.spawn(|| self.get::<Vec<Item>>(&format!("/Items/{item_id}/LocalTrailers"), &user));
            let features = self.get::<Vec<Item>>(&format!("/Items/{item_id}/SpecialFeatures"), &user);
            (features, trailers.join())
        });
        let mut extras = features?;
        // The trailer files are optional: the features show without them.
        extras.extend(trailers.ok().and_then(Result::ok).unwrap_or_default());
        Ok(extras)
    }

    // ----- Media URLs -------------------------------------------------------
    // Each is in `urls`, for a caller with the address of a server and no
    // client; these give it the address of this one.

    /// The address of an image of an item. The image loader sends the
    /// session with it ([`image_auth_header`]); the token is not in the URL.
    pub fn image_url(
        &self,
        item_id: &str,
        kind: &str,
        tag: Option<&str>,
        max_width: u32,
    ) -> String {
        urls::image(&self.base, item_id, kind, tag, max_width)
    }

    /// Address of an item's page in the web client.
    pub fn web_url(&self, item_id: &str) -> String {
        urls::web_item(&self.base, item_id)
    }

    /// Address of a plugin's page in the web dashboard; its settings are there.
    pub fn web_plugin_url(&self, plugin_id: &str) -> String {
        urls::web_plugin(&self.base, plugin_id)
    }

    /// The file of an item as it is, for the media source the server named
    /// for it (the id of the item itself for the one version of a file).
    pub fn stream_url(&self, item_id: &str, media_source_id: &str) -> String {
        urls::stream(&self.base, item_id, media_source_id)
    }

    pub fn user_image_url(&self, user_id: &str, tag: &str) -> String {
        urls::user_image(&self.base, user_id, tag)
    }

    // ----- Playback reporting ----------------------------------------------

    pub fn report_start(&self, p: &Progress) -> Result<()> {
        if no_report() {
            log_unsent("start", p);
            return Ok(());
        }
        self.post("/Sessions/Playing", &p.body(true)).map(drop)
    }

    pub fn report_progress(&self, p: &Progress) -> Result<()> {
        if no_report() {
            log_unsent("progress", p);
            return Ok(());
        }
        self.post("/Sessions/Playing/Progress", &p.body(true))
            .map(drop)
    }

    pub fn report_stopped(&self, p: &Progress) -> Result<()> {
        if no_report() {
            log_unsent("stopped", p);
            return Ok(());
        }
        self.post("/Sessions/Playing/Stopped", &p.body(false))
            .map(drop)
    }

    // ----- Sign-in page, Quick Connect, sign out ------------------------------

    /// What the server shows on its sign-in page. Needs no sign-in.
    pub fn branding(&self) -> Result<Branding> {
        self.get("/Branding/Configuration", &[])
    }

    /// Image the server makes from the library art, for the sign-in page.
    pub fn splashscreen_url(&self) -> String {
        urls::splashscreen(&self.base)
    }

    pub fn quick_connect_enabled(&self) -> Result<bool> {
        self.get("/QuickConnect/Enabled", &[])
    }

    /// Starts a Quick Connect sign-in: the server gives a code to show and a
    /// secret to ask with.
    pub fn quick_connect_initiate(&self) -> Result<QuickConnect> {
        self.send(Method::Post, "/QuickConnect/Initiate", &[])
    }

    /// State of a sign-in that `quick_connect_initiate` started.
    pub fn quick_connect_state(&self, secret: &str) -> Result<QuickConnect> {
        self.get("/QuickConnect/Connect", &[("secret", secret.to_string())])
    }

    /// Changes an approved Quick Connect secret into a session.
    pub fn authenticate_quick_connect(&self, secret: &str) -> Result<AuthResult> {
        #[derive(Serialize)]
        #[serde(rename_all = "PascalCase")]
        struct Body<'a> {
            secret: &'a str,
        }
        self.post_json("/Users/AuthenticateWithQuickConnect", &Body { secret })
    }

    /// Lets the device that shows `code` sign in as this user.
    pub fn quick_connect_authorize(&self, code: &str) -> Result<()> {
        self.call(
            Method::Post,
            "/QuickConnect/Authorize",
            &[("code", code.to_string()), ("userId", self.user()?.to_string())],
        )
    }

    /// Ends this session on the server; its token stops working.
    pub fn logout(&self) -> Result<()> {
        self.call(Method::Post, "/Sessions/Logout", &[])
    }
}

/// The addresses of a server that need no request and no session: for a
/// caller that has the address of a server and no client (the sign-in page
/// paints the splash image of a server it has not signed in to).
pub mod urls {
    fn base(base: &str) -> &str {
        base.trim_end_matches('/')
    }

    /// An image of an item, at most `max_width` wide.
    pub fn image(server: &str, item_id: &str, kind: &str, tag: Option<&str>, max_width: u32) -> String {
        // A few fixed widths, so the image a card asks for is the same file
        // at every window size, and the cache on disk can serve it.
        let max_width = [160, 240, 320, 400, 480, 640, 800, 1000, 1280, 1600, 1920]
            .into_iter()
            .find(|step| *step >= max_width)
            .unwrap_or(max_width);
        let mut url = format!(
            "{}/Items/{item_id}/Images/{kind}?maxWidth={max_width}&quality=90",
            base(server)
        );
        if let Some(tag) = tag {
            url.push_str("&tag=");
            url.push_str(tag);
        }
        url
    }

    pub fn user_image(server: &str, user_id: &str, tag: &str) -> String {
        format!("{}/Users/{user_id}/Images/Primary?maxWidth=96&tag={tag}", base(server))
    }

    /// An item's page in the web client.
    pub fn web_item(server: &str, item_id: &str) -> String {
        format!("{}/web/#/details?id={item_id}", base(server))
    }

    /// A plugin's page in the web dashboard.
    pub fn web_plugin(server: &str, plugin_id: &str) -> String {
        format!("{}/web/#/dashboard/plugins/{plugin_id}", base(server))
    }

    /// The file of an item as it is, for one of its media sources.
    pub fn stream(server: &str, item_id: &str, media_source_id: &str) -> String {
        format!("{}/Videos/{item_id}/stream?static=true&mediaSourceId={media_source_id}", base(server))
    }

    /// The image a server makes from its library art, for the sign-in page.
    pub fn splashscreen(server: &str) -> String {
        format!("{}/Branding/Splashscreen?format=jpg&quality=80", base(server))
    }
}

/// The user of `/Users/Me`, as far as this file reads it.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Me {
    policy: MePolicy,
    configuration: MeConfiguration,
    primary_image_tag: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct MePolicy {
    is_administrator: bool,
    /// "CreateAndJoinGroups", "JoinGroups" or "None".
    sync_play_access: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct MeConfiguration {
    audio_language_preference: Option<String>,
    play_default_audio_track: bool,
}

/// Where a title's language comes from: its original language (Jellyfin
/// 12.0, two letters as the server keeps it: "en", or several with commas)
/// and, for an episode, its series, which holds it instead.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Origin {
    original_language: Option<String>,
    series_id: Option<String>,
}

/// A 404 or 405: the server does not know the address (an older server has
/// it under another one).
fn not_this_address(err: &anyhow::Error) -> bool {
    matches!(status_of(err), Some(404 | 405))
}

/// The last `max` bytes of what a reader gives, from the start of a line
/// when bytes before them were dropped, and whether any were.
fn tail_of(mut reader: impl std::io::Read, max: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut kept: Vec<u8> = Vec::new();
    let mut cut = false;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        kept.extend_from_slice(&chunk[..read]);
        // Twice the room before the front goes: one move for each `max`
        // bytes read, not one for each chunk.
        if kept.len() > max.saturating_mul(2) {
            kept.drain(..kept.len() - max);
            cut = true;
        }
    }
    if kept.len() > max {
        kept.drain(..kept.len() - max);
        cut = true;
    }
    if cut {
        // The first line is the rest of a line: it goes.
        let line = kept.iter().position(|byte| *byte == b'\n').map_or(kept.len(), |end| end + 1);
        kept.drain(..line);
    }
    Ok((kept, cut))
}

/// The answer of the server to a request.
type Answer = ureq::http::Response<ureq::Body>;

/// Decodes the JSON body of an answer. A connection that breaks while the
/// body comes is the network; a body that is not JSON is the server's.
fn json<T: serde::de::DeserializeOwned>(mut answer: Answer, path: &str) -> Result<T> {
    answer
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .read_json::<T>()
        .map_err(|e| map_body_err(e, "decode", path))
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Branding {
    pub login_disclaimer: Option<String>,
    pub splashscreen_enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct QuickConnect {
    pub authenticated: bool,
    pub secret: String,
    pub code: String,
}

/// Slots of home sections the server keeps (`homesection0` to `9`).
pub const HOME_SECTION_SLOTS: usize = 10;

/// The web client's default home section order.
pub const DEFAULT_HOME_SECTIONS: [&str; 7] = [
    "smalllibrarytiles",
    "resume",
    "resumeaudio",
    "resumebook",
    "livetv",
    "nextup",
    "latestmedia",
];

const ITEM_FIELDS: &str =
    "Overview,PrimaryImageAspectRatio,ProductionYear,Genres,ParentId,DateCreated,Status,EndDate";


/// Quality tags on poster cards, as bits: on, resolution tag, range tag.
static QUALITY_TAGS: AtomicU8 = AtomicU8::new(0);
const TAGS_ON: u8 = 1;
const TAGS_RESOLUTION: u8 = 2;
const TAGS_RANGE: u8 = 4;

/// True when poster cards show quality tags.
pub fn quality_tags() -> bool {
    QUALITY_TAGS.load(Ordering::Relaxed) & TAGS_ON != 0
}

/// Sets if poster cards show quality tags, and which of the tags.
pub fn set_quality_tags(on: bool, resolution: bool, range: bool) {
    let bits = if on { TAGS_ON } else { 0 }
        | if resolution { TAGS_RESOLUTION } else { 0 }
        | if range { TAGS_RANGE } else { 0 };
    QUALITY_TAGS.store(bits, Ordering::Relaxed);
}

/// The item fields of a list query. The streams are large, so a query asks
/// for them only while the quality tags are on.
fn item_fields() -> String {
    if quality_tags() {
        format!("{ITEM_FIELDS},MediaStreams")
    } else {
        ITEM_FIELDS.to_string()
    }
}

/// The fields of a title in the index of the search ([`ItemQuery::fields`]):
/// those of a list, as a result shows on a card with its overview and its
/// quality tags, and the original title, which the search reads too.
pub fn catalog_fields() -> String {
    format!("{},OriginalTitle", item_fields())
}

/// A failed request. Its text is as before ("HTTP 530 at /Items"); the
/// verdict says, without the text, whether the server is there
/// (`connection::classify`).
#[derive(Clone, Debug)]
pub struct RequestError {
    pub verdict: crate::connection::Verdict,
    text: String,
    /// The error of the HTTP client, kept as the source. Shared, so the
    /// error can be kept and given to more than one caller ([`Client::me`]).
    source: Option<Arc<ureq::Error>>,
}

impl RequestError {
    #[cfg(test)]
    pub fn new(verdict: crate::connection::Verdict, text: String) -> Self {
        Self { verdict, text, source: None }
    }

    fn from_ureq(verdict: crate::connection::Verdict, text: String, source: ureq::Error) -> Self {
        Self { verdict, text, source: Some(Arc::new(source)) }
    }

    /// The status code of the answer, when the server answered.
    pub fn status(&self) -> Option<u16> {
        match self.source.as_deref() {
            Some(ureq::Error::StatusCode(code)) => Some(*code),
            _ => None,
        }
    }
}

/// The status code of the answer behind a failed request, when the error
/// came from a request of [`Client`] and the server answered.
pub fn status_of(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<RequestError>().and_then(RequestError::status)
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

/// The answer of a request that was sent with its error statuses as
/// answers: a 4xx or a 5xx becomes the error it was before, and its
/// verdict reads what a 503 says about the next try (`Retry-After`, the
/// text of a server that starts), which the error of the HTTP client
/// alone does not carry.
fn checked(answer: Result<Answer, ureq::Error>, path: &str) -> Result<Answer> {
    let mut answer = answer.map_err(|e| map_err(e, path))?;
    let code = answer.status().as_u16();
    if code < 400 {
        return Ok(answer);
    }
    let verdict = crate::connection::classify_response(&mut answer);
    let text = match code {
        401 => format!("unauthorized (401) at {path}"),
        code => format!("HTTP {code} at {path}"),
    };
    Err(RequestError::from_ureq(verdict, text, ureq::Error::StatusCode(code)).into())
}

fn map_err(err: ureq::Error, path: &str) -> anyhow::Error {
    let verdict = crate::connection::classify_ureq(&err);
    let text = match &err {
        ureq::Error::StatusCode(401) => format!("unauthorized (401) at {path}"),
        ureq::Error::StatusCode(code) => format!("HTTP {code} at {path}"),
        other => format!("{other} ({path})"),
    };
    RequestError::from_ureq(verdict, text, err).into()
}

/// An error while the body was read: a connection that broke or timed out
/// is the network, a body that is not JSON is an answer of the server. The
/// text keeps the request ("decode /Items: ...") as before.
fn map_body_err(err: ureq::Error, what: &str, path: &str) -> anyhow::Error {
    let verdict = crate::connection::classify_ureq(&err);
    RequestError::from_ureq(verdict, format!("{what} {path}: {err}"), err).into()
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Scheme, host and port of a URL, lower case, with the default port filled
/// in. `None` for anything that is not an `http(s)` URL with a host.
fn origin_of(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    // A name before `@` is login data, not the host.
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, port.parse().ok()?),
        _ => (authority, default),
    };
    (!host.is_empty()).then(|| (scheme, host.to_ascii_lowercase(), port))
}

type ImageAuth = Vec<((String, String, u16), String)>;

static IMAGE_AUTH: std::sync::Mutex<ImageAuth> = std::sync::Mutex::new(Vec::new());
/// Counts the sign-ins; the image loader retries failed images after one.
static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn register_image_auth(base: &str, header: String) {
    let Some(origin) = origin_of(base) else { return };
    let mut all = IMAGE_AUTH.lock().unwrap();
    all.retain(|(known, _)| *known != origin);
    all.push((origin, header));
    SESSIONS.fetch_add(1, Ordering::Relaxed);
}

/// Number of sessions opened so far. A change means the app connected again.
pub fn session_count() -> u64 {
    SESSIONS.load(Ordering::Relaxed)
}

/// The server answers again after an outage: images that failed may be
/// tried again at once.
pub fn reconnected() {
    SESSIONS.fetch_add(1, Ordering::Relaxed);
}

/// True when two URLs have the same scheme, host and port; false when one
/// of them is no `http(s)` URL. The session header goes with a request only
/// when its URL has the origin of the server.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (origin_of(a), origin_of(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn header_for<'a>(all: &'a ImageAuth, url: &str) -> Option<&'a str> {
    let origin = origin_of(url)?;
    all.iter().find(|(known, _)| *known == origin).map(|(_, header)| header.as_str())
}

/// The `Authorization` header for an image URL of the signed-in server, and
/// `None` for any other origin, so the token never goes to another host.
pub fn image_auth_header(url: &str) -> Option<String> {
    header_for(&IMAGE_AUTH.lock().unwrap(), url).map(str::to_string)
}

/// The `Accept-Language` of every request, from the system's preferred
/// languages: Jellyfin 12.0 localises what it can of an answer by it (the
/// names of the languages, "Default" and the like in the track titles).
/// None sends no header, and the server answers in its own language.
static ACCEPT_LANGUAGE: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Sets the languages the requests ask for, most wanted first, as the
/// system lists them ("en-US", "de-DE"); see [`crate::languages::accept_language`].
/// The app calls it once at start; an empty list sends no header.
pub fn set_preferred_languages(tags: &[String]) {
    let value = crate::languages::accept_language(tags);
    log::info!("Accept-Language: {}", value.as_deref().unwrap_or("(none)"));
    *ACCEPT_LANGUAGE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = value;
}

/// The `Accept-Language` value the requests send, if any.
pub fn accept_language() -> Option<String> {
    ACCEPT_LANGUAGE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// A request with the `Accept-Language` header when the app set one.
fn with_language<B>(request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
    match accept_language() {
        Some(value) => request.header("Accept-Language", value),
        None => request,
    }
}

/// Name of this machine for the server's list of devices. It is asked for
/// once: every request sends it. Characters that are not plain ASCII are
/// replaced, because a header value with them is refused.
fn hostname() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        std::env::var("HOSTNAME")
            .ok()
            .or_else(host_name)
            .map(|name| {
                name.chars()
                    .map(|c| if c.is_ascii_graphic() && c != '"' && c != ',' { c } else { '-' })
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Mac".to_string())
    })
}

/// The name the `hostname` tool prints, asked of the system directly. The
/// first sign-in asks for it on the UI thread before the first frame, and
/// the tool is a process to start and to wait for.
fn host_name() -> Option<String> {
    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
    }
    let mut buffer = [0u8; 256];
    // SAFETY: the call writes at most `len` bytes to `buffer`, which lives
    // for the whole call.
    let code = unsafe { gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if code != 0 {
        return None;
    }
    // A name that fills the buffer has no end mark.
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..end]).trim().to_string())
}

// ----- Types -----------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ItemQuery {
    pub parent_id: Option<String>,
    pub include_types: Vec<String>,
    pub recursive: Option<bool>,
    pub sort_by: Option<String>,
    pub sort_order: Option<String>,
    pub search: Option<String>,
    pub filters: Option<String>,
    pub name_starts_with: Option<String>,
    pub name_less_than: Option<String>,
    pub person_id: Option<String>,
    /// The items of a studio, by its id (a genre's go in `genre_ids`).
    pub studio_id: Option<String>,
    /// Only the items with these ids, in one request.
    pub ids: Vec<String>,
    /// The fields of each item, as the server names them; none for the
    /// fields of a list. [`catalog_fields`] for the index of the search.
    pub fields: Option<String>,
    pub limit: Option<usize>,
    pub start: Option<usize>,
    /// Only the items of these genres, by id.
    pub genre_ids: Vec<String>,
    /// Only the items of these production years.
    pub years: Vec<i32>,
    /// Only the items with (true) or without (false) a 4K video stream.
    pub is_4k: Option<bool>,
    /// Only the items with (true) or without (false) an HD video stream;
    /// a 4K item is HD too.
    pub is_hd: Option<bool>,
    /// Only the items with (true) or without (false) a subtitle track.
    pub has_subtitles: Option<bool>,
    /// Only the items with an audio track in one of these languages, by
    /// the code the server lists them with (Jellyfin 12.0; `/Items/Filters2`).
    pub audio_languages: Vec<String>,
    /// Only the items with a subtitle track in one of these languages.
    pub subtitle_languages: Vec<String>,
}

/// The parameters of `/Items` that narrow a query by the languages of the
/// audio and subtitle tracks (Jellyfin 12.0). The server takes several
/// codes with a comma between two and keeps an item with any of them
/// (checked on Jellyfin 12.2: "und,eng" kept seven films, "und|eng" none).
/// An older server ignores the parameters.
pub fn language_params(audio: &[String], subtitles: &[String]) -> Vec<(&'static str, String)> {
    let mut params = Vec::new();
    for (name, codes) in [("audioLanguages", audio), ("subtitleLanguages", subtitles)] {
        if !codes.is_empty() {
            params.push((name, codes.join(",")));
        }
    }
    params
}

/// The parameters of `/Items` that narrow a query by genre, year,
/// resolution, subtitles and track languages. The server takes genre ids
/// with a pipe between two and years with a comma (checked on Jellyfin 12.2).
pub fn narrowing_params(q: &ItemQuery) -> Vec<(&'static str, String)> {
    let mut params = Vec::new();
    if !q.genre_ids.is_empty() {
        params.push(("genreIds", q.genre_ids.join("|")));
    }
    if !q.years.is_empty() {
        let years: Vec<String> = q.years.iter().map(i32::to_string).collect();
        params.push(("years", years.join(",")));
    }
    for (name, value) in [("is4K", q.is_4k), ("isHd", q.is_hd), ("hasSubtitles", q.has_subtitles)] {
        if let Some(value) = value {
            params.push((name, value.to_string()));
        }
    }
    params.extend(language_params(&q.audio_languages, &q.subtitle_languages));
    params
}

/// A language a library can be narrowed to: the code the server filters
/// by ("eng") and the name to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageChoice {
    pub code: String,
    pub name: String,
}

/// The languages of the audio and of the subtitle tracks of a library's
/// items, as `/Items/Filters2` lists them on Jellyfin 12.0 and later.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageChoices {
    pub audio: Vec<LanguageChoice>,
    pub subtitles: Vec<LanguageChoice>,
}

impl LanguageChoices {
    /// True when there is nothing to pick (a server before 12.0, or a
    /// library with no tagged tracks).
    pub fn is_empty(&self) -> bool {
        self.audio.is_empty() && self.subtitles.is_empty()
    }
}

/// The choices of an answer of `/Items/Filters2`: each `NameValuePair`
/// of `AudioLanguages` and `SubtitleLanguages`, named by the app's table
/// when it knows the code, else by the server's name without the code it
/// adds in brackets ("Undetermined (und)"); sorted by name, each code once.
pub fn language_choices(answer: &serde_json::Value) -> LanguageChoices {
    let list = |key: &str| {
        let mut choices: Vec<LanguageChoice> = answer
            .get(key)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|pair| {
                let code = pair.get("Value")?.as_str()?.trim().to_string();
                if code.is_empty() {
                    return None;
                }
                let server = pair.get("Name").and_then(serde_json::Value::as_str).unwrap_or_default().trim();
                let server = match server.rsplit_once(" (") {
                    Some((name, rest)) if rest.trim_end_matches(')').eq_ignore_ascii_case(&code) => name,
                    _ => server,
                };
                let name = crate::languages::name(&code)
                    .map(str::to_string)
                    .or_else(|| (!server.is_empty()).then(|| server.to_string()))
                    .unwrap_or_else(|| code.clone());
                Some(LanguageChoice { code, name })
            })
            .collect();
        choices.sort_by_key(|choice| choice.name.to_lowercase());
        let mut seen = std::collections::HashSet::new();
        choices.retain(|choice| seen.insert(choice.code.to_lowercase()));
        choices
    };
    LanguageChoices { audio: list("AudioLanguages"), subtitles: list("SubtitleLanguages") }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PublicSystemInfo {
    pub id: String,
    pub server_name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
    pub id: String,
    pub name: String,
    pub primary_image_tag: Option<String>,
    #[serde(default)]
    pub has_password: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AuthResult {
    pub user: User,
    pub access_token: Token,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ItemsResult {
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub total_record_count: usize,
}

/// What an item is: the `Type` of the server (`BaseItemKind`). The kinds
/// the app treats in a way of their own have a variant; every other one
/// keeps the name the server gave it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Movie,
    Series,
    Season,
    Episode,
    BoxSet,
    Playlist,
    Folder,
    CollectionFolder,
    UserView,
    Video,
    MusicVideo,
    Audio,
    MusicAlbum,
    MusicArtist,
    Person,
    Trailer,
    /// A studio or a TV network (`/Studios`); its titles are a page.
    Studio,
    /// A kind with no variant, by its name; empty when the server sent none.
    Other(String),
}

impl ItemKind {
    const NAMED: [(&'static str, ItemKind); 17] = [
        ("Movie", ItemKind::Movie),
        ("Series", ItemKind::Series),
        ("Season", ItemKind::Season),
        ("Episode", ItemKind::Episode),
        ("BoxSet", ItemKind::BoxSet),
        ("Playlist", ItemKind::Playlist),
        ("Folder", ItemKind::Folder),
        ("CollectionFolder", ItemKind::CollectionFolder),
        ("UserView", ItemKind::UserView),
        ("Video", ItemKind::Video),
        ("MusicVideo", ItemKind::MusicVideo),
        ("Audio", ItemKind::Audio),
        ("MusicAlbum", ItemKind::MusicAlbum),
        ("MusicArtist", ItemKind::MusicArtist),
        ("Person", ItemKind::Person),
        ("Trailer", ItemKind::Trailer),
        ("Studio", ItemKind::Studio),
    ];

    /// True for a kind the server did not name: an item opened by its id
    /// alone, before its answer.
    pub fn is_unknown(&self) -> bool {
        self.name().is_empty()
    }

    /// The name the server uses, as in `includeItemTypes`.
    pub fn name(&self) -> &str {
        match self {
            ItemKind::Other(name) => name,
            known => Self::NAMED.iter().find(|(_, kind)| kind == known).map_or("", |(name, _)| name),
        }
    }
}

impl Default for ItemKind {
    fn default() -> Self {
        ItemKind::Other(String::new())
    }
}

impl From<&str> for ItemKind {
    fn from(name: &str) -> Self {
        Self::NAMED
            .iter()
            .find(|(known, _)| *known == name)
            .map_or_else(|| ItemKind::Other(name.to_string()), |(_, kind)| kind.clone())
    }
}

impl std::fmt::Display for ItemKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// As the server's name, so a file written with a kind (the downloads'
/// index) reads the same as when the kind was a string.
impl serde::Serialize for ItemKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for ItemKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Ok(String::deserialize(deserializer)?.as_str().into())
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "Type", default)]
    pub kind: ItemKind,
    pub collection_type: Option<String>,
    pub overview: Option<String>,
    pub production_year: Option<i32>,
    pub run_time_ticks: Option<i64>,
    pub community_rating: Option<f32>,
    pub critic_rating: Option<f32>,
    /// Streams of the file; a list query has them only while the quality
    /// tags are on.
    #[serde(default)]
    pub media_streams: Vec<MediaStream>,
    pub child_count: Option<i32>,
    pub official_rating: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    /// The genres with their ids, for a page of a genre.
    #[serde(default)]
    pub genre_items: Vec<NamedRef>,
    pub original_title: Option<String>,
    pub series_name: Option<String>,
    pub series_id: Option<String>,
    pub season_id: Option<String>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
    #[serde(default)]
    pub image_tags: ImageTags,
    #[serde(default)]
    pub backdrop_image_tags: Vec<String>,
    pub parent_backdrop_item_id: Option<String>,
    #[serde(default)]
    pub parent_backdrop_image_tags: Vec<String>,
    pub series_primary_image_tag: Option<String>,
    pub series_thumb_image_tag: Option<String>,
    pub parent_thumb_item_id: Option<String>,
    pub parent_thumb_image_tag: Option<String>,
    pub season_name: Option<String>,
    #[serde(default)]
    pub taglines: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub people: Vec<Person>,
    #[serde(default)]
    pub studios: Vec<NamedRef>,
    #[serde(default)]
    pub external_urls: Vec<NamedRef>,
    #[serde(default)]
    pub media_sources: Vec<MediaSource>,
    #[serde(default)]
    pub remote_trailers: Vec<NamedRef>,
    /// Ids of the item at other sites: "Tmdb", "Tvdb", "Imdb".
    #[serde(default)]
    pub provider_ids: std::collections::HashMap<String, Option<String>>,
    /// "Continuing" or "Ended" for a series.
    pub status: Option<String>,
    pub end_date: Option<String>,
    /// When the film came out or the episode airs ("2026-11-25T00:00:00Z").
    pub premiere_date: Option<String>,
    /// "Virtual" for an episode the server knows of and has no file for.
    pub location_type: Option<String>,
    /// What an extra is: "BehindTheScenes", "DeletedScene", "Trailer".
    pub extra_type: Option<String>,
    #[serde(default)]
    pub user_data: UserData,
}

/// Whether the server has the file of an episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Here,
    /// Aired, and the server has no file.
    Missing,
    /// Airs on a later day; the server has no file yet.
    Unaired,
}

/// What a marked range is (the server's `MediaSegmentType`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub enum SegmentKind {
    Intro,
    Outro,
    Recap,
    Preview,
    Commercial,
    #[default]
    #[serde(other)]
    Unknown,
}

impl SegmentKind {
    /// The server's name, as the events and the lights helper carry it.
    pub fn name(self) -> &'static str {
        match self {
            SegmentKind::Intro => "Intro",
            SegmentKind::Outro => "Outro",
            SegmentKind::Recap => "Recap",
            SegmentKind::Preview => "Preview",
            SegmentKind::Commercial => "Commercial",
            SegmentKind::Unknown => "Unknown",
        }
    }
}

/// A marked range of an item, such as its intro.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaSegment {
    #[serde(rename = "Type")]
    pub kind: SegmentKind,
    start_ticks: i64,
    end_ticks: i64,
}

impl MediaSegment {
    pub fn start_secs(&self) -> f64 {
        self.start_ticks as f64 / TICKS_PER_SECOND as f64
    }

    pub fn end_secs(&self) -> f64 {
        self.end_ticks as f64 / TICKS_PER_SECOND as f64
    }
}

/// A search result from Seerr (TMDB data).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeerrItem {
    pub id: i64,
    /// "movie" or "tv".
    #[serde(default)]
    pub media_type: String,
    title: Option<String>,
    name: Option<String>,
    pub poster_path: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    pub vote_average: Option<f32>,
    pub media_info: Option<SeerrMediaInfo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeerrMediaInfo {
    /// 2 pending, 3 processing, 4 partly available, 5 available.
    pub status: Option<i32>,
    pub jellyfin_media_id: Option<String>,
}

impl SeerrItem {
    pub fn display_name(&self) -> String {
        self.title
            .clone()
            .or_else(|| self.name.clone())
            .unwrap_or_default()
    }

    pub fn year(&self) -> Option<String> {
        self.release_date
            .as_deref()
            .or(self.first_air_date.as_deref())
            .and_then(|d| d.get(..4))
            .map(str::to_string)
    }

    pub fn poster_url(&self) -> Option<String> {
        self.poster_path
            .as_deref()
            .map(|path| format!("https://image.tmdb.org/t/p/w400{path}"))
    }

    pub fn status(&self) -> Option<i32> {
        self.media_info.as_ref().and_then(|m| m.status)
    }

    /// Id of the matching library item, when the title is in the library.
    pub fn library_id(&self) -> Option<&str> {
        self.media_info
            .as_ref()
            .and_then(|m| m.jellyfin_media_id.as_deref())
            .filter(|id| !id.is_empty())
    }
}

/// What a person did on an item (the server's `PersonKind`). The kinds
/// the app treats in a way of their own have a variant; a crew credit of
/// another kind keeps its name, which the credits show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonKind {
    Actor,
    GuestStar,
    Director,
    Writer,
    Creator,
    /// Another kind by its name ("Producer", "Composer", ...);
    /// empty when the server sent none.
    Other(String),
}

impl Default for PersonKind {
    fn default() -> Self {
        PersonKind::Other(String::new())
    }
}

impl PersonKind {
    /// The server's name of the kind.
    pub fn name(&self) -> &str {
        match self {
            PersonKind::Actor => "Actor",
            PersonKind::GuestStar => "GuestStar",
            PersonKind::Director => "Director",
            PersonKind::Writer => "Writer",
            PersonKind::Creator => "Creator",
            PersonKind::Other(name) => name,
        }
    }
}

impl From<&str> for PersonKind {
    fn from(name: &str) -> Self {
        match name {
            "Actor" => PersonKind::Actor,
            "GuestStar" => PersonKind::GuestStar,
            "Director" => PersonKind::Director,
            "Writer" => PersonKind::Writer,
            "Creator" => PersonKind::Creator,
            other => PersonKind::Other(other.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for PersonKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Ok(String::deserialize(deserializer)?.as_str().into())
    }
}

/// A cast or crew member of an item.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    #[serde(rename = "Type")]
    pub kind: PersonKind,
    pub primary_image_tag: Option<String>,
}

/// A name with an optional link or id (studios, external links, trailers).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct NamedRef {
    pub name: Option<String>,
    pub url: Option<String>,
    /// The id of a studio or a genre.
    pub id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaSource {
    pub media_streams: Vec<MediaStream>,
    /// File name and path; the quality tags read stub, 3D and IMAX hints here.
    pub path: Option<String>,
    pub name: Option<String>,
    /// "mkv", "mp4"; a list of names for some files ("mov,mp4,m4a").
    pub container: Option<String>,
    // The fields below are what the answer to `PlaybackInfo` adds.
    pub id: String,
    pub supports_direct_play: bool,
    pub supports_direct_stream: bool,
    pub supports_transcoding: bool,
    /// Relative to the server, with the token in its query.
    pub transcoding_url: Option<String>,
    pub transcoding_container: Option<String>,
    pub transcoding_sub_protocol: Option<String>,
    /// Bits per second of the file.
    pub bitrate: Option<u64>,
    pub default_audio_stream_index: Option<i64>,
    pub default_subtitle_stream_index: Option<i64>,
    /// Size of the file in bytes.
    pub size: Option<u64>,
}

/// What a stream of a media source carries (the server's `Type`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    /// Cover art, data and lyric streams, and any type a newer server adds.
    #[default]
    #[serde(other)]
    Other,
}

impl From<&str> for StreamKind {
    fn from(name: &str) -> Self {
        match name {
            "Video" => StreamKind::Video,
            "Audio" => StreamKind::Audio,
            "Subtitle" => StreamKind::Subtitle,
            _ => StreamKind::Other,
        }
    }
}

/// How a subtitle gets to the player, in an answer to `PlaybackInfo`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum SubtitleDelivery {
    /// In the stream.
    Embed,
    /// A file at `delivery_url`.
    External,
    /// Burned into the picture.
    Encode,
    /// HLS segments, and any method a newer server adds.
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaStream {
    #[serde(rename = "Type")]
    pub kind: StreamKind,
    /// Place of the stream in the media source; a remote control names a
    /// track by it.
    pub index: i64,
    pub display_title: Option<String>,
    pub is_default: bool,
    /// Three-letter language code, such as "eng".
    pub language: Option<String>,
    /// "SDR", "HDR10", "HDR10Plus", "HLG", "DOVI" and its variants.
    pub video_range_type: Option<String>,
    // The fields below are what the quality tags of the plugin read.
    pub codec: Option<String>,
    pub codec_tag: Option<String>,
    pub profile: Option<String>,
    pub title: Option<String>,
    pub channels: Option<i32>,
    pub channel_layout: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// In a file of its own, beside the media file.
    pub is_external: bool,
    /// The file of an external stream, on the server.
    pub path: Option<String>,
    /// A subtitle of text (SubRip, ASS, VTT); false for an image track.
    pub is_text_subtitle_stream: bool,
    /// A forced subtitle (signs and foreign speech only).
    pub is_forced: bool,
    /// Subtitles for the deaf and hard of hearing (SDH).
    pub is_hearing_impaired: bool,
    /// How a subtitle gets to the player; only in an answer to
    /// `PlaybackInfo`.
    pub delivery_method: Option<SubtitleDelivery>,
    pub delivery_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ImageTags {
    pub primary: Option<String>,
    pub thumb: Option<String>,
    pub logo: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserData {
    pub playback_position_ticks: i64,
    pub played: bool,
    pub is_favorite: bool,
    /// The user's own rating: liked, not liked, or none.
    pub likes: Option<bool>,
    pub unplayed_item_count: Option<i32>,
    pub played_percentage: Option<f32>,
}

impl Item {
    pub fn is_playable(&self) -> bool {
        // A trailer here is a file next to the film (`Client::extras`).
        matches!(self.kind, ItemKind::Movie | ItemKind::Episode | ItemKind::Video | ItemKind::MusicVideo | ItemKind::Trailer)
    }

    /// True for an item a download can take: playable, and with a file on
    /// the server (a missing episode has none).
    pub fn has_file(&self) -> bool {
        self.is_playable() && !self.is_missing()
    }

    pub fn is_series(&self) -> bool {
        self.kind == ItemKind::Series
    }

    /// The server has no file for the item (an episode it lists from the
    /// metadata of the show, when the user asked for missing episodes).
    pub fn is_missing(&self) -> bool {
        self.location_type.as_deref() == Some("Virtual")
    }

    /// Whether the file is here; `today` is the day as "2026-12-06". An
    /// episode with no file and no date counts as missing.
    pub fn availability(&self, today: &str) -> Availability {
        if !self.is_missing() {
            return Availability::Here;
        }
        match self.premiere_date.as_deref().and_then(|date| date.get(..10)) {
            Some(day) if day > today => Availability::Unaired,
            _ => Availability::Missing,
        }
    }

    /// "Missing", or "Airs 25 Dec 2026" for an episode not aired yet;
    /// none for an item with a file.
    pub fn availability_label(&self, today: &str) -> Option<String> {
        match self.availability(today) {
            Availability::Here => None,
            Availability::Missing => Some("Missing".to_string()),
            Availability::Unaired => Some(match self.premiere_label() {
                Some(day) => format!("Airs {day}"),
                None => "Not aired yet".to_string(),
            }),
        }
    }

    /// What an extra is, in words: "Behind the scenes" for
    /// "BehindTheScenes". None for an item that is no extra, or one the
    /// server could not name.
    pub fn extra_label(&self) -> Option<String> {
        let kind = self.extra_type.as_deref().filter(|kind| !kind.is_empty() && *kind != "Unknown")?;
        let mut label = String::with_capacity(kind.len() + 4);
        for (n, letter) in kind.chars().enumerate() {
            if letter.is_uppercase() && n > 0 {
                label.push(' ');
                label.extend(letter.to_lowercase());
            } else {
                label.push(letter);
            }
        }
        Some(label)
    }

    pub fn runtime_secs(&self) -> Option<i64> {
        self.run_time_ticks.map(|t| t / TICKS_PER_SECOND)
    }

    pub fn resume_secs(&self) -> i64 {
        self.user_data.playback_position_ticks / TICKS_PER_SECOND
    }

    /// Progress in 0..=1 when the item has been partially watched.
    pub fn progress(&self) -> Option<f32> {
        let pos = self.user_data.playback_position_ticks;
        let total = self.run_time_ticks?;
        (pos > 0 && total > 0).then(|| (pos as f32 / total as f32).clamp(0., 1.))
    }

    /// Poster-style image: own primary, else the series poster for episodes.
    pub fn poster_url(&self, client: &Client, width: u32) -> Option<String> {
        if let Some(tag) = &self.image_tags.primary {
            return Some(client.image_url(&self.id, "Primary", Some(tag), width));
        }
        match (&self.series_id, &self.series_primary_image_tag) {
            (Some(series), Some(tag)) => {
                Some(client.image_url(series, "Primary", Some(tag), width))
            }
            _ => None,
        }
    }

    /// Wide image in the order the web client uses for home rows: the item's
    /// thumb, the series thumb, a backdrop, then the episode still.
    pub fn wide_url(&self, client: &Client, width: u32) -> Option<String> {
        if let Some(tag) = &self.image_tags.thumb {
            return Some(client.image_url(&self.id, "Thumb", Some(tag), width));
        }
        if let (Some(series), Some(tag)) = (&self.series_id, &self.series_thumb_image_tag) {
            return Some(client.image_url(series, "Thumb", Some(tag), width));
        }
        if let (Some(parent), Some(tag)) = (&self.parent_thumb_item_id, &self.parent_thumb_image_tag)
        {
            return Some(client.image_url(parent, "Thumb", Some(tag), width));
        }
        if let Some(tag) = self.backdrop_image_tags.first() {
            return Some(client.image_url(&self.id, "Backdrop", Some(tag), width));
        }
        if let (Some(parent), Some(tag)) = (
            &self.parent_backdrop_item_id,
            self.parent_backdrop_image_tags.first(),
        ) {
            return Some(client.image_url(parent, "Backdrop", Some(tag), width));
        }
        if self.kind == ItemKind::Episode
            && let Some(tag) = &self.image_tags.primary
        {
            return Some(client.image_url(&self.id, "Primary", Some(tag), width));
        }
        None
    }

    /// The day of the premiere as a card shows it: "25 Nov 2026".
    pub fn premiere_label(&self) -> Option<String> {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let date = self.premiere_date.as_deref()?;
        let year: i32 = date.get(..4)?.parse().ok()?;
        let month: usize = date.get(5..7)?.parse().ok()?;
        let day: u32 = date.get(8..10)?.parse().ok()?;
        let month = MONTHS.get(month.checked_sub(1)?)?;
        Some(format!("{day} {month} {year}"))
    }

    /// The year line of a card: "2014", or "2011 - Present" for a series.
    pub fn year_label(&self) -> Option<String> {
        let start = self.production_year?;
        if !self.is_series() {
            return Some(start.to_string());
        }
        if self.status.as_deref() == Some("Continuing") {
            return Some(format!("{start} - Present"));
        }
        let end = self
            .end_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<i32>().ok());
        match end {
            Some(end) if end != start => Some(format!("{start} - {end}")),
            _ => Some(start.to_string()),
        }
    }

    /// The streams of one kind in file order.
    pub fn streams(&self, kind: StreamKind) -> Vec<&MediaStream> {
        self.media_sources
            .first()
            .map_or(&self.media_streams, |source| &source.media_streams)
            .iter()
            .filter(|s| s.kind == kind)
            .collect()
    }

    /// Display title of the first stream of a kind; the default one wins.
    pub fn stream_title(&self, kind: StreamKind) -> Option<String> {
        let streams = self.streams(kind);
        let shown = streams.iter().find(|s| s.is_default).or(streams.first())?;
        shown.display_title.clone()
    }

    /// Names of the people of one kind, in credit order, without repeats.
    pub fn people_of(&self, kind: &PersonKind) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for person in self.people.iter().filter(|p| &p.kind == kind) {
            if !names.contains(&person.name) {
                names.push(person.name.clone());
            }
        }
        names
    }

    pub fn logo_url(&self, client: &Client, width: u32) -> Option<String> {
        let tag = self.image_tags.logo.as_deref()?;
        Some(client.image_url(&self.id, "Logo", Some(tag), width))
    }

    pub fn backdrop_url(&self, client: &Client, width: u32) -> Option<String> {
        if let Some(tag) = self.backdrop_image_tags.first() {
            return Some(client.image_url(&self.id, "Backdrop", Some(tag), width));
        }
        match (
            &self.parent_backdrop_item_id,
            self.parent_backdrop_image_tags.first(),
        ) {
            (Some(parent), Some(tag)) => {
                Some(client.image_url(parent, "Backdrop", Some(tag), width))
            }
            _ => None,
        }
    }

    /// "S2:E5" style label for episodes.
    pub fn episode_code(&self) -> Option<String> {
        match (self.parent_index_number, self.index_number) {
            (Some(s), Some(e)) => Some(format!("S{s}:E{e}")),
            (None, Some(e)) => Some(format!("E{e}")),
            _ => None,
        }
    }

    /// Title used for the player window.
    pub fn display_title(&self) -> String {
        match (&self.series_name, self.episode_code()) {
            (Some(series), Some(code)) => format!("{series} · {code} · {}", self.name),
            (Some(series), None) => format!("{series} · {}", self.name),
            _ => match self.production_year {
                Some(year) if self.kind == ItemKind::Movie => format!("{} ({year})", self.name),
                _ => self.name.clone(),
            },
        }
    }
}

/// Playback state reported back to the server.
#[derive(Clone, Debug)]
pub struct Progress {
    pub item_id: String,
    pub play_session_id: String,
    pub position_ticks: i64,
    pub paused: bool,
    /// Volume from 0 to 100 and mute, for a device that controls this one.
    pub volume: i64,
    pub muted: bool,
    /// "DirectPlay", "DirectStream" or "Transcode".
    pub play_method: String,
    pub media_source_id: String,
}

impl Progress {
    fn body(&self, with_state: bool) -> serde_json::Value {
        let mut body = serde_json::json!({
            "ItemId": self.item_id,
            "MediaSourceId": if self.media_source_id.is_empty() { &self.item_id } else { &self.media_source_id },
            "PlaySessionId": self.play_session_id,
            "PositionTicks": self.position_ticks,
            "PlayMethod": if self.play_method.is_empty() { "DirectPlay" } else { self.play_method.as_str() },
            "CanSeek": true,
        });
        if with_state {
            body["IsPaused"] = serde_json::Value::Bool(self.paused);
            body["VolumeLevel"] = serde_json::Value::from(self.volume);
            body["IsMuted"] = serde_json::Value::Bool(self.muted);
        }
        body
    }
}

pub fn format_duration(secs: i64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_runtime(secs: i64) -> String {
    // A clip under a minute: "20 s", not "0m".
    if (1..60).contains(&secs) {
        return format!("{secs} s");
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

// ----- Player timeline: chapters, preview images, what plays next ------------

/// A named point in a video.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Chapter {
    #[serde(default)]
    pub start_position_ticks: i64,
    #[serde(default)]
    pub name: String,
}

impl Chapter {
    pub fn start_secs(&self) -> f64 {
        self.start_position_ticks as f64 / TICKS_PER_SECOND as f64
    }
}

/// The preview images of a video ("trickplay"): sheets of small frames, one
/// frame for each `interval` of the video.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Trickplay {
    /// Size of one frame.
    pub width: u32,
    pub height: u32,
    /// Frames in one row and in one column of a sheet.
    pub tile_width: u32,
    pub tile_height: u32,
    #[serde(default)]
    pub thumbnail_count: u32,
    /// Milliseconds between two frames.
    pub interval: u32,
}

/// What the player timeline shows for one item.
#[derive(Clone, Debug, Default)]
pub struct TimelineInfo {
    pub chapters: Vec<Chapter>,
    pub trickplay: Option<Trickplay>,
    /// The audio track for the user, as its place among the audio tracks of
    /// the file, from 1 (the way mpv counts them): a track in the audio
    /// language of the user, else the track the server names.
    pub default_audio: Option<i64>,
    /// The subtitle the server chose for the user, counted the same way:
    /// `Some(None)` is no subtitle, `None` is unknown.
    pub default_subtitle: Option<Option<i64>>,
}

impl Client {
    /// The audio language the user prefers (`/Users/Me`); none when the
    /// user plays the default track of the file whatever its language, or
    /// when the server did not answer.
    pub fn audio_language(&self) -> Option<String> {
        let audio = self.get::<Me>("/Users/Me", &[]).ok()?.configuration;
        audio
            .audio_language_preference
            .filter(|language| !language.is_empty() && !audio.play_default_audio_track)
    }

    /// The language an audio track should be in for an item, as
    /// [`Self::audio_language`] gives it, with "Original language" (Jellyfin
    /// 12.0) turned into the item's original language. None when the user
    /// has no preference or the title names no original language: the
    /// track the server names plays (the server makes the same choice).
    pub fn audio_language_for(&self, item_id: &str) -> Option<String> {
        let preference = self.audio_language()?;
        if !crate::languages::is_original(&preference) {
            return Some(preference);
        }
        let user = self.user().ok()?.to_string();
        let origin: Origin = self.get(&format!("/Items/{item_id}"), &[("userId", user)]).ok()?;
        self.wanted_audio(&preference, &origin)
    }

    /// The language of the preference for a title of this origin. An
    /// episode has no original language of its own on Jellyfin 12.2 (its
    /// series has), so its series is asked when the setting needs it.
    fn wanted_audio(&self, preference: &str, origin: &Origin) -> Option<String> {
        if !crate::languages::is_original(preference) {
            return crate::languages::wanted_audio(preference, None);
        }
        let own = origin.original_language.as_deref().filter(|list| !list.trim().is_empty());
        let inherited = || {
            let series = origin.series_id.as_deref().filter(|id| !id.is_empty())?;
            let user = self.user().ok()?.to_string();
            self.get::<Origin>(&format!("/Items/{series}"), &[("userId", user)]).ok()?.original_language
        };
        match own {
            Some(own) => crate::languages::wanted_audio(preference, Some(own)),
            None => crate::languages::wanted_audio(preference, inherited().as_deref()),
        }
    }

    /// Chapters and preview images of an item. The lists of items leave
    /// these out, because they are large.
    pub fn timeline_info(&self, item_id: &str) -> Result<TimelineInfo> {
        self.timeline_info_for(item_id, None)
    }

    /// The same for one version of the item (`source_id`, a media source):
    /// the default tracks are those of that file. None is the item's own.
    /// The preview images stay the item's own.
    pub fn timeline_info_for(&self, item_id: &str, source_id: Option<&str>) -> Result<TimelineInfo> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Full {
            #[serde(default)]
            chapters: Vec<Chapter>,
            /// Media source id, then frame width, then the sheet layout.
            #[serde(default)]
            trickplay: std::collections::HashMap<
                String,
                std::collections::HashMap<String, serde_json::Value>,
            >,
            #[serde(default)]
            media_sources: Vec<MediaSource>,
            #[serde(flatten)]
            origin: Origin,
        }
        let user = self.user()?.to_string();
        let full: Full = self.get(&format!("/Items/{item_id}"), &[("userId", user)])?;
        let widths = full
            .trickplay
            .get(item_id)
            .or_else(|| full.trickplay.values().next());
        // The smallest frames are enough for a preview over the timeline.
        let trickplay = widths.and_then(|widths| {
            widths
                .values()
                .filter_map(|v| serde_json::from_value::<Trickplay>(v.clone()).ok())
                .filter(|t| t.width > 0 && t.height > 0 && t.interval > 0)
                .filter(|t| t.tile_width > 0 && t.tile_height > 0)
                .min_by_key(|t| t.width)
        });
        // The audio settings of the user, read now so a change made a
        // moment ago in another client counts; "Original language" turns
        // into the language of this title.
        let language = self.audio_language().and_then(|preference| self.wanted_audio(&preference, &full.origin));
        // The file that plays: the version asked for, else the item's own.
        let played = crate::versions::pick(&full.media_sources, item_id, source_id);
        let default_audio = played.and_then(|source| {
            let tracks: Vec<&MediaStream> = source
                .media_streams
                .iter()
                .filter(|stream| stream.kind == StreamKind::Audio && !stream.is_external)
                .collect();
            // A track in the language of the user comes first. The server
            // can name another one: it remembers the track of an earlier
            // playback, also when that was the default track of the file.
            // "ger" and "deu" are one language (`languages`).
            let speaks = |track: &MediaStream, language: &str| {
                track.language.as_deref().is_some_and(|l| crate::languages::same_language(l, language))
            };
            let preferred = language
                .as_deref()
                .and_then(|language| tracks.iter().position(|t| speaks(t, language)));
            let chosen = source
                .default_audio_stream_index
                .and_then(|wanted| tracks.iter().position(|t| t.index == wanted));
            preferred.or(chosen).map(|place| place as i64 + 1)
        });
        let default_subtitle = played.and_then(|source| {
            let Some(wanted) = source.default_subtitle_stream_index.filter(|i| *i >= 0) else {
                return Some(None);
            };
            // A subtitle in a file of its own is not in the stream mpv plays.
            crate::playback::mpv_id(&source.media_streams, StreamKind::Subtitle, wanted).map(Some)
        });
        Ok(TimelineInfo {
            chapters: full.chapters,
            trickplay,
            default_audio,
            default_subtitle,
        })
    }

    /// Address of one sheet of preview images. The server wants the session
    /// for these; the image loader sends the header (see [`image_auth_header`]),
    /// so the token is not in the URL.
    pub fn trickplay_url(&self, item_id: &str, width: u32, sheet: u32) -> String {
        self.url(&format!("/Videos/{item_id}/Trickplay/{width}/{sheet}.jpg"), &[])
    }

    /// The episodes that follow an episode in its series, in order.
    pub fn episodes_after(&self, series_id: &str, episode_id: &str) -> Result<Vec<Item>> {
        let mut episodes = self.item_list(
            &format!("/Shows/{series_id}/Episodes"),
            &[
                ("startItemId", episode_id.to_string()),
                ("limit", "50".to_string()),
                ("fields", ITEM_FIELDS.to_string()),
            ],
        )?;
        // An episode with no file cannot play (the server lists those
        // for a user who asked for missing episodes).
        episodes.retain(|item| item.id != episode_id && !item.is_missing());
        Ok(episodes)
    }

    /// The episodes of one season of a series, by the number of the season;
    /// every episode of the series with no number.
    pub fn season_episodes(&self, series_id: &str, season: Option<i32>) -> Result<Vec<Item>> {
        // No number is an empty value, which leaves the name out of the URL.
        let season = season.map(|season| season.to_string()).unwrap_or_default();
        self.item_list(
            &format!("/Shows/{series_id}/Episodes"),
            &[("fields", ITEM_FIELDS.to_string()), ("season", season)],
        )
    }

    /// The episodes a series stands for in a play queue: the next unwatched
    /// one and those after it, or the first ones when all are watched.
    pub fn series_queue(&self, series_id: &str) -> Result<Vec<Item>> {
        if let Some(next) = self.series_next_up(series_id)? {
            let mut episodes = self.episodes_after(series_id, &next.id)?;
            episodes.insert(0, next);
            return Ok(episodes);
        }
        let mut episodes = self.item_list(
            &format!("/Shows/{series_id}/Episodes"),
            &[("limit", "50".to_string()), ("fields", ITEM_FIELDS.to_string())],
        )?;
        episodes.retain(|item| !item.is_missing());
        Ok(episodes)
    }
}

/// Today as the server writes a day: "2026-12-06" (for
/// [`Item::availability`]).
pub fn today() -> String {
    jiff::Zoned::now().date().to_string()
}

/// `BLOOM_NO_REPORT` keeps playback from the server's records, so a test
/// does not move a resume point or mark an item as played.
pub fn no_report() -> bool {
    crate::options::options().no_report
}

/// With the reports off, the log still shows what would go to the server,
/// so a test can check their order.
fn log_unsent(kind: &str, p: &Progress) {
    log::debug!(
        "report {kind} (not sent): item {} session {} at {} s",
        p.item_id,
        &p.play_session_id[..p.play_session_id.len().min(8)],
        p.position_ticks / TICKS_PER_SECOND
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An episode the server lists with no file is missing, or not aired
    /// yet when its day is after today; the user's own rating is read.
    #[test]
    fn an_episode_with_no_file_is_missing_or_not_aired_yet() {
        let episode = |location: &str, date: &str| -> Item {
            serde_json::from_value(serde_json::json!({
                "Id": "e", "Type": "Episode", "LocationType": location, "PremiereDate": date,
                "UserData": { "Likes": false }
            }))
            .unwrap()
        };
        let day = "2026-12-06";
        assert_eq!(episode("FileSystem", "2026-12-20T00:00:00Z").availability(day), Availability::Here);
        assert_eq!(episode("Virtual", "2026-12-05T00:00:00Z").availability(day), Availability::Missing);
        assert_eq!(episode("Virtual", "2026-12-06T00:00:00Z").availability(day), Availability::Missing);
        assert_eq!(episode("Virtual", "2026-12-07T00:00:00Z").availability(day), Availability::Unaired);
        assert_eq!(episode("Virtual", "").availability(day), Availability::Missing);
        // A download takes only an episode with a file.
        assert!(!episode("Virtual", "").has_file() && episode("FileSystem", "").has_file());
        assert_eq!(episode("Virtual", "").user_data.likes, Some(false));
        let plain: Item = serde_json::from_value(serde_json::json!({ "Id": "e" })).unwrap();
        assert_eq!((plain.availability(day), plain.user_data.likes), (Availability::Here, None));
        assert_eq!(today().len(), 10);
    }

    #[test]
    fn an_extra_is_named_in_words() {
        let extra = |kind: Option<&str>| Item { extra_type: kind.map(str::to_string), ..Default::default() };
        assert_eq!(extra(Some("BehindTheScenes")).extra_label().as_deref(), Some("Behind the scenes"));
        assert_eq!(extra(Some("DeletedScene")).extra_label().as_deref(), Some("Deleted scene"));
        assert_eq!(extra(Some("Trailer")).extra_label().as_deref(), Some("Trailer"));
        assert_eq!(extra(Some("Unknown")).extra_label(), None);
        assert_eq!(extra(None).extra_label(), None);
    }


    #[test]
    fn a_kind_keeps_the_name_of_the_server() {
        let item: Item = serde_json::from_str(r#"{"Id":"1","Type":"Episode"}"#).unwrap();
        assert_eq!(item.kind, ItemKind::Episode);
        for (name, kind) in ItemKind::NAMED {
            assert_eq!(ItemKind::from(name), kind);
            assert_eq!(kind.name(), name);
        }
        // A kind with no variant is not lost, and no kind is not a kind.
        let item: Item = serde_json::from_str(r#"{"Id":"1","Type":"LiveTvChannel"}"#).unwrap();
        assert_eq!(item.kind.name(), "LiveTvChannel");
        assert!(!item.kind.is_unknown());
        let item: Item = serde_json::from_str(r#"{"Id":"1"}"#).unwrap();
        assert!(item.kind.is_unknown());
    }

    /// A server that answers every request with `head` and `body`, then
    /// closes the connection. `body` may be shorter than the head says. It
    /// ends with the test.
    struct Sender {
        port: u16,
        requests: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Sender {
        fn start(head: &'static str, body: &'static str) -> Self {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stopping = stop.clone();
            let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = requests.clone();
            let thread = std::thread::spawn(move || {
                for mut stream in crate::test_net::connections(listener, stopping) {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer);
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                    let _ = stream.flush();
                    // Closed with the rest of the body never sent.
                }
            });
            Self { port, requests, stop, thread: Some(thread) }
        }

        fn client(&self) -> Client {
            Client::new(&format!("http://127.0.0.1:{}", self.port), "d")
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    /// A 503 says when to try again, or that the server starts; the
    /// status and the text of the error are as before. The probe of the
    /// offline state reads the same.
    #[test]
    fn a_503_carries_what_it_says_about_the_next_try() {
        use crate::connection::{Verdict, Why, classify, probe};
        let failed = |sender: &Sender| sender.client().get::<serde_json::Value>("/Items", &[]).unwrap_err();
        let later = Sender::start("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 7\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let err = failed(&later);
        assert_eq!(classify(&err), Verdict::Unreachable(Why::Later { secs: 7 }));
        assert_eq!((status_of(&err), err.to_string().as_str()), (Some(503), "HTTP 503 at /Items"));
        assert_eq!(probe(&format!("http://127.0.0.1:{}", later.port), ""), Err(Why::Later { secs: 7 }));
        // Jellyfin 12.4 while it starts (measured 2026-12-06).
        let starting = Sender::start(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n",
            "Jellyfin Server is loading. Please try again shortly.",
        );
        assert_eq!(classify(&failed(&starting)), Verdict::Unreachable(Why::Starting));
        assert_eq!(probe(&format!("http://127.0.0.1:{}", starting.port), ""), Err(Why::Starting));
        let post = starting.client().post_json::<_, serde_json::Value>("/Items", &serde_json::json!({})).unwrap_err();
        assert_eq!(classify(&post), Verdict::Unreachable(Why::Starting));
        // The other statuses are what they were.
        let gone = Sender::start("HTTP/1.1 404 Not Found\r\nRetry-After: 7\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let err = failed(&gone);
        assert_eq!((classify(&err), status_of(&err), err.to_string().as_str()), (Verdict::Answered, Some(404), "HTTP 404 at /Items"));
        assert_eq!(probe(&format!("http://127.0.0.1:{}", gone.port), ""), Ok(()));
        let denied = Sender::start("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let err = failed(&denied);
        assert_eq!((classify(&err), err.to_string().as_str()), (Verdict::Unauthorized, "unauthorized (401) at /Items"));
    }

    /// An answer of more than the 10 MB the HTTP client reads by itself:
    /// the titles of a large library, a server log of a busy day. Both
    /// came back as an error, and the search had no index.
    #[test]
    fn an_answer_over_ten_megabytes_is_read() {
        const LETTERS: usize = 11 * 1024 * 1024;
        let body: &'static str = Box::leak(format!("\"{}\"", "a".repeat(LETTERS)).into_boxed_str());
        let head: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                .into_boxed_str(),
        );
        let server = Sender::start(head, body);
        let text: String = server.client().get("/Items", &[]).unwrap_or_else(|err| panic!("{err:#}"));
        assert_eq!(text.len(), LETTERS);
        let log = server.client().get_text("/System/Logs/Log", &[]).unwrap_or_else(|err| panic!("{err:#}"));
        assert_eq!(log.len(), body.len());
    }

    /// The user of a session is asked for once by all who ask within a
    /// moment, and so is an error: with the server in trouble, four
    /// callers do not wait for four answers. Another token asks again.
    #[test]
    fn the_user_of_a_session_is_asked_for_once() {
        let server = Sender::start(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n",
            "{\"Id\":\"u1\"}",
        );
        let client = server.client().with_session("t", "u1");
        let clone = client.clone();
        assert_eq!(client.me().unwrap()["Id"], "u1");
        assert_eq!(clone.me().unwrap()["Id"], "u1");
        assert_eq!(server.requests(), 1);
        client.with_session("other", "u2").me().unwrap();
        assert_eq!(server.requests(), 2);

        let down = Sender::start("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let client = down.client().with_session("t", "u1");
        let first = client.me().unwrap_err();
        let second = client.clone().me().unwrap_err();
        assert_eq!(down.requests(), 1, "each caller waited for an answer of its own");
        assert_eq!((status_of(&first), status_of(&second)), (Some(500), Some(500)));
        assert_eq!(second.to_string(), "HTTP 500 at /Users/Me");
    }

    /// The old address of the user's picture is for a server that does not
    /// know the new one (404, 405). Any other failure is the answer: a
    /// second request would only wait once more.
    #[test]
    fn the_picture_is_removed_at_the_old_address_only_when_the_new_one_is_unknown() {
        let broken = Sender::start("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let err = broken.client().with_session("t", "u1").delete_user_image().unwrap_err();
        assert_eq!(status_of(&err), Some(500));
        assert_eq!(broken.requests(), 1, "a failure that is not \"no such address\" was tried twice");
        let old = Sender::start("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "");
        let _ = old.client().with_session("t", "u1").delete_user_image();
        assert_eq!(old.requests(), 2);
    }

    /// A sign-in whose answer breaks while it comes is a lost connection,
    /// as for any other request, not a wrong answer of the server.
    #[test]
    fn a_sign_in_cut_short_is_a_lost_connection() {
        use crate::connection::{Verdict, Why, classify};
        let server = Sender::start(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n",
            "{\"User\": {\"Id\": \"a\"",
        );
        let err = server.client().authenticate("name", "word").unwrap_err();
        assert_eq!(classify(&err), Verdict::Unreachable(Why::Connect), "{err:#}");
    }

    /// The title of a kind of stream is the default stream's, else the
    /// first one's.
    #[test]
    fn the_title_of_a_stream_is_the_default_or_the_first() {
        let item = |default: usize| -> Item {
            let streams: Vec<_> = (0..3)
                .map(|n| serde_json::json!({ "Type": "Audio", "DisplayTitle": format!("a{n}"), "IsDefault": n == default }))
                .collect();
            serde_json::from_value(serde_json::json!({ "Id": "1", "MediaSources": [{ "MediaStreams": streams }] })).unwrap()
        };
        assert_eq!(item(1).stream_title(StreamKind::Audio).as_deref(), Some("a1"));
        assert_eq!(item(9).stream_title(StreamKind::Audio).as_deref(), Some("a0"), "with no default stream: the first");
        assert_eq!(item(0).stream_title(StreamKind::Video), None);
    }

    /// The end of a text of any size, in the memory of its end alone.
    #[test]
    fn the_tail_of_a_text_starts_at_a_line() {
        let text: String = (0..1000).map(|n| format!("line {n}\n")).collect();
        let (all, cut) = tail_of(text.as_bytes(), 1 << 20).unwrap();
        assert_eq!((all.len(), cut), (text.len(), false));
        let (tail, cut) = tail_of(text.as_bytes(), 100).unwrap();
        assert!(cut);
        let tail = String::from_utf8(tail).unwrap();
        assert!(tail.len() <= 100 && tail.starts_with("line 9") && tail.ends_with("line 999\n"), "{tail:?}");
        assert!(text.ends_with(&tail));
        // A reader that gives a few bytes at a time ends at the same place.
        struct Slow<'a>(&'a [u8]);
        impl std::io::Read for Slow<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.len().min(7).min(buffer.len());
                buffer[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        assert_eq!(String::from_utf8(tail_of(Slow(text.as_bytes()), 100).unwrap().0).unwrap(), tail);
        assert_eq!(tail_of(&b""[..], 100).unwrap(), (Vec::new(), false));
    }

    #[test]
    fn the_addresses_need_no_client() {
        assert_eq!(urls::splashscreen("https://jf.example.com/"), "https://jf.example.com/Branding/Splashscreen?format=jpg&quality=80");
        let client = Client::new("https://jf.example.com/", "d");
        assert_eq!(client.splashscreen_url(), urls::splashscreen("https://jf.example.com"));
        assert_eq!(client.image_url("i", "Primary", Some("t"), 300), urls::image("https://jf.example.com", "i", "Primary", Some("t"), 300));
        assert_eq!(client.web_url("i"), "https://jf.example.com/web/#/details?id=i");
    }

    impl Drop for Sender {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Finding 9 of the review: a connection that breaks while the body
    /// comes is a lost connection, not an answer of the server.
    #[test]
    fn a_body_cut_short_is_a_lost_connection_not_an_answer() {
        use crate::connection::{Verdict, Why, classify};
        let server = Sender::start(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n",
            "{\"Items\": [{\"Id\": \"a\"",
        );
        let err = server.client().get::<serde_json::Value>("/Items", &[]).unwrap_err();
        assert_eq!(classify(&err), Verdict::Unreachable(Why::Connect), "{err:#}");
        // The text still names the request, and the error of the HTTP
        // client is the source.
        assert!(format!("{err:#}").starts_with("decode /Items: "), "{err:#}");
        let request = err.downcast_ref::<RequestError>().expect("a typed error");
        assert!(std::error::Error::source(request).is_some_and(|s| s.downcast_ref::<ureq::Error>().is_some()));
        // The same for a text body.
        let err = server.client().get_text("/System/Logs/Log", &[]).unwrap_err();
        assert_eq!(classify(&err), Verdict::Unreachable(Why::Connect), "{err:#}");
    }

    /// A whole body that is not JSON is an answer: the server is there.
    #[test]
    fn a_whole_body_that_is_not_json_is_an_answer() {
        use crate::connection::{Verdict, classify};
        let server = Sender::start(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\n",
            "<html>",
        );
        let err = server.client().get::<serde_json::Value>("/Items", &[]).unwrap_err();
        assert_eq!(classify(&err), Verdict::Answered, "{err:#}");
        let err = server.client().send::<serde_json::Value>(Method::Post, "/Items", &[]).unwrap_err();
        assert_eq!(classify(&err), Verdict::Answered, "{err:#}");
    }

    /// The name is the one the `hostname` tool gave (the server lists the
    /// device under it), without the process.
    #[test]
    fn the_host_name_is_the_one_of_the_tool_without_its_process() {
        let tool = || {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let started = std::time::Instant::now();
        let before = tool();
        let tool_took = started.elapsed();
        let started = std::time::Instant::now();
        let now = host_name();
        let call_took = started.elapsed();
        println!("host name: {tool_took:?} with the tool, {call_took:?} with the call");
        assert!(now.as_deref().is_some_and(|name| !name.is_empty()));
        assert_eq!(now, before);
        // The times are printed, not asserted: a loaded machine can turn them.
    }

    #[test]
    fn same_origin_compares_scheme_host_and_port() {
        assert!(same_origin("https://jf.example.com/a", "https://jf.example.com:443"));
        assert!(same_origin("HTTP://JF.example.com:80/x", "http://jf.example.com"));
        assert!(!same_origin("http://jf.example.com/a", "https://jf.example.com"));
        assert!(!same_origin("https://jf.example.com:8920/a", "https://jf.example.com"));
        assert!(!same_origin("https://cdn.example.com/a", "https://jf.example.com"));
        assert!(!same_origin("file:///a", "https://jf.example.com"));
        assert!(!same_origin("/a", "https://jf.example.com"));
    }

    #[test]
    fn image_header_goes_to_the_servers_origin_only() {
        let client = Client::new("https://media.example.com/", "dev-1").with_session("tok", "u").opened();
        let all: ImageAuth = vec![(origin_of(&client.base).unwrap(), client.auth_header())];
        let sent = header_for(&all, "https://MEDIA.example.com:443/Items/1/Images/Primary?tag=x");
        assert_eq!(sent, Some(client.auth_header().as_str()));
        assert!(sent.unwrap().contains("Token=\"tok\""));
        for other in [
            "https://evil.example.com/a.jpg",
            "http://media.example.com/a.jpg",
            "https://media.example.com:8443/a.jpg",
            "https://media.example.com@evil.example.com/a.jpg",
            "https://media.example.com.evil.net/a.jpg",
            "file:///etc/passwd",
            "https://image.tmdb.org/t/p/w500/a.jpg",
        ] {
            assert_eq!(header_for(&all, other), None, "{other}");
        }
        // The real registry holds the same entry.
        assert!(image_auth_header("https://media.example.com/x").is_some());
        assert!(image_auth_header("https://other.example.com/x").is_none());
        // A client with a session that the app did not open sends nothing
        // with the images, and takes no header's place.
        let stand_in = Client::new("https://stand-in.example.com", "dev-1").with_session("tok2", "u2");
        assert!(image_auth_header("https://stand-in.example.com/x").is_none());
        let _ = Client::new("https://media.example.com", "dev-1").with_session("another", "u3");
        assert!(image_auth_header("https://media.example.com/x").is_some_and(|header| header.contains("Token=\"tok\"")));
        stand_in.opened();
        assert!(image_auth_header("https://stand-in.example.com/x").is_some());
    }

    #[test]
    fn trickplay_url_has_no_token() {
        let client = Client::new("https://media.example.com", "dev-1").with_session("secret-tok", "u");
        let url = client.trickplay_url("abc", 320, 2);
        assert_eq!(url, "https://media.example.com/Videos/abc/Trickplay/320/2.jpg");
        assert!(!url.contains("secret-tok") && !url.contains("api_key"));
    }

    #[test]
    fn builds_urls_and_headers() {
        let client =
            Client::new("https://media.example.com/", "dev-1").with_session("tok", "user-1");
        assert_eq!(&*client.base, "https://media.example.com");
        assert_eq!(
            client.url(
                "/Items",
                &[
                    ("userId", "u 1".into()),
                    ("limit", String::new()),
                    ("sortBy", "SortName,Name".into())
                ]
            ),
            "https://media.example.com/Items?userId=u%201&sortBy=SortName,Name"
        );
        assert_eq!(
            client.mpv_auth_header(),
            "Authorization: MediaBrowser Token=\"tok\""
        );
        let full = client.auth_header();
        assert!(full.starts_with(&format!("MediaBrowser Client=\"{APP_NAME}\"")));
        assert!(full.contains("DeviceId=\"dev-1\"") && full.ends_with("Token=\"tok\""));
        assert_eq!(
            client.stream_url("abc", "abc"),
            "https://media.example.com/Videos/abc/stream?static=true&mediaSourceId=abc"
        );
        assert_eq!(
            client.stream_url("abc", "def"),
            "https://media.example.com/Videos/abc/stream?static=true&mediaSourceId=def"
        );
    }

    #[test]
    fn item_helpers() {
        let json = r#"{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesName":"Show","SeriesId":"s1",
            "IndexNumber":1,"ParentIndexNumber":2,"RunTimeTicks":36000000000,
            "UserData":{"PlaybackPositionTicks":18000000000,"Played":false},
            "ImageTags":{},"SeriesPrimaryImageTag":"pt"}"#;
        let item: Item = serde_json::from_str(json).unwrap();
        let client = Client::new("http://h", "d");
        assert_eq!(item.episode_code().as_deref(), Some("S2:E1"));
        assert_eq!(item.display_title(), "Show · S2:E1 · Pilot");
        assert_eq!(item.runtime_secs(), Some(3600));
        assert_eq!(item.resume_secs(), 1800);
        assert_eq!(item.progress(), Some(0.5));
        // The width goes up to the next fixed step.
        assert_eq!(
            item.poster_url(&client, 300).unwrap(),
            "http://h/Items/s1/Images/Primary?maxWidth=320&quality=90&tag=pt"
        );
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(format_runtime(5400), "1h 30m");
        assert_eq!(format_runtime(20), "20 s");
        assert_eq!(format_runtime(59), "59 s");
        assert_eq!(format_runtime(60), "1m");
        assert_eq!(format_runtime(0), "0m");
    }

    #[test]
    fn the_language_filters_are_sent_with_commas() {
        let query = ItemQuery {
            audio_languages: vec!["jpn".into(), "eng".into()],
            subtitle_languages: vec!["spa".into()],
            ..Default::default()
        };
        assert_eq!(
            narrowing_params(&query),
            [("audioLanguages", "jpn,eng".to_string()), ("subtitleLanguages", "spa".to_string())]
        );
        assert!(language_params(&[], &[]).is_empty());
    }

    /// The answer of `/Items/Filters2` on Jellyfin 12.2, with a code the
    /// app's table lacks and one it lists twice.
    #[test]
    fn the_language_choices_of_a_library() {
        let answer = serde_json::json!({
            "Genres": [],
            "AudioLanguages": [
                {"Name": "Undetermined (und)", "Value": "und"},
                {"Name": "Japanese (jpn)", "Value": "jpn"},
                {"Name": "English (eng)", "Value": "eng"},
                {"Name": "English", "Value": "ENG"},
                {"Name": "Klingon", "Value": "tlh"},
                {"Name": "", "Value": ""},
            ],
            "SubtitleLanguages": [{"Name": "Español (spa)", "Value": "spa"}],
        });
        let choices = language_choices(&answer);
        let audio: Vec<(&str, &str)> = choices.audio.iter().map(|c| (c.code.as_str(), c.name.as_str())).collect();
        assert_eq!(audio, [("eng", "English"), ("jpn", "Japanese"), ("tlh", "Klingon"), ("und", "Undetermined")]);
        assert_eq!(choices.subtitles, [LanguageChoice { code: "spa".into(), name: "Spanish".into() }]);
        // A server before 12.0 has no such lists.
        assert!(language_choices(&serde_json::json!({"Genres": []})).is_empty());
    }

    #[test]
    fn the_language_filters_are_asked_of_the_library() {
        let server = crate::test_net::Routes::start(|_, path| match path {
            p if p.starts_with("/Items/Filters2?") && p.contains("parentId=lib") && p.contains("includeItemTypes=Movie") => (
                200,
                r#"{"AudioLanguages":[{"Name":"French (fre)","Value":"fre"}],"SubtitleLanguages":[]}"#.into(),
            ),
            _ => (404, String::new()),
        });
        let client = Client::new(&server.url, "d").with_session("t", "u1");
        let choices = client.language_filters(Some("lib"), &["Movie"]).unwrap();
        assert_eq!(choices.audio, [LanguageChoice { code: "fre".into(), name: "French".into() }]);
        assert!(choices.subtitles.is_empty());
    }

    /// "Original language" (Jellyfin 12.0) picks the track in the title's
    /// original language: a film's own, an episode's from its series. A
    /// title with none keeps the track the server names.
    #[test]
    fn the_original_language_picks_the_audio_track() {
        const STREAMS: &str = r#""MediaSources":[{"Id":"x","DefaultAudioStreamIndex":1,"MediaStreams":[
            {"Type":"Video","Index":0},
            {"Type":"Audio","Index":1,"Language":"eng"},
            {"Type":"Audio","Index":2,"Language":"jpn"},
            {"Type":"Audio","Index":3,"Language":"fre"}]}]"#;
        let server = crate::test_net::Routes::start(|_, path| {
            let body = match path.split('?').next().unwrap_or_default() {
                "/Users/Me" => r#"{"Configuration":{"AudioLanguagePreference":"OriginalLanguage"}}"#.to_string(),
                "/Items/film" => format!(r#"{{"Id":"film","OriginalLanguage":"fr",{STREAMS}}}"#),
                "/Items/episode" => format!(r#"{{"Id":"episode","SeriesId":"show",{STREAMS}}}"#),
                "/Items/show" => r#"{"Id":"show","OriginalLanguage":"ja,en"}"#.to_string(),
                "/Items/plain" => format!(r#"{{"Id":"plain",{STREAMS}}}"#),
                _ => return (404, String::new()),
            };
            (200, body)
        });
        let client = Client::new(&server.url, "d").with_session("t", "u1");
        let track = |id: &str| client.timeline_info(id).unwrap().default_audio;
        assert_eq!(track("film"), Some(3), "the film's own original language, French");
        assert_eq!(track("episode"), Some(2), "the series' first original language, Japanese");
        assert_eq!(track("plain"), Some(1), "no original language: the server's track");
        assert_eq!(client.audio_language_for("film").as_deref(), Some("fr"));
        assert_eq!(client.audio_language_for("episode").as_deref(), Some("ja"));
        assert_eq!(client.audio_language_for("plain"), None);
    }

    /// Every request carries the system's languages once the app set them.
    #[test]
    fn the_requests_ask_for_the_preferred_languages() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let heads = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, stopping) = (heads.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for mut stream in crate::test_net::connections(listener, stopping) {
                let mut buffer = [0u8; 4096];
                let n = stream.read(&mut buffer).unwrap_or(0);
                seen.lock().unwrap().push(String::from_utf8_lossy(&buffer[..n]).to_lowercase());
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            }
        });
        set_preferred_languages(&["de-DE".to_string(), "en".to_string()]);
        let client = Client::new(&url, "d");
        let _: serde_json::Value = client.get("/Items", &[]).unwrap();
        let _: serde_json::Value = client.post_json("/Items", &serde_json::json!({})).unwrap();
        let _ = client.get_text("/System/Logs/Log", &[]);
        set_preferred_languages(&[]);
        stop.store(true, Ordering::Release);
        thread.join().unwrap();
        let heads = heads.lock().unwrap();
        assert_eq!(heads.len(), 3);
        for head in heads.iter() {
            assert!(head.contains("\r\naccept-language: de-de,de;q=0.9,en;q=0.8\r\n"), "{head}");
        }
        assert_eq!(accept_language(), None);
    }
}
