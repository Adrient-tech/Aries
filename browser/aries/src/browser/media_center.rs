//! The media control center: the tabs that play sound or video, with play,
//! pause and mute for each, in a dock panel.
//!
//! Tab state comes from page scripts ([`PROBE_SCRIPT`]); controls are page
//! scripts too ([`control_script`]), so they work on any page that uses
//! `<video>` or `<audio>`. Sound made only by Web Audio is not seen.
//!
//! The window polls each tab now and then:
//!
//! ```ignore
//! // every ~2 s, for each tab with a connection:
//! let info = media_center::probe(&tab.connection.commands).await;
//! self.media.update(tab.id, info);
//! ```

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui::{Context, FontWeight, Window, div, prelude::*, px};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::{
    host::TabCommand,
    icons::{Icon, glyph},
    palette::{Palette, text},
    ui::{heading, icon_button, menu_panel, pop_in},
};

/// Runs in the page. Looks at every media element and reports the one that
/// plays, or else the biggest: `{has, playing, muted, video, title,
/// position, duration}`.
pub const PROBE_SCRIPT: &str = "(function(){try{var m=Array.prototype.slice.call(document.querySelectorAll('video,audio'));\
if(!m.length)return{has:false};\
var pick=null;m.forEach(function(e){if(!e.paused&&!e.ended&&(!pick||pick.paused))pick=e;});\
if(!pick){var best=0;m.forEach(function(e){var a=(e.videoWidth||0)*(e.videoHeight||0);if(!pick||a>best){pick=e;best=a;}});}\
var anyPlaying=m.some(function(e){return !e.paused&&!e.ended&&!e.muted&&e.volume>0;});\
return{has:true,playing:!pick.paused&&!pick.ended,audible:anyPlaying,muted:!!pick.muted,video:pick.tagName==='VIDEO',\
title:document.title||'',position:pick.currentTime||0,duration:isFinite(pick.duration)?pick.duration:0,floating:!!window.__ariesMini};\
}catch(e){return{has:false};}})()";

/// What the person asks of a tab's media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaControl {
    Play,
    Pause,
    Toggle,
    Mute,
    Unmute,
    ToggleMute,
}

/// A page script that applies `control` to the same element the probe picks.
pub fn control_script(control: MediaControl) -> String {
    let action = match control {
        MediaControl::Play => "e.play&&e.play();",
        MediaControl::Pause => "e.pause();",
        MediaControl::Toggle => "if(e.paused){e.play&&e.play();}else{e.pause();}",
        MediaControl::Mute => "e.muted=true;",
        MediaControl::Unmute => "e.muted=false;",
        MediaControl::ToggleMute => "e.muted=!e.muted;",
    };
    format!(
        "(function(){{try{{var m=Array.prototype.slice.call(document.querySelectorAll('video,audio'));\
         var e=null;m.forEach(function(x){{if(!x.paused&&!x.ended&&!e)e=x;}});\
         if(!e){{var best=0;m.forEach(function(x){{var a=(x.videoWidth||0)*(x.videoHeight||0);if(!e||a>best){{e=x;best=a;}}}});}}\
         if(!e)return false;{action}return true;}}catch(err){{return false;}}}})()"
    )
}

/// What one tab plays.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub playing: bool,
    pub muted: bool,
    pub video: bool,
    pub title: String,
    pub position: f64,
    pub duration: f64,
    /// A video of the page floats as the mini player (Picture-in-Picture).
    pub floating: bool,
}

impl MediaInfo {
    fn from_value(value: &Value) -> Option<Self> {
        let value = value
            .pointer("/result/value")
            .or_else(|| value.get("value"))
            .unwrap_or(value);
        if !value.get("has").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let number = |key: &str| value.get(key).and_then(Value::as_f64).unwrap_or(0.);
        Some(Self {
            playing: flag("playing"),
            muted: flag("muted"),
            video: flag("video"),
            title: value
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(200)
                .collect(),
            position: number("position"),
            duration: number("duration"),
            floating: flag("floating"),
        })
    }
}

/// Runs a script in a tab and returns its value.
pub async fn evaluate(
    commands: &mpsc::UnboundedSender<TabCommand>,
    script: String,
) -> Result<Value, String> {
    let (reply, answer) = oneshot::channel();
    commands
        .send(TabCommand::Evaluate { script, reply })
        .map_err(|_| "the tab is closed".to_owned())?;
    answer.await.map_err(|_| "the tab did not answer".to_owned())?
}

/// Reads what the tab plays; `None` when it has no media.
pub async fn probe(commands: &mpsc::UnboundedSender<TabCommand>) -> Option<MediaInfo> {
    let value = evaluate(commands, PROBE_SCRIPT.to_owned()).await.ok()?;
    MediaInfo::from_value(&value)
}

/// Applies a control to the tab's media.
pub async fn control(
    commands: &mpsc::UnboundedSender<TabCommand>,
    control: MediaControl,
) -> bool {
    evaluate(commands, control_script(control))
        .await
        .is_ok_and(|value| {
            value
                .pointer("/result/value")
                .unwrap_or(&value)
                .as_bool()
                .unwrap_or(false)
        })
}

/// The tabs with media, as last probed.
#[derive(Default)]
pub struct MediaCenter {
    tabs: BTreeMap<u64, MediaInfo>,
}

impl MediaCenter {
    /// Stores a probe result; `None` forgets the tab. Returns true when
    /// something changed (redraw then).
    pub fn update(&mut self, tab: u64, info: Option<MediaInfo>) -> bool {
        match info {
            Some(info) => {
                // The position moves every probe; only a visible change counts.
                let changed = self.tabs.get(&tab).is_none_or(|old| {
                    old.playing != info.playing
                        || old.muted != info.muted
                        || old.title != info.title
                        || (old.position - info.position).abs() >= 1.
                });
                self.tabs.insert(tab, info);
                changed
            }
            None => self.tabs.remove(&tab).is_some(),
        }
    }

    pub fn forget(&mut self, tab: u64) {
        self.tabs.remove(&tab);
    }

    /// Tabs that are playing, then tabs with paused media.
    pub fn entries(&self) -> Vec<(u64, &MediaInfo)> {
        let mut list: Vec<_> = self.tabs.iter().map(|(tab, info)| (*tab, info)).collect();
        list.sort_by_key(|(_, info)| !info.playing);
        list
    }

    /// True when any tab plays (the dock button lights up).
    pub fn any_playing(&self) -> bool {
        self.tabs.values().any(|info| info.playing)
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }
}

/// What a click in the dock asks for.
#[derive(Clone, Copy, Debug)]
pub enum MediaAction {
    Toggle(u64),
    ToggleMute(u64),
    /// Switch to the tab.
    Show(u64),
}

fn clock(seconds: f64) -> String {
    let total = seconds.max(0.) as u64;
    if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, total / 60 % 60, total % 60)
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

/// The dock panel: one row per tab with media.
pub fn panel<T: 'static>(
    center: &MediaCenter,
    colors: Palette,
    cx: &mut Context<T>,
    on_close: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_action: impl Fn(&mut T, MediaAction, &mut Window, &mut Context<T>) + 'static,
) -> gpui::AnyElement {
    let on_action = Rc::new(on_action);
    let mut list = div().flex().flex_col().gap(px(6.));
    for (tab, info) in center.entries() {
        let tab_id = tab;
        let toggle = Rc::clone(&on_action);
        let mute = Rc::clone(&on_action);
        let show = Rc::clone(&on_action);
        let progress = if info.duration > 0. {
            format!("{} / {}", clock(info.position), clock(info.duration))
        } else {
            "Live".to_owned()
        };
        list = list.child(
            div()
                .id(("media-row", tab as usize))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    icon_button(
                        ("media-toggle", tab as usize),
                        // The glyph set has no play/pause pair; Tick marks
                        // "playing" and Add "paused" until icons are added.
                        if info.playing { Icon::Remove } else { Icon::Add },
                        if info.playing { "Pause" } else { "Play" },
                        true,
                        colors,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        toggle(view, MediaAction::Toggle(tab_id), window, cx);
                    })),
                )
                .child(
                    div()
                        .id(("media-title", tab as usize))
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            show(view, MediaAction::Show(tab_id), window, cx);
                        }))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(text::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .child(if info.title.is_empty() {
                                    "Playing media".to_owned()
                                } else {
                                    info.title.clone()
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(text::CAPTION))
                                .text_color(colors.faint)
                                .child(format!(
                                    "{} · {}",
                                    if info.video { "Video" } else { "Audio" },
                                    progress
                                )),
                        ),
                )
                .child(
                    icon_button(
                        ("media-mute", tab as usize),
                        Icon::Mic,
                        if info.muted { "Unmute" } else { "Mute" },
                        true,
                        colors,
                    )
                    .when(info.muted, |button| button.opacity(0.5))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        mute(view, MediaAction::ToggleMute(tab_id), window, cx);
                    })),
                ),
        );
    }
    let empty = center.is_empty();
    let panel = menu_panel("media-center", colors)
        .top(px(84.))
        .right(px(12.))
        .w(px(320.))
        .px(px(12.))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .on_mouse_down_out(cx.listener(move |view, _, window, cx| on_close(view, window, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(glyph(Icon::Layers, colors.muted))
                .child(heading("Media", colors)),
        )
        .child(if empty {
            div()
                .text_size(px(text::LABEL))
                .text_color(colors.muted)
                .child("No tab is playing media.")
                .into_any_element()
        } else {
            list.into_any_element()
        });
    pop_in(panel, "media-center-in").into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_probe_result_in_either_wrapping() {
        let plain = serde_json::json!({"has": true, "playing": true, "title": "x", "duration": 10.0});
        let wrapped = serde_json::json!({"result": {"value": plain.clone()}});
        assert_eq!(MediaInfo::from_value(&plain), MediaInfo::from_value(&wrapped));
        assert!(MediaInfo::from_value(&serde_json::json!({"has": false})).is_none());
    }
}
