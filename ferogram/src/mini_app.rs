/*
 * Copyright (c) 2026 Ankit Chaubey <ankitchaubey.dev@gmail.com>
 * https://github.com/ankit-chaubey
 *
 * Project: ferogram
 * Website: https://ferogram.dev
 *
 * Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
 * https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
 * <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
 * This file may not be copied, modified, or distributed except according
 * to those terms.
 */

use ferogram_tl_types as tl;

use crate::Client;
use crate::errors::InvocationError;

/// Which kind of mini-app to open.
///
/// Passed to [`Client::open_mini_app`].
pub enum MiniApp {
    /// The bot's main mini-app (no inline button required).
    Main,
    /// A URL-based WebView mini-app (full JS bridge, generates a `query_id`).
    Url(String),
    /// A registered bot app opened by its TL handle (deeplink style).
    App {
        /// The bot that owns the app.
        bot: tl::enums::InputUser,
        /// The app handle returned by `messages.GetBotApp`.
        app: tl::enums::InputBotApp,
        /// Optional start parameter forwarded to the app.
        start_param: Option<String>,
    },
    /// A simple WebView with no JS bridge and no `query_id`.
    Simple(String),
}

/// Extra settings for [`Client::open_mini_app`].
///
/// `bot` is the bot that owns the app. It defaults to the current account,
/// which is only right when the client itself is that bot.
#[derive(Clone, Default)]
pub struct MiniAppOptions {
    pub bot: Option<tl::enums::InputUser>,
    pub compact: bool,
    pub fullscreen: bool,
    pub silent: bool,
    pub from_bot_menu: bool,
    pub write_allowed: bool,
    pub start_param: Option<String>,
    /// Theme as a JSON string, passed to the app as `theme_params`.
    pub theme_params: Option<String>,
    /// Platform name sent to the bot, `"android"` when unset.
    pub platform: Option<String>,
    pub reply_to: Option<i32>,
    pub send_as: Option<crate::PeerRef>,
}

/// An active mini-app session returned by [`Client::open_mini_app`].
///
/// Call [`prolong`](MiniAppSession::prolong) periodically to keep the session
/// alive while the user interacts with the WebView.
pub struct MiniAppSession {
    /// The URL the WebView should load.
    pub url: String,
    /// The `query_id` for answering `web_app_data` callbacks (`None` for Simple).
    pub query_id: Option<i64>,
    pub(crate) client: Client,
    pub(crate) input_peer: tl::enums::InputPeer,
    pub(crate) bot: tl::enums::InputUser,
    pub(crate) silent: bool,
    pub(crate) reply_to: Option<tl::enums::InputReplyTo>,
    pub(crate) send_as: Option<tl::enums::InputPeer>,
}

impl MiniAppSession {
    #[allow(dead_code)]
    pub(crate) fn from_result(
        client: Client,
        input_peer: tl::enums::InputPeer,
        res: tl::enums::WebViewResult,
    ) -> Result<Self, InvocationError> {
        match res {
            tl::enums::WebViewResult::Url(r) => Ok(Self {
                url: r.url,
                query_id: r.query_id,
                client,
                input_peer,
                bot: tl::enums::InputUser::UserSelf,
                silent: false,
                reply_to: None,
                send_as: None,
            }),
        }
    }

    /// Extend the session lifetime.
    ///
    /// Telegram requires this to be called every ~25 seconds while the user is
    /// actively using the mini-app.
    pub async fn prolong(&self) -> Result<(), InvocationError> {
        self.client
            .invoke(&tl::functions::messages::ProlongWebView {
                silent: self.silent,
                peer: self.input_peer.clone(),
                bot: self.bot.clone(),
                query_id: self.query_id.unwrap_or(0),
                reply_to: self.reply_to.clone(),
                send_as: self.send_as.clone(),
            })
            .await
            .map(|_: bool| ())
    }
}
