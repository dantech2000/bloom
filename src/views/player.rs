// Copyright (C) 2026 Sarat Chandra
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded video view, laid out like the web player with the Abyss theme:
//! the video fills the window, a title bar lies over its top, and the
//! controls sit in a floating glass panel at the bottom.

use crate::player::TrackKind;
use crate::jellyfin::SegmentKind;
use crate::ui::tone;
#[cfg(target_os = "macos")]
use gpui_kit::surface;
use gpui_icons::LucideIcon;
use gpui_kit::{
    Bounds, ClickEvent, Context, Corners, Div, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement as _, Stateful,
    StatefulInteractiveElement as _, Styled, Svg, Window, canvas, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, relative, rgb, rgba,
};

use crate::{
    app::Bloom,
    icons::{Filled, filled},
    jellyfin::format_duration,
    player::PlayState,
    queue::PreviewFrame,
    ui::{glass::glass, slider::Slider, theme::UiTheme, tip::tip},
    views::{
        cards::icon,
        parts::{icon_button, icon_menu, last_part},
    },
};

/// Space between the control panel and the window edges.
const PANEL_MARGIN: f32 = 24.;
/// Width of the preview image over the timeline.
const PREVIEW_W: f32 = 240.;
/// Width of the preview when the item has no preview images: time and
/// chapter name only.
const PREVIEW_TEXT_W: f32 = 160.;
/// The fill of a control of the bar under the pointer.
const CONTROL_HOVER: u32 = 0xffffff1f;

/// Sizes and places of the player's chrome for one window, chosen once
/// per render as `cards::Metrics` is. A phone has fewer controls, each a
/// finger wide, inside the safe area (in landscape the notch is at a
/// side); the Mac and an iPad have the bar of the web player.
#[derive(Clone, Copy)]
struct PlayerMetrics {
    /// A phone: the bar is the tab bar's glass, the transport sits in its
    /// middle, and a panel takes the corner of the skip button.
    phone: bool,
    /// The controls a phone drops: rating, "Ends at", favourite, mute,
    /// the volume slider and the bookmarks.
    extras: bool,
    /// Size of a control of the bar: 44 points for a thumb, 40 under a
    /// pointer.
    control: f32,
    /// The bar's distance from the left, right and bottom edges.
    panel: (f32, f32, f32),
    /// The bar's padding at its sides.
    panel_pad: f32,
    /// Height of the shade behind the header.
    header_h: f32,
    /// The header's distance from the top, left and right edges.
    header: (f32, f32, f32),
    /// Where a panel sits over the bar: from the right, from the bottom.
    corner: (f32, f32),
}

impl Bloom {
    pub fn render_player(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        if self.playback.pip.is_some() {
            return self.render_pip(window, cx);
        }
        let fade = UiTheme::read(cx).motion.normal;
        let s = &self.playback.status;
        let white = rgb(0xffffff);
        let soft = rgba(0xffffffb3);
        let starting = s.state == PlayState::Starting;
        let fullscreen = window.is_fullscreen();
        let m = self.player_metrics(fullscreen);
        // A popup from the bar on a phone opens above the bar, where the
        // episode picker sits (`ui::menu`, `touch_bottom`).
        let menu_bottom = m.phone.then_some(self.viewport_h - m.corner.1);
        for menu in [&self.playback.subtitle_menu, &self.playback.settings_menu] {
            if menu.read(cx).touch_bottom != menu_bottom {
                menu.update(cx, |menu, _| menu.touch_bottom = menu_bottom);
            }
        }

        let video = div()
            .id("player.surface")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(self.video_measure(window))
            // A click on the video closes the episode list when it is open;
            // otherwise it pauses or resumes. On a phone a tap shows the
            // controls, or hides them, as the players of iOS do; the pause
            // is a button of the controls.
            .on_click(cx.listener(|this, _, _, cx| {
                if this.close_panels() {
                    cx.notify();
                } else if cfg!(target_os = "ios") {
                    if this.playback.controls_visible {
                        this.playback.controls_visible = false;
                    } else {
                        this.show_controls();
                    }
                    cx.notify();
                } else {
                    this.request_toggle_pause(cx)
                }
            }))
            .when_some(self.playback.frame.clone(), |el, frame| {
                #[cfg(target_os = "macos")]
                {
                    el.child(
                        surface(frame.buffer())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = frame;
                    el
                }
            })
            .when(
                // iOS draws the video under the page: no frame comes here.
                (cfg!(target_os = "macos") && self.playback.frame.is_none()) || starting || s.buffering,
                |el| {
                    el.child(
                        div()
                            .absolute()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(10.))
                            .text_color(soft)
                            .child(icon(LucideIcon::LoaderCircle, 28., soft))
                            .child(if starting {
                                "Opening stream…"
                            } else {
                                "Buffering…"
                            }),
                    )
                },
            );

        let button = |id: &'static str, glyph: Svg| {
            icon_button(id, last_part(id), glyph, m.control, CONTROL_HOVER)
        };
        // A menu whose trigger looks like the other panel buttons.
        let menu_button = |state: &gpui_kit::Entity<crate::ui::menu::MenuState>,
                           label: &'static str,
                           glyph: Svg| {
            icon_menu(state, label, label, glyph, m.control, CONTROL_HOVER)
        };

        // Controls overlay the video and fade with pointer activity.
        let visibility = crate::ui::theme::transition_value(
            "player.controls-opacity",
            if self.playback.controls_visible { 1. } else { 0. },
            fade,
            window,
            cx,
        );
        // The header and the panel are built only while they show or fade.
        // A video frame redraws the whole player; hidden controls must not
        // cost a build on each one.
        let chrome = (self.playback.controls_visible || visibility > 0.).then(|| {
            let remaining = (s.duration - s.position).max(0.);
            let label = |text: String| {
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .text_color(soft)
                    .child(text)
            };
            let seek = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(label(format_duration(s.position as i64)))
                .child(self.render_timeline(cx))
                .child(
                    label(if s.duration > 0. {
                        format!("-{}", format_duration(remaining as i64))
                    } else {
                        String::new()
                    })
                    .flex()
                    .justify_end(),
                );

            // The header shows the rating when that feature is on; then the panel
            // does not show it a second time. A phone's header has room for
            // the title alone.
            let header_rating = self.enhanced_player_rating().filter(|_| m.extras);
            let rating = self
                .playback.playing
                .as_ref()
                .and_then(|item| item.community_rating)
                .filter(|_| m.extras && header_rating.is_none());
            let favorite = self
                .playback.playing
                .as_ref()
                .is_some_and(|item| item.user_data.is_favorite);
            let has_subs = s.tracks.iter().any(|track| track.kind == TrackKind::Sub);
            let silent = self.playback.muted || self.playback.volume == 0.;

            let has_previous = !self.queue.history.is_empty();
            let has_next = !self.queue.upcoming.is_empty();
            let mut left = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(has_previous || has_next, |el| {
                    el.child(
                        button(
                            "player.previous",
                            icon(LucideIcon::SkipBack, 20., white),
                        )
                        .tooltip(tip("Previous (Shift+P)"))
                        .on_click(cx.listener(|this, _, _, cx| this.request_previous(cx))),
                    )
                })
                .child(
                    button("player.rewind", filled(Filled::Rewind, 24., white))
                        .tooltip(tip(format!("Back {} seconds", self.prefs.skip_back_secs() as u32)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.request_seek_by(-this.prefs.skip_back_secs(), cx)
                        })),
                )
                .child(
                    button(
                        "player.pause",
                        filled(
                            if s.paused {
                                Filled::Play
                            } else {
                                Filled::Pause
                            },
                            26.,
                            white,
                        ),
                    )
                    .tooltip(tip(if s.paused { "Play (Space)" } else { "Pause (Space)" }))
                    .on_click(cx.listener(|this, _, _, cx| this.request_toggle_pause(cx))),
                )
                .child(
                    button("player.forward", filled(Filled::Forward, 24., white))
                        .tooltip(tip(format!(
                            "Forward {} seconds",
                            self.prefs.skip_forward_secs() as u32
                        )))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.request_seek_by(this.prefs.skip_forward_secs(), cx)
                        })),
                )
                .when(has_next, |el| {
                    el.child(
                        button("player.next", icon(LucideIcon::SkipForward, 20., white))
                            .tooltip(tip("Next (Shift+N)"))
                            .on_click(
                            cx.listener(|this, _, _, cx| {
                                this.request_next(cx);
                            }),
                        ),
                    )
                });
            if let Some(score) = rating {
                left = left.child(
                    div()
                        .ml(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(14.))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffc107))
                        .child(filled(Filled::Star, 16., rgb(0xffc107)))
                        .child(format!("{score:.1}")),
                );
            }
            if s.duration > 0. && m.extras {
                left = left.child(
                    div()
                        .ml(px(10.))
                        .text_size(px(14.))
                        .text_color(soft)
                        .child(self.ends_at_label()),
                );
            }

            let right = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(m.extras, |el| el.child(
                    // Filled when the item is a favourite, an outline when
                    // not: a filled white heart read as "a favourite".
                    button(
                        "player.favorite",
                        if favorite {
                            filled(Filled::Heart, 24., rgb(0xf92672))
                        } else {
                            icon(LucideIcon::Heart, 22., white)
                        },
                    )
                    .tooltip(tip(if favorite {
                        "Remove from favorites"
                    } else {
                        "Add to favorites"
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_playing_favorite(cx))),
                ))
                .child(menu_button(
                    &self.playback.subtitle_menu,
                    "Subtitles",
                    filled(Filled::Captions, 24., if has_subs { white } else { soft }),
                ))
                .when(m.extras, |el| el.child(
                    button(
                        "player.mute",
                        filled(
                            if silent {
                                Filled::VolumeOff
                            } else {
                                Filled::VolumeUp
                            },
                            24.,
                            white,
                        ),
                    )
                    .tooltip(tip(if silent { "Unmute (M)" } else { "Mute (M)" }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
                ))
                // The volume is the phone's buttons; the bookmarks wait.
                .when(m.extras, |el| {
                    el.child(
                        div().w(px(120.)).mr(px(8.)).child(
                            Slider::new(&self.playback.volume_slider)
                                .aria_label("Volume")
                                .w_full(),
                        ),
                    )
                    .children(self.bookmark_button(cx))
                })
                .when(self.can_pick_episode(), |el| {
                    el.child(
                        button("player.episodes", icon(LucideIcon::ListVideo, 22., white))
                            .tooltip(tip("Episodes (E)"))
                            .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.toggle_episode_picker(window, cx)
                            }),
                        ),
                    )
                })
                .child(menu_button(
                    &self.playback.settings_menu,
                    "Settings",
                    filled(Filled::Settings, 24., white),
                ))
                .when(self.sync.allowed() && self.sync.session.is_some(), |el| {
                    let in_group = self.sync.in_group();
                    el.child(
                        button(
                            "player.syncplay",
                            filled(Filled::Groups, 26., if in_group { rgb(0x7ee787) } else { white }),
                        )
                        .tooltip(tip(if in_group { "SyncPlay: in a group" } else { "SyncPlay" }))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_sync_panel(window, cx)
                        })),
                    )
                })
                .child(
                    button("player.cast", filled(Filled::Cast, 24., if self.cast.active() { rgb(0x7ee787) } else { white }))
                        .tooltip(tip(if self.cast.active() { "Play on: another device plays" } else { "Play on" }))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_cast_panel(window, cx)
                        })),
                )
                // The small window and full screen are the Mac's: a phone
                // has neither.
                .when(cfg!(target_os = "macos"), |el| {
                    el.child(
                        button(
                            "player.pip",
                            icon(LucideIcon::PictureInPicture2, 22., white),
                        )
                        .tooltip(tip("Picture in picture"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_pip(window, cx)
                        })),
                    )
                    .child(
                        button(
                            "player.fullscreen",
                            filled(
                                if fullscreen {
                                    Filled::FullscreenExit
                                } else {
                                    Filled::Fullscreen
                                },
                                24.,
                                white,
                            ),
                        )
                        .tooltip(tip(if fullscreen {
                            "Exit full screen (F)"
                        } else {
                            "Enter full screen (F)"
                        }))
                        .on_click(|_: &ClickEvent, window, _| window.toggle_fullscreen()),
                    )
                });

            let panel = div()
                .absolute()
                .left(px(m.panel.0))
                .right(px(m.panel.1))
                .bottom(px(m.panel.2))
                .rounded(px(24.))
                .opacity(visibility)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                // A phone: the glass of the tab bar, tint and light edge
                // (Daniel, 2026-10-23: the darker tint read as a slab, not
                // as the glass of the menus and the tab bar).
                .when(m.phone, |el| el.border_1().border_color(tone::EDGE))
                .child(if m.phone {
                    crate::ui::glass::bar_glass(px(24.), crate::ui::glass::POPUP_TINT)
                } else {
                    glass(px(24.), rgba(0x1c1c1cb8))
                })
                .px(px(m.panel_pad))
                .pt(px(10.))
                .pb(px(8.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(seek)
                .child(if m.phone {
                    // The transport in the middle, as the players of iOS;
                    // the tools at the right.
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1())
                        .child(left)
                        .child(div().flex_1().flex().justify_end().child(right))
                } else {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(left)
                        .child(right)
                });

            let header = div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(m.header_h))
                .opacity(visibility)
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(gpui_kit::black().alpha(0.75), 0.0),
                    linear_color_stop(gpui_kit::black().alpha(0.0), 1.0),
                ))
                .child(
                    div()
                        .absolute()
                        .top(px(m.header.0))
                        .left(px(m.header.1))
                        .right(px(m.header.2))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                        .child(
                            // Back ends playback and returns to the page before.
                            button("player.close", icon(LucideIcon::ArrowLeft, 20., white))
                                .tooltip(tip("Back (Esc)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_stop(cx);
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(white)
                                .truncate()
                                .child(s.title.clone()),
                        )
                        .children(header_rating)
                        .children(self.sync_player_chip(cx)),
                );
            (header, panel)
        });

        // Near the end, the card of the next item takes the place of the
        // skip button.
        let up_next = self.render_up_next(cx);
        // "Skip Intro" and its relatives, from the server's marked ranges.
        // A phone's panels take the same corner: the button waits while one
        // is open.
        let corner_taken = m.phone && self.panel_open();
        let skip = self.current_segment().filter(|_| up_next.is_none() && !corner_taken).map(|segment| {
            let end = segment.end_secs();
            let text = match segment.kind {
                SegmentKind::Intro => "Skip Intro",
                SegmentKind::Outro => "Skip Credits",
                SegmentKind::Recap => "Skip Recap",
                SegmentKind::Preview => "Skip Preview",
                SegmentKind::Commercial | SegmentKind::Unknown => "Skip",
            };
            div()
                .id("player.skip")
                .absolute()
                .right(px(m.corner.0))
                .bottom(px(m.corner.1))
                .h(px(44.))
                .px(px(20.))
                .rounded(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .child(glass(px(12.), rgba(0x303030cc)))
                .text_size(px(16.))
                .font_weight(gpui_kit::FontWeight::BOLD)
                .text_color(rgba(0xffffffde))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                .child(text)
                .child(icon(LucideIcon::SkipForward, 18., white))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.request_seek_to(end, cx)
                }))
        });

        div()
            .id("player.root")
            .track_focus(&self.playback.focus)
            .relative()
            .size_full()
            // On iOS the page is a hole over the video layer of the window.
            .when(cfg!(target_os = "macos"), |el| el.bg(gpui_kit::black()))
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    let shift = event.keystroke.modifiers.shift;
                    this.still_watching_input();
                    match event.keystroke.key.as_str() {
                        // "Are you still watching?" takes every key while it shows.
                        key if this.still_watching_key(key, cx) => {}
                        // The label field of the bookmarks panel gets the typing.
                        "escape" if this.bookmarks_escape(window, cx) => {}
                        _ if this.bookmark_typing(window, cx) => return,
                        "n" if shift => {
                            this.request_next(cx);
                        }
                        "p" if shift => this.request_previous(cx),
                        "space" | "k" => this.request_toggle_pause(cx),
                        "left" => this.request_seek_by(-5., cx),
                        "right" => this.request_seek_by(5., cx),
                        "j" => this.request_seek_by(-10., cx),
                        "l" => this.request_seek_by(10., cx),
                        "up" => this.nudge_volume(5., window, cx),
                        "down" => this.nudge_volume(-5., window, cx),
                        "m" => this.toggle_mute(cx),
                        "f" => window.toggle_fullscreen(),
                        "escape" if this.panel_open() => {
                            this.close_panels();
                        }
                        "e" => this.toggle_episode_picker(window, cx),
                        "escape" => {
                            if window.is_fullscreen() {
                                window.toggle_fullscreen();
                            } else {
                                this.request_stop(cx);
                            }
                        }
                        // The player shortcuts of Jellyfin Enhanced; a key the
                        // plugin gives another action keeps it.
                        _ if this.enhanced_player_key(event, cx) => {}
                        // One frame back or on, as in Jellyfin Web 12 and mpv.
                        "," if !shift => this.frame_step(false, cx),
                        "." if !shift => this.frame_step(true, cx),
                        _ if this.subs_key(event, cx) => {}
                        _ => return,
                    }
                    this.show_controls();
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.still_watching_input();
                window.focus(&this.playback.focus, cx);
            }))
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                this.still_watching_input();
                let was_hidden = !this.playback.controls_visible;
                this.show_controls();
                if was_hidden {
                    cx.notify();
                }
            }))
            .child(video)
            .when(!self.playback.pause_screen, |el| {
                el.children(skip)
                    .children(up_next)
                    .when_some(chrome, |el, (header, panel)| el.child(header).child(panel))
                    .children(self.render_episode_picker(m.corner.1, cx))
                    .children(self.render_bookmarks_panel(cx))
                    .children(self.render_sync_panel(None, cx))
                    .children(self.render_cast_panel(None, cx))
                    .children(self.render_subs_panel(None, cx))
                    .children(self.render_stream_info(cx))
            })
            .when(self.playback.pause_screen, |el| {
                el.children(self.render_pause_screen(window, cx))
            })
    }

    /// The sizes of the player for the window as it is. `fullscreen`: a
    /// Mac window that fills the screen has no traffic lights to keep
    /// clear of.
    fn player_metrics(&self, fullscreen: bool) -> PlayerMetrics {
        if self.phone() {
            let (top, left, bottom, right) = crate::views::shell::safe_insets();
            return PlayerMetrics {
                phone: true,
                extras: false,
                control: 44.,
                panel: (12. + left, 12. + right, 8. + bottom),
                panel_pad: 14.,
                header_h: 84.,
                header: (8. + top, 16. + left, 16. + right),
                corner: (12. + right, bottom + 8. + 100.),
            };
        }
        // The traffic lights sit at the left edge of a Mac window.
        let lights = cfg!(target_os = "macos") && !fullscreen;
        PlayerMetrics {
            phone: false,
            extras: true,
            control: 40.,
            panel: (PANEL_MARGIN, PANEL_MARGIN, PANEL_MARGIN),
            panel_pad: 20.,
            header_h: 110.,
            header: (12., if lights { 84. } else { 20. }, 24.),
            corner: (PANEL_MARGIN + 24., PANEL_MARGIN + 110.),
        }
    }

    /// Where a panel of the player sits over the control bar: its distance
    /// from the right edge, and from the bottom. On a phone the bar is
    /// lower and inside the safe area.
    pub fn panel_corner(&self) -> (f32, f32) {
        self.player_metrics(false).corner
    }

    /// Reports the video area to the renderer, so frames are sized to fit.
    fn video_measure(&self, window: &Window) -> impl IntoElement + use<> {
        let player = self.player.clone();
        let scale = window.scale_factor();
        canvas(
            move |bounds, _, _| {
                player.set_target_size(
                    (f32::from(bounds.size.width) * scale) as u32,
                    (f32::from(bounds.size.height) * scale) as u32,
                );
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// "Ends at 21:40": the time the item ends at the speed it plays.
    fn ends_at_label(&self) -> String {
        let s = &self.playback.status;
        let remaining = (s.duration - s.position).max(0.);
        format!(
            "Ends at {}",
            crate::macos::ends_at((remaining / self.playback.speed.max(0.25) as f64) as i64)
        )
    }

    /// The seek slider with its chapter marks, and over it the preview of
    /// the time under the pointer.
    fn render_timeline(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let duration = self.playback.status.duration;
        let bounds = self.queue.timeline_bounds.clone();
        let measure = canvas(move |painted, _, _| bounds.set(painted), |_, _, _, _| {})
            .absolute()
            .size_full();
        // A chapter starts at each mark. The first one starts with the video.
        let marks = self
            .queue
            .timeline
            .chapters
            .iter()
            .map(|chapter| chapter.start_secs())
            .filter(|start| duration > 0. && *start > 1. && *start < duration - 1.)
            .map(|start| {
                div()
                    .absolute()
                    .left(relative((start / duration) as f32))
                    .ml(px(-1.))
                    .top(px(7.))
                    .w(px(2.))
                    .h(px(6.))
                    .bg(rgba(0x000000cc))
            })
            .collect::<Vec<_>>();

        let width = f32::from(self.queue.timeline_bounds.get().size.width);
        let preview = self
            .timeline_hover_secs(cx)
            .filter(|_| width > 0.)
            .map(|secs| {
                let frame = self.preview_frame(secs);
                let box_w = if frame.is_some() {
                    PREVIEW_W
                } else {
                    PREVIEW_TEXT_W
                };
                let x = (secs / duration) as f32 * width;
                let left = (x - box_w / 2.).clamp(0., (width - box_w).max(0.));
                let chapter = self
                    .chapter_at(secs)
                    .map(|chapter| chapter.name.clone())
                    .filter(|name| !name.is_empty());
                div()
                    .absolute()
                    .left(px(left))
                    .bottom(px(30.))
                    .w(px(box_w))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .children(frame.map(|frame| {
                        div()
                            .w(px(PREVIEW_W))
                            .h(px(PREVIEW_W * frame.aspect))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(rgba(0xffffff66))
                            .bg(rgb(0x101010))
                            .child(preview_image(frame, self.queue.preview_last.clone()))
                    }))
                    .child(
                        div()
                            .relative()
                            .max_w(px(box_w))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(8.))
                            .child(glass(px(8.), rgba(0x1c1c1ce6)))
                            .flex()
                            .flex_col()
                            .items_center()
                            .text_color(rgb(0xffffff))
                            .children(chapter.map(|name| {
                                div()
                                    .max_w(px(box_w - 20.))
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(rgba(0xffffffb3))
                                    .child(name)
                            }))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(format_duration(secs as i64)),
                            ),
                    )
            });

        div()
            .id("player.timeline")
            .relative()
            .flex_1()
            .min_w_0()
            .child(measure)
            .child(Slider::new(&self.playback.seek_slider).aria_label("Seek").w_full())
            .children(marks)
            .children(self.bookmark_marks())
            .children(preview)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let bounds = this.queue.timeline_bounds.get();
                if bounds.size.width <= px(0.) {
                    return;
                }
                let place =
                    ((event.position.x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
                if this.queue.hover != Some(place) {
                    this.queue.hover = Some(place);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.queue.hover.take().is_some() {
                    cx.notify();
                }
            }))
    }

    /// The card of the item that plays next, in the last moments of an item.
    fn render_up_next(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (next, secs) = self.up_next()?;
        let client = &self.session.as_ref()?.client;
        let corner = self.panel_corner();
        let white = rgb(0xffffff);
        let thumb = next.wide_url(client, 480).map(|url| {
            crate::images::remote_with(url, px(10.), ObjectFit::Cover)
                .w(px(160.))
                .h(px(90.))
                .flex_shrink_0()
        });
        let action = |id: &'static str, text: &'static str, primary: bool| {
            div()
                .id(id)
                .h(px(34.))
                .px(px(14.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(14.))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .when(primary, |el| el.bg(white).text_color(tone::ON_ACCENT))
                .when(!primary, |el| el.bg(rgba(0xffffff24)).text_color(white))
                .hover(|s| s.opacity(0.88))
                .child(text)
        };
        Some(
            div()
                .id("player.up-next")
                .absolute()
                .right(px(corner.0))
                .bottom(px(corner.1))
                .w(px(440f32.min(self.viewport_w - 48.)))
                .p(px(12.))
                .rounded(px(16.))
                .border_1()
                .border_color(crate::ui::glass::ring(rgba(0xffffff26)))
                .child(glass(px(16.), rgba(0x1c1c1cd9)))
                .flex()
                .gap(px(14.))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                .children(thumb)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgba(0xffffffb3))
                                .child(format!(
                                    "Up next in {secs} second{}",
                                    if secs == 1 { "" } else { "s" }
                                )),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(16.))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(white)
                                .child(match next.episode_code() {
                                    // The series is the one that plays now.
                                    Some(code)
                                        if next.series_id.is_some()
                                            && self.playback.playing.as_ref().map(|i| &i.series_id)
                                                == Some(&next.series_id) =>
                                    {
                                        format!("{code} · {}", next.name)
                                    }
                                    _ => next.display_title(),
                                }),
                        )
                        .child(
                            div()
                                .mt(px(8.))
                                .flex()
                                .gap(px(8.))
                                .child(action("player.up-next.play", "Play Now", true).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.request_next(cx);
                                    }),
                                ))
                                .child(action("player.up-next.hide", "Hide", false).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.queue.up_next_hidden = true;
                                        cx.notify();
                                    }),
                                )),
                        ),
                ),
        )
    }

    /// The player as a small window: the video, and on hover a few controls
    /// to seek, pause, stop, and go back to the full player. The window moves
    /// by a drag anywhere on the video.
    fn render_pip(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let fade = UiTheme::read(cx).motion.normal;
        let s = &self.playback.status;
        let white = rgb(0xffffff);
        let measure = self.video_measure(window);
        let visibility = crate::ui::theme::transition_value(
            "player.pip-opacity",
            if self.playback.controls_visible { 1. } else { 0. },
            fade,
            window,
            cx,
        );
        // No tooltip comes up over hidden controls.
        let shown = self.playback.controls_visible;
        let button = |id: &'static str, glyph: Svg, size: f32| {
            div()
                .id(id)
                .size(px(size))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(rgba(0x00000066))
                .hover(|s| s.bg(rgba(0x000000a6)))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                .child(glyph)
        };

        let controls = div()
            .absolute()
            .inset_0()
            .opacity(visibility)
            .bg(rgba(0x00000059))
            .child(
                div().absolute().top(px(8.)).left(px(8.)).child(
                    button(
                        "pip.expand",
                        filled(Filled::Fullscreen, 20., white),
                        32.,
                    )
                    .when(shown, |el| el.tooltip(tip("Back to the full player")))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_pip(window, cx)
                    })),
                ),
            )
            .child(
                div().absolute().top(px(8.)).right(px(8.)).child(
                    button("pip.stop", icon(LucideIcon::X, 18., white), 32.)
                        .when(shown, |el| el.tooltip(tip("Stop")))
                        .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.request_stop(cx);
                        }),
                    ),
                ),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(14.))
                    // Keeps the pause button in the middle when Next shows.
                    .when(!self.queue.upcoming.is_empty(), |el| {
                        el.child(div().size(px(38.)).flex_shrink_0())
                    })
                    .child(
                        button("pip.rewind", filled(Filled::Rewind, 22., white), 38.)
                            .when(shown, |el| el.tooltip(tip("Back")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_seek_by(-this.prefs.skip_back_secs(), cx)
                            })),
                    )
                    .child(
                        button(
                            "pip.pause",
                            filled(
                                if s.paused {
                                    Filled::Play
                                } else {
                                    Filled::Pause
                                },
                                28.,
                                white,
                            ),
                            50.,
                        )
                        .when(shown, |el| el.tooltip(tip(if s.paused { "Play" } else { "Pause" })))
                        .on_click(cx.listener(|this, _, _, cx| this.request_toggle_pause(cx))),
                    )
                    .child(
                        button("pip.forward", filled(Filled::Forward, 22., white), 38.)
                            .when(shown, |el| el.tooltip(tip("Forward")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_seek_by(this.prefs.skip_forward_secs(), cx)
                            })),
                    )
                    .when(!self.queue.upcoming.is_empty(), |el| {
                        el.child(
                            button("pip.next", icon(LucideIcon::SkipForward, 18., white), 38.)
                                .when(shown, |el| el.tooltip(tip("Next")))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_next(cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(12.))
                    .right(px(12.))
                    .bottom(px(4.))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::swallow_to_player))
                    .child(Slider::new(&self.playback.seek_slider).aria_label("Seek").w_full()),
            );

        div()
            .id("player.root")
            .track_focus(&self.playback.focus)
            .relative()
            .size_full()
            // On iOS the page is a hole over the video layer of the window.
            .when(cfg!(target_os = "macos"), |el| el.bg(gpui_kit::black()))
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "space" | "k" => this.request_toggle_pause(cx),
                        "left" => this.request_seek_by(-5., cx),
                        "right" => this.request_seek_by(5., cx),
                        "m" => this.toggle_mute(cx),
                        "escape" => this.toggle_pip(window, cx),
                        _ => return,
                    }
                    this.show_controls();
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                let was_hidden = !this.playback.controls_visible;
                this.show_controls();
                if was_hidden {
                    cx.notify();
                }
            }))
            // A drag anywhere on the picture moves the window.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(measure)
            .when_some(self.playback.frame.clone(), |el, frame| {
                #[cfg(target_os = "macos")]
                {
                    el.child(
                        div().absolute().inset_0().child(
                            surface(frame.buffer())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                    )
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = frame;
                    el
                }
            })
            .when(self.playback.controls_visible || visibility > 0., |el| {
                el.child(controls)
            })
    }

    /// Details of the paused item over the dimmed, blurred video, after the
    /// pause screen of the Jellyfin Enhanced plugin.
    fn render_pause_screen(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let item = self.playback.playing.as_ref()?;
        let client = &self.session.as_ref()?.client;
        let s = &self.playback.status;
        let size = window.viewport_size();
        let (vw, vh) = (f32::from(size.width), f32::from(size.height));
        let left = vw * 0.08;
        let white = rgb(0xffffff);
        let soft = rgba(0xffffffcc);

        let backdrop = item
            .backdrop_url(client, (vw * 2.).min(1920.) as u32)
            .or_else(|| item.wide_url(client, 1280))
            .map(|url| {
                div().absolute().inset_0().opacity(0.28).child(
                    crate::images::remote_with(url, px(0.), ObjectFit::Cover)
                        .absolute()
                        .inset_0(),
                )
            });
        let title = match item.logo_url(client, 900) {
            Some(url) => div()
                .w(px(vw * 0.45))
                .h(px(vh * 0.2))
                .child(crate::images::remote_logo(url).size_full()),
            None => div()
                .text_size(px(44.))
                .font_weight(gpui_kit::FontWeight::BOLD)
                .text_color(white)
                // The year is in the line of details under it.
                .child(if item.kind == crate::jellyfin::ItemKind::Movie {
                    item.name.clone()
                } else {
                    item.display_title()
                }),
        };

        let mut details: Vec<String> = Vec::new();
        if let Some(year) = item.production_year {
            details.push(year.to_string());
        }
        if let Some(rating) = &item.official_rating {
            details.push(rating.clone());
        }
        if let Some(secs) = item.runtime_secs() {
            details.push(crate::jellyfin::format_runtime(secs));
        }

        let fraction = if s.duration > 0. {
            (s.position / s.duration).clamp(0., 1.) as f32
        } else {
            0.
        };
        let progress = div()
            .absolute()
            .left(px(left))
            .top(px(vh * 0.85))
            .w(px(vw * 0.48))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .h(px(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(rgba(0xffffff2e))
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .w(gpui_kit::relative(fraction))
                            .bg(rgba(0xffffffe6)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(15.))
                    .text_color(soft)
                    .child(format!(
                        "{} / {}",
                        format_duration(s.position as i64),
                        format_duration(s.duration as i64)
                    ))
                    .child(format!("{:.0}% watched", fraction * 100.))
                    .child(self.ends_at_label()),
            );

        Some(
            div()
                .id("player.pause-screen")
                .absolute()
                .inset_0()
                .child(glass(px(0.), rgba(0x000000c7)))
                .children(backdrop)
                .child(div().absolute().left(px(left)).top(px(vh * 0.2)).child(title))
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(vh * 0.45))
                        .flex()
                        .gap(px(30.))
                        .text_size(px(18.))
                        .text_color(soft)
                        .children(details.into_iter().map(|text| div().child(text))),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(vh * 0.55))
                        .max_w(px(vw * 0.5))
                        .max_h(px(vh * 0.25))
                        .overflow_hidden()
                        .text_size(px(19.))
                        .line_height(gpui_kit::relative(1.6))
                        .text_color(white)
                        .child(item.overview.clone().unwrap_or_default()),
                )
                .child(progress)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        // A click resumes playback, as on the web.
                        window.focus(&this.playback.focus, cx);
                        this.request_toggle_pause(cx);
                        this.show_controls();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        )
    }
}

/// Paints one frame out of a sheet of preview images.
fn preview_image(
    frame: PreviewFrame,
    last: std::rc::Rc<std::cell::RefCell<Option<std::sync::Arc<gpui_kit::RenderImage>>>>,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<gpui_kit::Pixels>, _, window: &mut Window, cx: &mut gpui_kit::App| {
            let tile = crate::images::tile(
                &frame.url,
                (frame.columns, frame.rows),
                (frame.column, frame.row),
                cx,
            );
            // While the sheet of this frame is not decoded, the frame shown
            // before stays up; an empty box would flicker during a drag.
            let image = match tile {
                Some(image) => {
                    *last.borrow_mut() = Some(image.clone());
                    image
                }
                None => match last.borrow().clone() {
                    Some(shown) => shown,
                    None => return,
                },
            };
            let _ = window.paint_image(bounds, bounds, Corners::all(px(9.)), image, 0, false);
        },
    )
    .size_full()
}

use crate::{player::Player, ui::menu::MenuItem};

// The track menus and the gear menu.
impl Bloom {
    /// Rebuilds the audio and subtitle menus from the current track list.
    pub(crate) fn rebuild_track_menus(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let status = &self.playback.status;
        let build = |kind: TrackKind, none_label: &str, set: fn(&Player, Option<i64>)| {
            let mut items = Vec::new();
            let tracks: Vec<&crate::player::Track> =
                status.tracks.iter().filter(|t| t.kind == kind).collect();
            let any_selected = tracks.iter().any(|t| t.selected);
            if kind == TrackKind::Sub {
                let handle = this.clone();
                items.push(
                    MenuItem::new(
                        gpui_kit::SharedString::from(format!("track.{kind}.none")),
                        none_label,
                    )
                    .radio(!any_selected)
                    .on_click(move |_, _, cx| {
                        handle.update(cx, |t, _| set(&t.player, None)).ok();
                    }),
                );
            }
            for track in tracks {
                let id = track.id;
                let handle = this.clone();
                let name = track.name();
                items.push(
                    MenuItem::new(
                        gpui_kit::SharedString::from(format!("track.{kind}.{id}")),
                        name.name,
                    )
                    .detail(name.detail)
                    .radio(track.selected)
                    .on_click(move |_, _, cx| {
                        handle.update(cx, |t, _| set(&t.player, Some(id))).ok();
                    }),
                );
            }
            // The subtitle files the server offers that mpv does not have
            // yet: an image track comes when it is chosen.
            if kind == TrackKind::Sub && let Some(resolved) = crate::stream::current() {
                for sub in &resolved.external_subs {
                    if resolved.sid_of_external(sub.index, status).is_some() {
                        continue;
                    }
                    let (index, handle) = (sub.index, this.clone());
                    let detail = if status.pending_subs.contains(&index) { "Loading…" } else { "External file" };
                    items.push(
                        MenuItem::new(
                            gpui_kit::SharedString::from(format!("track.sub.file.{index}")),
                            sub.title.clone(),
                        )
                        .detail(detail)
                        .radio(false)
                        .on_click(move |_, _, cx| {
                            handle.update(cx, |t, _| t.stream_subtitle(index)).ok();
                        }),
                    );
                }
            }
            if items.is_empty() {
                items.push(
                    MenuItem::new(
                        gpui_kit::SharedString::from(format!("track.{kind}.empty")),
                        "No tracks",
                    )
                    .disabled(true),
                );
            }
            items
        };
        // While a transcode plays, the server picks the tracks.
        let audio = self
            .stream_track_items(TrackKind::Audio, cx)
            .unwrap_or_else(|| build(TrackKind::Audio, "", |p, id| p.set_audio(id)));
        let subs = self
            .stream_track_items(TrackKind::Sub, cx)
            .unwrap_or_else(|| build(TrackKind::Sub, "Off", |p, id| p.set_subtitle(id)));
        let mut audio = audio;
        audio.push(MenuItem::separator());
        audio.push(self.timing_menu_item(crate::subtitles::Delay::Audio, cx));
        let mut subs = subs;
        subs.push(MenuItem::separator());
        subs.push(self.second_subtitle_item(cx));
        subs.push(self.timing_menu_item(crate::subtitles::Delay::Subtitle, cx));
        if let Some((id, title)) = self.subs_playing()
            && let Some(search) = self.subs_search_item(&id, &title, cx)
        {
            subs.push(search);
        }
        if self.playback.playing.is_some() {
            let handle = this.clone();
            subs.push(MenuItem::new("subs.file", "Add subtitle file…").icon(gpui_icons::LucideIcon::FilePlus).on_click(move |_, _, cx| {
                handle.update(cx, |t, cx| t.pick_subtitle_file(cx)).ok();
            }));
        }
        self.subs_load_rights(cx);
        let mut settings = vec![MenuItem::label("settings.audio", "Audio")];
        settings.extend(audio.clone());
        settings.push(MenuItem::separator());
        settings.push(self.quality_menu_item(cx));
        settings.extend(self.version_menu_item(cx));
        settings.extend(self.chapters_menu_item(cx));
        settings.push(self.sleep_timer_menu_item(cx));
        settings.push(MenuItem::separator());
        settings.push(MenuItem::label("settings.speed", "Playback speed"));
        for speed in crate::player::SPEEDS {
            let handle = this.clone();
            settings.push(
                MenuItem::new(
                    gpui_kit::SharedString::from(format!("settings.speed.{speed}")),
                    format!("{speed}x"),
                )
                .radio(self.playback.speed == speed)
                .on_click(move |_, _, cx| {
                    handle.update(cx, |t, cx| t.set_speed(speed, cx)).ok();
                }),
            );
        }
        settings.push(MenuItem::separator());
        let handle = this.clone();
        settings.push(
            MenuItem::new("settings.info", "Playback info")
                .checked(self.playback.info)
                .on_click(move |_, _, cx| {
                    handle.update(cx, |t, cx| t.toggle_playback_info(cx)).ok();
                }),
        );
        self.playback.settings_menu
            .update(cx, |menu, cx| menu.set_items(settings, cx));
        self.playback.audio_menu
            .update(cx, |menu, cx| menu.set_items(audio, cx));
        self.playback.subtitle_menu
            .update(cx, |menu, cx| menu.set_items(subs, cx));
    }

    /// The entry "Second subtitle" with the subtitle tracks mpv has: one
    /// of them shows at the top of the picture, with the subtitle itself
    /// (mpv's `secondary-sid`). A subtitle the server burns in or has not
    /// sent as a file yet is no track of mpv's, so it is not in the list.
    fn second_subtitle_item(&self, cx: &mut Context<Self>) -> MenuItem {
        let this = cx.weak_entity();
        let tracks: Vec<&crate::player::Track> =
            self.playback.status.tracks.iter().filter(|t| t.kind == TrackKind::Sub).collect();
        if tracks.is_empty() {
            return MenuItem::new("subs.second", "Second subtitle").detail("No tracks").disabled(true);
        }
        let second = tracks.iter().find(|t| t.second()).map(|t| t.name().name);
        let set = move |id: Option<i64>| {
            let handle = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let value = id.map_or("no".to_string(), |id| id.to_string());
                handle.update(cx, |t, _| t.player.set_property("secondary-sid", &value)).ok();
            }
        };
        let mut items = vec![MenuItem::new("subs.second.none", "Off").radio(second.is_none()).on_click(set(None))];
        for track in tracks {
            let name = track.name();
            items.push(
                MenuItem::new(gpui_kit::SharedString::from(format!("subs.second.{}", track.id)), name.name)
                    .detail(name.detail)
                    .radio(track.second())
                    // The subtitle itself cannot show twice.
                    .disabled(track.selected)
                    .on_click(set(Some(track.id))),
            );
        }
        MenuItem::submenu("subs.second", "Second subtitle", items).detail(second.unwrap_or_else(|| "Off".into()))
    }

    /// The entry "Chapters" with the chapters of the item, each with its
    /// start; a click goes there. None for an item with fewer than two.
    fn chapters_menu_item(&self, cx: &mut Context<Self>) -> Option<MenuItem> {
        let chapters = &self.queue.timeline.chapters;
        if chapters.len() < 2 {
            return None;
        }
        let this = cx.weak_entity();
        let items: Vec<MenuItem> = chapters
            .iter()
            .enumerate()
            .map(|(n, chapter)| {
                let handle = this.clone();
                let name = if chapter.name.is_empty() { format!("Chapter {}", n + 1) } else { chapter.name.clone() };
                MenuItem::new(gpui_kit::SharedString::from(format!("settings.chapter.{n}")), name)
                    .detail(format_duration(chapter.start_secs() as i64))
                    .on_click(move |_, _, cx| {
                        handle.update(cx, |t, cx| t.seek_to_chapter(n, cx)).ok();
                    })
            })
            .collect();
        Some(MenuItem::submenu("settings.chapters", "Chapters", items).detail(chapters.len().to_string()))
    }

    /// Goes to the start of a chapter of the item, by its place in the
    /// list; the group follows, as with the seek bar.
    pub(crate) fn seek_to_chapter(&mut self, n: usize, cx: &mut Context<Self>) {
        if let Some(secs) = self.queue.timeline.chapters.get(n).map(|c| c.start_secs()) {
            self.request_seek_to(secs, cx);
        }
    }

    /// Lets the user choose a subtitle file of this Mac and shows it on
    /// the item that plays. mpv reads the file where it is; the app keeps
    /// no copy and removes nothing.
    pub fn pick_subtitle_file(&mut self, cx: &mut Context<Self>) {
        let Some(item_id) = self.playback.playing.as_ref().map(|i| i.id.clone()) else { return };
        let chosen = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Add subtitle".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| this.add_subtitle_file(&item_id, &path, cx)).ok();
        })
        .detach();
    }

    /// Shows the subtitle file `path` on the item `item_id`, when that
    /// item still plays and the file has the extension of a subtitle.
    pub(crate) fn add_subtitle_file(&mut self, item_id: &str, path: &std::path::Path, cx: &mut Context<Self>) {
        if self.playback.playing.as_ref().is_none_or(|i| i.id != item_id) {
            return;
        }
        let Some(title) = local_subtitle_title(path) else {
            self.toast("Not a subtitle file", "Choose an SRT, ASS, SSA, VTT, SUP, IDX or MKS file.", cx);
            return;
        };
        self.stream.chose(crate::stream::Chosen::Subtitle);
        // A file of the server that is still on its way is not the choice
        // any more.
        self.player.subtitle_chosen(None);
        self.player.command("sub-add", &[&path.to_string_lossy(), "select", &title]);
    }
}

/// The extensions of the subtitle files mpv reads from a disk.
const LOCAL_SUBTITLES: [&str; 8] = ["srt", "ass", "ssa", "vtt", "sup", "idx", "mks", "smi"];

/// The name of a subtitle file of this Mac in the menu: the name of the
/// file. None for a file that is no subtitle by its extension.
pub(crate) fn local_subtitle_title(path: &std::path::Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    LOCAL_SUBTITLES.contains(&extension.as_str()).then(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))?
}

impl Bloom {
}
