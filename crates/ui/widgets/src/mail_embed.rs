//! Cross-crate hooks for embedded Outlook (implemented on Windows in `app::mail_embed`).

use gpui_kit::*;

#[derive(Default)]
struct MailEmbedHook(Option<fn(&mut App)>);

impl Global for MailEmbedHook {}

pub fn available() -> bool {
    cfg!(windows)
}

pub fn register_unload(unload: fn(&mut App), cx: &mut App) {
    cx.set_global(MailEmbedHook(Some(unload)));
}

pub fn unload(cx: &mut App) {
    if let Some(f) = cx.try_global::<MailEmbedHook>().and_then(|h| h.0) {
        f(cx);
    }
}
