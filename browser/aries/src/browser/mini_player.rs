//! The mini player: a video of the page lifted into a small floating window.
//! It is also what Picture-in-Picture (`video.requestPictureInPicture()`)
//! opens.
//!
//! How it works today: the page's own `<video>` is pinned to a corner of its
//! page (`position: fixed`, 320 px wide, draggable by a handle, with a close
//! button). The video is never moved in the document, because browsers pause
//! a media element that is removed. So the mini player floats over its own
//! page. It cannot follow the person to another tab, and it is not a window
//! of its own: that needs the engine to hand video frames to the window, which
//! it does not do yet. While the person is on another tab, [`bar`] shows a
//! small control strip in the window with play/pause and "back to the tab".

use std::rc::Rc;

use gpui::{Context, FontWeight, Window, div, prelude::*, px};
use tokio::sync::mpsc;

use super::media_center::{self, MediaControl};
use crate::{
    host::TabCommand,
    icons::Icon,
    palette::{Palette, text},
    ui::{icon_button, menu_panel, pop_in},
};

/// Runs in the page. Floats the playing video (or the biggest one). Returns
/// true when a video is floating afterwards.
pub const ENTER_SCRIPT: &str = r#"(function(){try{
if(window.__ariesMini)return true;
var vs=Array.prototype.slice.call(document.querySelectorAll('video')),v=null,best=0;
vs.forEach(function(e){var a=(e.videoWidth||0)*(e.videoHeight||0);
 if(!v||(!e.paused&&v.paused)||(e.paused===v.paused&&a>best)){v=e;best=a;}});
if(!v)return false;
var r=v.getBoundingClientRect();
var ph=document.createElement('div');
ph.style.cssText='width:'+Math.max(r.width,1)+'px;height:'+Math.max(r.height,1)+'px;background:#000;display:'+(getComputedStyle(v).display==='inline'?'inline-block':'block');
v.parentNode.insertBefore(ph,v);
var saved=v.getAttribute('style'),savedControls=v.controls;
var w=320,h=Math.round(w*((v.videoHeight||9)/(v.videoWidth||16)));
v.style.cssText=(saved||'')+';position:fixed!important;right:16px!important;bottom:16px!important;left:auto!important;top:auto!important;width:'+w+'px!important;height:'+h+'px!important;max-width:none!important;z-index:2147483646!important;background:#000!important;border-radius:10px!important;box-shadow:0 8px 28px rgba(0,0,0,.45)!important;object-fit:contain!important;transform:none!important';
v.controls=true;
var bar=document.createElement('div');
bar.style.cssText='position:fixed;z-index:2147483647;height:22px;width:'+w+'px;background:rgba(20,20,24,.85);border-radius:10px 10px 0 0;cursor:move;color:#fff;font:12px system-ui,sans-serif;display:flex;align-items:center;justify-content:flex-end;padding:0 8px;box-sizing:border-box';
var close=document.createElement('span');close.textContent='\u00d7';close.style.cssText='cursor:pointer;font-size:16px;line-height:22px;padding:0 4px';
bar.appendChild(close);document.documentElement.appendChild(bar);
function place(){var q=v.getBoundingClientRect();bar.style.left=q.left+'px';bar.style.top=(q.top-22)+'px';}
place();
var drag=null;
bar.addEventListener('mousedown',function(e){if(e.target===close)return;var q=v.getBoundingClientRect();drag={dx:e.clientX-q.left,dy:e.clientY-q.top};e.preventDefault();});
function move(e){if(!drag)return;var x=Math.min(Math.max(e.clientX-drag.dx,0),innerWidth-w),y=Math.min(Math.max(e.clientY-drag.dy,22),innerHeight-h);
 v.style.setProperty('left',x+'px','important');v.style.setProperty('top',y+'px','important');v.style.setProperty('right','auto','important');v.style.setProperty('bottom','auto','important');place();}
function up(){drag=null;}
document.addEventListener('mousemove',move,true);document.addEventListener('mouseup',up,true);
function exit(){document.removeEventListener('mousemove',move,true);document.removeEventListener('mouseup',up,true);
 if(saved===null)v.removeAttribute('style');else v.setAttribute('style',saved);v.controls=savedControls;
 bar.remove();ph.remove();delete window.__ariesMini;}
close.addEventListener('click',exit);
window.__ariesMini={exit:exit,video:v};
return true;}catch(e){return false;}})()"#;

/// Runs in the page. Puts the video back. True when one was floating.
pub const EXIT_SCRIPT: &str =
    "(function(){try{if(window.__ariesMini){window.__ariesMini.exit();return true;}return false;}catch(e){return false;}})()";

fn truthy(value: &serde_json::Value) -> bool {
    value
        .pointer("/result/value")
        .unwrap_or(value)
        .as_bool()
        .unwrap_or(false)
}

/// The mini player of one window.
#[derive(Default)]
pub struct MiniPlayer {
    /// Tab whose video floats.
    tab: Option<u64>,
}

impl MiniPlayer {
    pub fn tab(&self) -> Option<u64> {
        self.tab
    }

    /// True when the strip should show: a video floats in a tab that is not
    /// the one in front.
    pub fn shows_bar(&self, active: u64) -> bool {
        self.tab.is_some_and(|tab| tab != active)
    }

    /// Floats the video of `tab`. This is also the call for
    /// `requestPictureInPicture()`: pass the tab that asked. Returns false
    /// when the page has no video.
    pub async fn enter(
        &mut self,
        tab: u64,
        commands: &mpsc::UnboundedSender<TabCommand>,
    ) -> bool {
        let floating = media_center::evaluate(commands, ENTER_SCRIPT.to_owned())
            .await
            .is_ok_and(|value| truthy(&value));
        if floating {
            self.tab = Some(tab);
        }
        floating
    }

    /// Puts the video back in its page.
    pub async fn exit(&mut self, commands: &mpsc::UnboundedSender<TabCommand>) {
        self.tab = None;
        let _ = media_center::evaluate(commands, EXIT_SCRIPT.to_owned()).await;
    }

    /// A probe of `tab` saw whether a video of its page floats (the page
    /// asked for Picture-in-Picture itself). Returns true when this changed.
    pub fn note_probe(&mut self, tab: u64, floating: bool) -> bool {
        match (floating, self.tab) {
            (true, current) if current != Some(tab) => {
                self.tab = Some(tab);
                true
            }
            (false, Some(current)) if current == tab => {
                self.tab = None;
                true
            }
            _ => false,
        }
    }

    /// The tab closed or navigated: nothing floats any more.
    pub fn forget(&mut self, tab: u64) {
        if self.tab == Some(tab) {
            self.tab = None;
        }
    }
}

/// What a click in the strip asks for.
#[derive(Clone, Copy, Debug)]
pub enum MiniAction {
    /// Play or pause the floating video.
    Toggle,
    /// Switch to the tab the video belongs to.
    ShowTab,
    /// Put the video back and close the strip.
    Close,
}

/// The strip in the window's bottom-right corner while the person is on
/// another tab.
pub fn bar<T: 'static>(
    title: &str,
    playing: bool,
    colors: Palette,
    cx: &mut Context<T>,
    on_action: impl Fn(&mut T, MiniAction, &mut Window, &mut Context<T>) + 'static,
) -> gpui::AnyElement {
    let on_action = Rc::new(on_action);
    let button = |id: &'static str,
                  symbol: Icon,
                  label: &'static str,
                  action: MiniAction,
                  cx: &mut Context<T>| {
        let on_action = Rc::clone(&on_action);
        icon_button(id, symbol, label, true, colors).on_click(cx.listener(
            move |view, _, window, cx| on_action(view, action, window, cx),
        ))
    };
    let panel = menu_panel("mini-player", colors)
        .bottom(px(16.))
        .right(px(16.))
        .w(px(300.))
        .px(px(10.))
        .py(px(8.))
        .flex()
        .items_center()
        .gap(px(6.))
        .child(button(
            "mini-toggle",
            if playing { Icon::Remove } else { Icon::Add },
            if playing { "Pause" } else { "Play" },
            MiniAction::Toggle,
            cx,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(text::BODY))
                .font_weight(FontWeight::MEDIUM)
                .child(if title.is_empty() { "Video".to_owned() } else { title.to_owned() }),
        )
        .child(button("mini-show", Icon::NewWindow, "Back to the tab", MiniAction::ShowTab, cx))
        .child(button("mini-close", Icon::Close, "Close mini player", MiniAction::Close, cx));
    pop_in(panel, "mini-player-in").into_any_element()
}

/// Play or pause the floating video from the strip.
pub async fn toggle(commands: &mpsc::UnboundedSender<TabCommand>) -> bool {
    media_center::control(commands, MediaControl::Toggle).await
}
