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

use crate::*;
#[allow(unused_imports)]
use crate::{
    InputMessage, InvocationError, PeerRef, SendCodeOptions, SendCodeOutcome,
    dialog::{Dialog, DialogIter, MessageIter},
    inline_iter, media, participants, search, update,
};
use ferogram_tl_types::{Cursor, Deserializable};

/// Result of a single `auth.importLoginToken` RPC call, before the response
/// bytes (if any) are parsed as `auth.LoginToken`. Used only after a DC
/// migration during QR login.
enum ImportOutcome {
    /// Login already fully completed; no bytes left to parse.
    Done(String),
    /// Call succeeded normally; parse this as `auth.LoginToken`.
    Body(Vec<u8>),
}

/// What a decoded `auth.LoginToken` means for the caller of
/// [`Client::check_qr_login`], after side effects (caching the user,
/// marking the client signed in) have already been applied.
enum LoginTokenOutcome {
    /// Either signed in (`Some(username)`) or still pending (`None`).
    Done(Option<String>),
    /// Redirected to another DC; contains the new DC id and token.
    Migrate(i32, Vec<u8>),
}

impl Client {
    /// Sign in as a bot.
    pub async fn bot_sign_in(&self, token: &str) -> Result<String, InvocationError> {
        tracing::info!("[ferogram::auth] not signed in; authenticating with bot token");
        let req = tl::functions::auth::ImportBotAuthorization {
            flags: 0,
            api_id: self.inner.api_id,
            api_hash: self.inner.api_hash.clone(),
            bot_auth_token: token.to_string(),
        };

        let result = self.invoke(&req).await?;

        let name = match result {
            tl::enums::auth::Authorization::Authorization(a) => {
                self.cache_user(&a.user).await;
                Self::extract_user_name(&a.user)
            }
            tl::enums::auth::Authorization::SignUpRequired(_) => {
                return Err(InvocationError::Deserialize(
                    "unexpected SignUpRequired during bot sign-in".into(),
                ));
            }
        };
        tracing::info!("[ferogram::auth] bot signed in: {name}");
        self.inner
            .is_bot
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .signed_in
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .welcomed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.sync_pts_state().await;
        Ok(name)
    }

    /// Request a login code for a user account.
    ///
    /// Returns [`SendCodeOutcome::CodeRequired`] in the normal case, the user
    /// must enter the received code and pass the bundled [`LoginToken`] to
    /// [`Client::sign_in`].
    ///
    /// Returns [`SendCodeOutcome::AlreadyAuthorized`] when Telegram recognizes
    /// a logout token supplied via [`SendCodeOptions::logout_tokens`] and
    /// authorizes the session immediately. In that case the client is already
    /// signed in and no code entry is needed.
    ///
    /// For standard usage with default delivery settings:
    ///
    /// ```rust,no_run
    /// # use ferogram::{Client, SendCodeOutcome};
    /// # async fn ex(client: Client) -> Result<(), Box<dyn std::error::Error>> {
    /// match client.request_login_code("+1234567890").await? {
    ///     SendCodeOutcome::CodeRequired(token) => {
    ///         // prompt user for code, then call client.sign_in(&token, code).await
    ///     }
    ///     SendCodeOutcome::PasswordRequired(token) => {
    ///         // prompt for the 2FA password, then call client.check_password
    ///     }
    ///     SendCodeOutcome::AlreadyAuthorized(name) => {
    ///         println!("Welcome back, {name}!");
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// To pass logout tokens or configure alternative delivery methods use
    /// [`Client::request_login_code_with_options`].
    pub async fn request_login_code(
        &self,
        phone: &str,
    ) -> Result<SendCodeOutcome, InvocationError> {
        self.request_login_code_with_options(phone, SendCodeOptions::default())
            .await
    }

    /// Like [`Client::request_login_code`] but with full control over
    /// `auth.sendCode` delivery settings.
    ///
    /// The most important field is [`SendCodeOptions::logout_tokens`]: supply
    /// future auth tokens from a previous `auth.loggedOut` response and
    /// Telegram may return [`SendCodeOutcome::AlreadyAuthorized`] without
    /// requiring any code entry.
    ///
    /// ```rust,no_run
    /// # use ferogram::{Client, SendCodeOptions, SendCodeOutcome};
    /// # async fn ex(client: Client, stored_token: Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
    /// let opts = SendCodeOptions {
    ///     logout_tokens: Some(vec![stored_token]),
    ///     ..Default::default()
    /// };
    /// match client.request_login_code_with_options("+1234567890", opts).await? {
    ///     SendCodeOutcome::PasswordRequired(token) => {
    ///         // prompt for the 2FA password, then call client.check_password
    ///     }
    ///     SendCodeOutcome::AlreadyAuthorized(name) => {
    ///         println!("Welcome back, {name}!");
    ///     }
    ///     SendCodeOutcome::CodeRequired(token) => {
    ///         // prompt for code, then call client.sign_in(&token, code).await
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn request_login_code_with_options(
        &self,
        phone: &str,
        mut opts: SendCodeOptions,
    ) -> Result<SendCodeOutcome, InvocationError> {
        // Auto-replay a future_auth_token captured by a previous sign_out()
        // on this session, unless the caller already supplied their own.
        if opts.logout_tokens.is_none()
            && let Some(token) = self.inner.future_auth_token.lock().clone()
        {
            tracing::debug!(
                "[ferogram::auth] replaying stored future_auth_token from a previous sign_out"
            );
            opts.logout_tokens = Some(vec![token]);
        }

        tracing::info!("[ferogram::auth] not signed in; requesting login code from Telegram");
        let req = self.make_send_code_req(phone, opts);
        match self.rpc_call_raw(&req).await {
            Ok(body) => self.handle_sent_code(phone, &body).await,
            Err(e) => self.password_or_error(e).await,
        }
    }

    /// Ask Telegram to resend the login code via a different delivery method.
    ///
    /// `token` is the [`LoginToken`] from the original [`Client::request_login_code`]
    /// call. `reason` is an optional client-side diagnostic string Telegram
    /// may log (e.g. `"user did not receive code"`); pass `None` for the
    /// default.
    ///
    /// Like [`Client::request_login_code`], this can return
    /// [`SendCodeOutcome::AlreadyAuthorized`] instead of a new code if
    /// Telegram authorizes the session outright.
    pub async fn resend_code(
        &self,
        token: &LoginToken,
        reason: Option<&str>,
    ) -> Result<SendCodeOutcome, InvocationError> {
        tracing::info!("[ferogram::auth] requesting a resend of the login code");
        let req = tl::functions::auth::ResendCode {
            phone_number: token.phone.clone(),
            phone_code_hash: token.phone_code_hash.clone(),
            reason: reason.map(str::to_string),
        };
        match self.rpc_call_raw(&req).await {
            Ok(body) => self.handle_sent_code(&token.phone, &body).await,
            Err(e) => self.password_or_error(e).await,
        }
    }

    /// With 2FA enabled, an accepted logout token makes Telegram answer
    /// `SESSION_PASSWORD_NEEDED` in place of sending a code.
    async fn password_or_error(
        &self,
        e: InvocationError,
    ) -> Result<SendCodeOutcome, InvocationError> {
        if !e.is("SESSION_PASSWORD_NEEDED") {
            return Err(e);
        }
        tracing::info!("[ferogram::auth] 2FA password required");
        let t = self.get_password_info().await?;
        Ok(SendCodeOutcome::PasswordRequired(Box::new(t)))
    }

    /// Decode an `auth.SentCode` response body and turn it into a
    /// [`SendCodeOutcome`]. Shared by [`Client::request_login_code_with_options`]
    /// and [`Client::resend_code`], both of which get this same response type
    /// back from Telegram.
    async fn handle_sent_code(
        &self,
        phone: &str,
        body: &[u8],
    ) -> Result<SendCodeOutcome, InvocationError> {
        use tl::enums::auth::{SentCode, SentCodeType};

        let mut cur = Cursor::from_slice(body);
        match tl::enums::auth::SentCode::deserialize(&mut cur)? {
            SentCode::SentCode(s) => {
                let sent_via = match &s.r#type {
                    SentCodeType::App(_) => {
                        "a Telegram message on another already-logged-in device/app \
                         (not SMS)"
                    }
                    SentCodeType::Sms(_) => "SMS",
                    SentCodeType::Call(_) => "a voice call reading out the code",
                    SentCodeType::FlashCall(_) => "a flash call (read the caller ID digits)",
                    SentCodeType::MissedCall(_) => "a missed call (read the last digits)",
                    SentCodeType::FragmentSms(_) => "Fragment SMS (fragment.com anonymous number)",
                    SentCodeType::FirebaseSms(_) => "SMS (Firebase-verified)",
                    SentCodeType::SmsWord(_) => "SMS (word code)",
                    SentCodeType::SmsPhrase(_) => "SMS (phrase code)",
                    SentCodeType::EmailCode(_) => "email",
                    SentCodeType::SetUpEmailRequired(_) => "email (setup required first)",
                };
                tracing::info!("[ferogram::auth] login code sent via {sent_via}");
                tracing::debug!(
                    "[ferogram::auth] phone_code_hash acquired (len={})",
                    s.phone_code_hash.len()
                );
                Ok(SendCodeOutcome::CodeRequired(LoginToken {
                    phone: phone.to_string(),
                    phone_code_hash: s.phone_code_hash,
                }))
            }
            SentCode::Success(s) => {
                // Telegram recognized a logout token and authorized the session
                // immediately, no code entry is needed.
                tracing::info!(
                    "[ferogram::auth] sentCodeSuccess: session authorized via logout token"
                );
                // Consume the token: Telegram issues a fresh one on the next
                // real sign_out, and holding onto a used one risks it being
                // stale or rejected on a later attempt.
                *self.inner.future_auth_token.lock() = None;
                self.mark_session_snapshot_dirty();
                match s.authorization {
                    tl::enums::auth::Authorization::Authorization(a) => {
                        self.cache_user(&a.user).await;
                        let name = Self::extract_user_name(&a.user);
                        tracing::info!(
                            "[ferogram::auth] fast re-auth complete; signed in: welcome, {name}"
                        );
                        self.inner
                            .signed_in
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        self.inner
                            .welcomed
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        let _ = self.sync_pts_state().await;
                        if let Some(t) = a.future_auth_token
                            && let Err(e) = self.save_future_auth_token(t).await
                        {
                            tracing::warn!(
                                "[ferogram::auth] could not save future_auth_token: {e}"
                            );
                        }
                        Ok(SendCodeOutcome::AlreadyAuthorized(name))
                    }
                    tl::enums::auth::Authorization::SignUpRequired(_) => {
                        Err(InvocationError::Deserialize(
                            "sentCodeSuccess returned SignUpRequired; account not registered"
                                .into(),
                        ))
                    }
                }
            }
            SentCode::PaymentRequired(_) => Err(InvocationError::Deserialize(
                "payment required to send code".into(),
            )),
        }
    }

    /// Complete sign-in with the code sent to the phone.
    pub async fn sign_in(&self, token: &LoginToken, code: &str) -> Result<String, SignInError> {
        tracing::debug!("[ferogram::auth] submitting auth.signIn");
        let req = tl::functions::auth::SignIn {
            auto_code_entry: false,
            phone_number: token.phone.clone(),
            phone_code_hash: token.phone_code_hash.clone(),
            phone_code: Some(code.trim().to_string()),
            email_verification: None,
        };

        let body = match self.rpc_call_raw(&req).await {
            Ok(b) => b,
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                tracing::info!("[ferogram::auth] 2FA password required");
                let t = self.get_password_info().await.map_err(SignInError::Other)?;
                return Err(SignInError::PasswordRequired(Box::new(t)));
            }
            Err(e) if e.is("PHONE_CODE_*") => {
                tracing::warn!("[ferogram::auth] login code rejected: {e}");
                return Err(SignInError::InvalidCode);
            }
            Err(e) => return Err(SignInError::Other(e)),
        };

        let mut cur = Cursor::from_slice(&body);
        match tl::enums::auth::Authorization::deserialize(&mut cur)
            .map_err(|e| SignInError::Other(e.into()))?
        {
            tl::enums::auth::Authorization::Authorization(a) => {
                self.cache_user(&a.user).await;
                let name = Self::extract_user_name(&a.user);
                tracing::info!("[ferogram::auth] signed in: welcome, {name}");
                self.inner
                    .signed_in
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.inner
                    .welcomed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = self.sync_pts_state().await;
                if let Some(t) = a.future_auth_token
                    && let Err(e) = self.save_future_auth_token(t).await
                {
                    tracing::warn!("[ferogram::auth] could not save future_auth_token: {e}");
                }
                Ok(name)
            }
            tl::enums::auth::Authorization::SignUpRequired(_) => {
                tracing::warn!(
                    "[ferogram::auth] phone number not registered on Telegram; sign-up required"
                );
                Err(SignInError::SignUpRequired)
            }
        }
    }

    /// Complete 2FA login.
    pub async fn check_password(
        &self,
        token: PasswordToken,
        password: impl AsRef<[u8]>,
    ) -> Result<String, InvocationError> {
        tracing::debug!("[ferogram::auth] computing SRP 2FA proof");
        let pw = token.password;
        let algo = pw
            .current_algo
            .ok_or_else(|| InvocationError::Deserialize("no current_algo".into()))?;
        let (salt1, salt2, p, g) = extract_password_params(&algo)?;
        let g_b = pw
            .srp_b
            .ok_or_else(|| InvocationError::Deserialize("no srp_b".into()))?;
        let a = pw.secure_random;
        let srp_id = pw
            .srp_id
            .ok_or_else(|| InvocationError::Deserialize("no srp_id".into()))?;

        let (salt1, salt2, p) = (salt1.to_vec(), salt2.to_vec(), p.to_vec());
        let password = password.as_ref().to_vec();
        let (m1, g_a) = tokio::task::spawn_blocking(move || {
            two_factor_auth::calculate_2fa(&salt1, &salt2, &p, g, &g_b, &a, password)
        })
        .await
        .map_err(|e| InvocationError::Deserialize(e.to_string()))?
        .map_err(|e| InvocationError::Deserialize(e.to_string()))?;
        let req = tl::functions::auth::CheckPassword {
            password: tl::enums::InputCheckPasswordSrp::InputCheckPasswordSrp(
                tl::types::InputCheckPasswordSrp {
                    srp_id,
                    a: g_a.to_vec(),
                    m1: m1.to_vec(),
                },
            ),
        };
        tracing::debug!("[ferogram::auth] submitting auth.checkPassword");

        let body: Vec<u8> = self.rpc_call_raw(&req).await?;
        let mut cur = Cursor::from_slice(&body);
        match tl::enums::auth::Authorization::deserialize(&mut cur)? {
            tl::enums::auth::Authorization::Authorization(a) => {
                self.cache_user(&a.user).await;
                let name = Self::extract_user_name(&a.user);
                tracing::info!("[ferogram::auth] 2FA verified; signed in: welcome, {name}");
                self.inner
                    .signed_in
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.inner
                    .welcomed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = self.sync_pts_state().await;
                if let Some(t) = a.future_auth_token
                    && let Err(e) = self.save_future_auth_token(t).await
                {
                    tracing::warn!("[ferogram::auth] could not save future_auth_token: {e}");
                }
                Ok(name)
            }
            tl::enums::auth::Authorization::SignUpRequired(_) => Err(InvocationError::Deserialize(
                "unexpected SignUpRequired after 2FA".into(),
            )),
        }
    }

    /// The stored `future_auth_token`, if any.
    pub fn future_auth_token(&self) -> Option<Vec<u8>> {
        self.inner.future_auth_token.lock().clone()
    }

    /// Store a `future_auth_token` and save the session, replacing any stored
    /// token. [`Client::request_login_code`] sends it on the next login.
    ///
    /// Login and logout tokens are stored automatically. Use this for a token
    /// kept outside this session.
    ///
    /// # Errors
    ///
    /// Returns the session backend's error if saving fails. The token stays in
    /// memory and the periodic saver retries.
    pub async fn save_future_auth_token(&self, token: Vec<u8>) -> Result<(), InvocationError> {
        *self.inner.future_auth_token.lock() = Some(token);
        self.save_session().await.inspect_err(|_| {
            self.mark_session_snapshot_dirty();
        })
    }

    /// Sign out and invalidate the current session.
    ///
    /// The session is saved before this returns. A `future_auth_token` from
    /// Telegram replaces the stored one; otherwise the stored one is kept. A failed save is logged and
    /// does not fail the sign-out. The token is included automatically on the next
    /// [`Client::request_login_code`] call to skip code entry for this
    /// device. Telegram omits the token when the account has 2FA enabled.
    pub async fn sign_out(&self) -> Result<bool, InvocationError> {
        let req = tl::functions::auth::LogOut {};
        match self.rpc_call_raw(&req).await {
            Ok(body) => {
                let mut cur = Cursor::from_slice(&body);
                match tl::enums::auth::LoggedOut::deserialize(&mut cur) {
                    Ok(tl::enums::auth::LoggedOut::LoggedOut(lo)) => {
                        if lo.future_auth_token.is_some() {
                            tracing::debug!(
                                "[ferogram::auth] received future_auth_token on logout"
                            );
                            *self.inner.future_auth_token.lock() = lo.future_auth_token;
                        }
                    }
                    Err(e) => {
                        tracing::debug!(
                            "[ferogram::auth] could not parse auth.LoggedOut ({e}); \
                             future_auth_token unavailable this session"
                        );
                    }
                }

                tracing::info!("[ferogram::auth] signed out");
                // Clear all pooled connections and cached auth keys so that
                // stale sockets cannot survive logout/reset.
                self.inner.dc_pool.lock().await.conns.clear();
                self.inner.transfer_pool.lock().await.conns.clear();
                {
                    let mut opts: tokio::sync::MutexGuard<
                        '_,
                        std::collections::HashMap<i32, DcEntry>,
                    > = self.inner.dc_options.lock().await;
                    for entry in opts.values_mut() {
                        entry.auth_key = None;
                        entry.first_salt = 0;
                    }
                }
                // Clear per-DC connect gates so fresh connections can be made after re-login.
                self.inner.dc_connect_gates.lock().clear();
                if let Err(e) = self.save_session().await {
                    tracing::warn!("[ferogram::auth] could not save session after sign out: {e}");
                    // Leave it for the periodic saver to retry.
                    self.mark_session_snapshot_dirty();
                }
                Ok(true)
            }
            Err(e) if e.is("AUTH_KEY_UNREGISTERED") => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Fetch user info by ID. Returns `None` for each ID that is not found.
    ///
    /// Used internally by [`update::IncomingMessage::sender_user`].
    pub async fn get_users_by_id(
        &self,
        ids: &[i64],
    ) -> Result<Vec<Option<crate::types::User>>, InvocationError> {
        let cache: tokio::sync::RwLockReadGuard<'_, crate::PeerCache> =
            self.inner.peer_cache.read().await;
        let input_ids: Vec<tl::enums::InputUser> = ids
            .iter()
            .map(|&id| {
                if id == 0 {
                    tl::enums::InputUser::UserSelf
                } else {
                    let hash = cache.users.get(&id).copied().unwrap_or(0);
                    tl::enums::InputUser::InputUser(tl::types::InputUser {
                        user_id: id,
                        access_hash: hash,
                    })
                }
            })
            .collect();
        drop(cache);
        let req = tl::functions::users::GetUsers { id: input_ids };
        let body: Vec<u8> = self.rpc_call_raw(&req).await?;
        let mut cur = Cursor::from_slice(&body);
        let users = Vec::<tl::enums::User>::deserialize(&mut cur)?;
        self.cache_users_slice(&users).await;
        Ok(users
            .into_iter()
            .map(crate::types::User::from_raw)
            .collect())
    }

    /// Resolve a user by message context (no access_hash required).
    /// Returns `None` if Telegram returns no matching user.
    pub async fn get_user_from_message(
        &self,
        peer: tl::enums::InputPeer,
        msg_id: i32,
        user_id: i64,
    ) -> Result<Option<tl::types::User>, InvocationError> {
        let req = tl::functions::users::GetUsers {
            id: vec![tl::enums::InputUser::FromMessage(
                tl::types::InputUserFromMessage {
                    peer,
                    msg_id,
                    user_id,
                },
            )],
        };
        let body: Vec<u8> = self.rpc_call_raw(&req).await?;
        let mut cur = Cursor::from_slice(&body);
        let users = Vec::<tl::enums::User>::deserialize(&mut cur)?;
        self.cache_users_slice(&users).await;
        Ok(users.into_iter().find_map(|u| match u {
            tl::enums::User::User(u) => Some(u),
            _ => None,
        }))
    }

    /// The logged-in account's numeric user ID, if already known.
    ///
    /// This is a cheap, synchronous, no-network lookup of a value captured
    /// automatically the first time a `User` object with `is_self == true`
    /// was cached (sign-in, `get_me()`, etc.). Returns `None` only if neither
    /// has happened yet in this session - call `my_id_or_fetch()` for a
    /// version that falls back to a network call in that case.
    pub fn my_id(&self) -> Option<i64> {
        match self
            .inner
            .self_user_id
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => None,
            id => Some(id),
        }
    }

    /// Like [`my_id`](Self::my_id), but performs a one-time `get_me()` call
    /// to populate the cache if it isn't already known.
    pub async fn my_id_or_fetch(&self) -> Result<i64, InvocationError> {
        if let Some(id) = self.my_id() {
            return Ok(id);
        }
        Ok(self.get_me().await?.id)
    }

    /// Fetch information about the logged-in user.
    pub async fn get_me(&self) -> Result<tl::types::User, InvocationError> {
        let req = tl::functions::users::GetUsers {
            id: vec![tl::enums::InputUser::UserSelf],
        };
        let body: Vec<u8> = self.rpc_call_raw(&req).await?;
        let mut cur = Cursor::from_slice(&body);
        let users = Vec::<tl::enums::User>::deserialize(&mut cur)?;
        self.cache_users_slice(&users).await;
        users
            .into_iter()
            .find_map(|u| match u {
                tl::enums::User::User(u) => Some(u),
                _ => None,
            })
            .ok_or_else(|| InvocationError::Deserialize("getUsers returned no user".into()))
    }

    pub(crate) async fn get_password_info(&self) -> Result<PasswordToken, InvocationError> {
        tracing::debug!("[ferogram::auth] fetching 2FA password parameters");
        let body = self
            .rpc_call_raw(&tl::functions::account::GetPassword {})
            .await?;
        let mut cur = Cursor::from_slice(&body);
        let tl::enums::account::Password::Password(pw) =
            tl::enums::account::Password::deserialize(&mut cur)?;
        Ok(PasswordToken { password: pw })
    }

    fn make_send_code_req(
        &self,
        phone: &str,
        opts: SendCodeOptions,
    ) -> tl::functions::auth::SendCode {
        tl::functions::auth::SendCode {
            phone_number: phone.to_string(),
            api_id: self.inner.api_id,
            api_hash: self.inner.api_hash.clone(),
            settings: tl::enums::CodeSettings::CodeSettings(tl::types::CodeSettings {
                sim_status: None,
                allow_flashcall: opts.allow_flashcall,
                current_number: opts.current_number,
                allow_app_hash: opts.allow_app_hash,
                allow_missed_call: opts.allow_missed_call,
                allow_firebase: opts.allow_firebase,
                unknown_number: opts.unknown_number,
                logout_tokens: opts.logout_tokens,
                token: opts.token,
                app_sandbox: opts.app_sandbox,
            }),
        }
    }

    pub(crate) fn extract_user_name(user: &tl::enums::User) -> String {
        match user {
            tl::enums::User::User(u) => format!(
                "{} {}",
                u.first_name.as_deref().unwrap_or(""),
                u.last_name.as_deref().unwrap_or("")
            )
            .trim()
            .to_string(),
            tl::enums::User::Empty(_) => "(unknown)".into(),
        }
    }

    /// Generate a QR-code login token.
    ///
    /// Returns `(token_bytes, expires_unix_ts)`. Encode `token_bytes` as a
    /// `tg://login?token=<base64url>` URL and present as a QR code.
    ///
    /// While the QR code is on screen, poll [`Client::check_qr_login`] (or
    /// call this method again). Once the phone confirms, the call signs the
    /// client in and returns an empty token with an expiry of `0`. A token
    /// is only valid until `expires`; call this again for a fresh one.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use ferogram::Client;
    /// # async fn ex(client: Client) -> Result<(), Box<dyn std::error::Error>> {
    /// let (token, expires) = client.export_login_token().await?;
    /// // base64url-encode `token` and make a QR code
    /// # Ok(()) }
    /// ```
    pub async fn export_login_token(&self) -> Result<(Vec<u8>, i32), InvocationError> {
        let req = tl::functions::auth::ExportLoginToken {
            api_id: self.inner.api_id,
            api_hash: self.inner.api_hash.clone(),
            except_ids: vec![],
        };
        let body: Vec<u8> = self.rpc_call_raw(&req).await?;
        let mut cur = Cursor::from_slice(&body);
        let mut token = tl::enums::auth::LoginToken::deserialize(&mut cur)?;

        if let tl::enums::auth::LoginToken::MigrateTo(m) = token {
            // The token lives on another DC. Move there and import it; the
            // answer is either a fresh token or, if the phone already
            // confirmed, the final authorization.
            self.migrate_to(m.dc_id).await?;
            let req2 = tl::functions::auth::ImportLoginToken { token: m.token };
            let body2 = self.rpc_call_raw(&req2).await?;
            let mut cur2 = Cursor::from_slice(&body2);
            token = tl::enums::auth::LoginToken::deserialize(&mut cur2)?;
        }

        match token {
            tl::enums::auth::LoginToken::LoginToken(t) => Ok((t.token, t.expires)),
            tl::enums::auth::LoginToken::Success(s) => {
                // The phone confirmed before or while we asked.
                if let tl::enums::auth::Authorization::Authorization(a) = s.authorization {
                    self.cache_user(&a.user).await;
                    Self::extract_user_name(&a.user);
                    self.inner
                        .signed_in
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.inner
                        .welcomed
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = self.sync_pts_state().await;
                    if let Some(t) = a.future_auth_token
                        && let Err(e) = self.save_future_auth_token(t).await
                    {
                        tracing::warn!("[ferogram::auth] could not save future_auth_token: {e}");
                    }
                }
                Ok((vec![], 0))
            }
            tl::enums::auth::LoginToken::MigrateTo(_) => Err(InvocationError::Deserialize(
                "QR login: migrated twice for auth.importLoginToken".into(),
            )),
        }
    }

    /// Check whether the QR code shown to the user has been scanned.
    ///
    /// Call this repeatedly (every second or two) while the QR code from
    /// [`Client::export_login_token`] is on screen. It asks Telegram for the
    /// current login token again, which is how a not yet authorized client
    /// learns that the phone confirmed the login.
    ///
    /// Returns `Some(username)` once the login completed, or `None` while
    /// it is still pending. Stop polling and export a fresh token when the
    /// one you rendered passes its expiry time.
    ///
    /// Returns [`SignInError::PasswordRequired`] if the account has 2FA
    /// enabled; pass the contained token to [`Client::check_password`] to
    /// finish. Returns [`SignInError::SignUpRequired`] if Telegram reports
    /// the scanning account isn't registered (shouldn't normally happen for
    /// QR login, but handled for completeness).
    ///
    /// The `token` argument is not needed by the protocol and is ignored.
    /// It is kept so existing callers keep compiling.
    pub async fn check_qr_login(&self, token: Vec<u8>) -> Result<Option<String>, SignInError> {
        let _ = token;
        let req = tl::functions::auth::ExportLoginToken {
            api_id: self.inner.api_id,
            api_hash: self.inner.api_hash.clone(),
            except_ids: vec![],
        };
        let body = match self.rpc_call_raw(&req).await {
            Ok(b) => b,
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                tracing::info!("[ferogram::auth] 2FA password required to finish QR login");
                let t = self.get_password_info().await?;
                return Err(SignInError::PasswordRequired(Box::new(t)));
            }
            Err(e) => return Err(e.into()),
        };
        let mut cur = Cursor::from_slice(&body);
        let lt =
            tl::enums::auth::LoginToken::deserialize(&mut cur).map_err(InvocationError::from)?;

        match self.interpret_login_token(lt).await? {
            LoginTokenOutcome::Done(name) => Ok(name),
            LoginTokenOutcome::Migrate(dc_id, token) => {
                tracing::debug!("[ferogram::auth] QR login token belongs to DC{dc_id}; migrating");
                self.migrate_to(dc_id).await?;
                self.import_migrated_login_token(token).await
            }
        }
    }

    /// Makes one `auth.importLoginToken` call and maps its documented error
    /// codes (see the "Possible errors" table on the method's page) onto
    /// [`SignInError`], or resolves `AUTH_TOKEN_ALREADY_ACCEPTED` directly
    /// into a signed-in identity.
    async fn call_import_login_token(
        &self,
        req: &tl::functions::auth::ImportLoginToken,
    ) -> Result<ImportOutcome, SignInError> {
        match self.rpc_call_raw(req).await {
            Ok(b) => Ok(ImportOutcome::Body(b)),
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                tracing::info!("[ferogram::auth] 2FA password required to finish QR login");
                let t = self.get_password_info().await?;
                Err(SignInError::PasswordRequired(Box::new(t)))
            }
            Err(e) if e.is("AUTH_TOKEN_ALREADY_ACCEPTED") => {
                // This exact token was already accepted (e.g. a retried
                // poll after a dropped response, or a second concurrent
                // poll). The account is authorized on this connection now,
                // so fetch the identity instead of erroring the caller.
                tracing::debug!("[ferogram::auth] QR token already accepted; fetching identity");
                let me = self.get_me().await?;
                let name = Self::extract_user_name(&tl::enums::User::User(me));
                self.inner
                    .signed_in
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.inner
                    .welcomed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = self.sync_pts_state().await;
                Ok(ImportOutcome::Done(name))
            }
            Err(e)
                if e.is("AUTH_TOKEN_EXPIRED")
                    || e.is("AUTH_TOKEN_INVALID")
                    || e.is("AUTH_TOKEN_INVALIDX") =>
            {
                // The token is dead; the only way forward is exporting a
                // fresh one and restarting the QR flow from scratch.
                tracing::info!("[ferogram::auth] QR token expired/invalid; export a new one");
                Err(SignInError::InvalidCode)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Applies the side effects of a decoded `auth.LoginToken` (caching the
    /// user, marking the client signed in, syncing PTS state) and reports
    /// what happened. Does not make any further RPC calls itself.
    async fn interpret_login_token(
        &self,
        token: tl::enums::auth::LoginToken,
    ) -> Result<LoginTokenOutcome, SignInError> {
        match token {
            tl::enums::auth::LoginToken::Success(s) => match s.authorization {
                tl::enums::auth::Authorization::Authorization(a) => {
                    self.cache_user(&a.user).await;
                    let name = Self::extract_user_name(&a.user);
                    tracing::info!(
                        "[ferogram::auth] QR login complete; signed in: welcome, {name}"
                    );
                    self.inner
                        .signed_in
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.inner
                        .welcomed
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = self.sync_pts_state().await;
                    if let Some(t) = a.future_auth_token
                        && let Err(e) = self.save_future_auth_token(t).await
                    {
                        tracing::warn!("[ferogram::auth] could not save future_auth_token: {e}");
                    }
                    Ok(LoginTokenOutcome::Done(Some(name)))
                }
                tl::enums::auth::Authorization::SignUpRequired(_) => {
                    Err(SignInError::SignUpRequired)
                }
            },
            // Not scanned yet.
            tl::enums::auth::LoginToken::LoginToken(_) => Ok(LoginTokenOutcome::Done(None)),
            tl::enums::auth::LoginToken::MigrateTo(m) => {
                Ok(LoginTokenOutcome::Migrate(m.dc_id, m.token))
            }
        }
    }

    /// Imports a token received in `auth.loginTokenMigrateTo` on the DC we
    /// just migrated to. This is the one place the new client calls
    /// `auth.importLoginToken`. Telegram does not redirect twice, so a
    /// second `MigrateTo` is treated as a protocol error.
    async fn import_migrated_login_token(
        &self,
        token: Vec<u8>,
    ) -> Result<Option<String>, SignInError> {
        let req = tl::functions::auth::ImportLoginToken { token };
        let body = match self.call_import_login_token(&req).await? {
            ImportOutcome::Done(name) => return Ok(Some(name)),
            ImportOutcome::Body(b) => b,
        };
        let mut cur = Cursor::from_slice(&body);
        let lt =
            tl::enums::auth::LoginToken::deserialize(&mut cur).map_err(InvocationError::from)?;
        match self.interpret_login_token(lt).await? {
            LoginTokenOutcome::Done(name) => Ok(name),
            LoginTokenOutcome::Migrate(..) => {
                Err(SignInError::Other(InvocationError::Deserialize(
                    "QR login: migrated twice for auth.importLoginToken".into(),
                )))
            }
        }
    }
}

// Helper: extract SRP parameters from a PasswordKdfAlgo.
#[allow(clippy::type_complexity)]
fn extract_password_params(
    algo: &tl::enums::PasswordKdfAlgo,
) -> Result<(&[u8], &[u8], &[u8], i32), InvocationError> {
    // Match the SHA256^2 + PBKDF2 + ModPow variant (only non-Unknown variant)
    match algo {
        tl::enums::PasswordKdfAlgo::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(a) => {
            Ok((&a.salt1, &a.salt2, &a.p, a.g))
        }
        _ => Err(InvocationError::Deserialize("unknown 2FA algo".into())),
    }
}
