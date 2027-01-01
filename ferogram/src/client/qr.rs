//! QR code login.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use ferogram_tl_types as tl;

use crate::{Client, SignInError};

/// Whether the container carries `updateLoginToken`, sent once a logged in
/// app accepts the code.
pub(super) fn has_login_token(updates: &tl::enums::Updates) -> bool {
    use tl::enums::{Update, Updates};

    let is_token = |u: &Update| matches!(u, Update::LoginToken);
    match updates {
        Updates::UpdateShort(u) => is_token(&u.update),
        Updates::Updates(u) => u.updates.iter().any(is_token),
        Updates::Combined(u) => u.updates.iter().any(is_token),
        _ => false,
    }
}

/// A login QR code to show to the user.
#[derive(Debug, Clone)]
pub struct QrCode {
    /// The `tg://login?token=...` link to encode.
    pub url: String,
    /// Unix time at which this code expires.
    pub expires: i32,
}

impl QrCode {
    fn new(token: &[u8], expires: i32) -> Self {
        Self {
            url: format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token)),
            expires,
        }
    }

    /// Draw the code with Unicode blocks, for a terminal with a dark
    /// background. Returns `None` if the link is too long to encode.
    #[cfg(feature = "qr")]
    pub fn render(&self) -> Option<String> {
        use qrcode::render::unicode::Dense1x2;

        let code = qrcode::QrCode::new(self.url.as_bytes()).ok()?;
        Some(
            code.render::<Dense1x2>()
                .dark_color(Dense1x2::Light)
                .light_color(Dense1x2::Dark)
                .build(),
        )
    }
}

/// Time to keep one code on screen. Bounded so that a wrong local clock can
/// neither spin the refresh loop nor leave a dead code up.
fn lifetime(expires: i32) -> Duration {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    Duration::from_secs((i64::from(expires) - now).clamp(5, 30) as u64)
}

impl Client {
    /// Log in by QR code.
    ///
    /// `show` is called with each new code: once at the start, then every
    /// time the previous one expires. The user scans it from a logged in
    /// Telegram app under Settings > Devices > Link Desktop Device.
    ///
    /// The login completes when `updateLoginToken` arrives. If that update is
    /// missed, it completes when the code on screen expires.
    ///
    /// Returns the account's display name. This waits until the code is
    /// scanned, so wrap it in [`tokio::time::timeout`] to give up earlier.
    ///
    /// # Errors
    ///
    /// [`SignInError::PasswordRequired`] if the account has 2FA enabled; pass
    /// the token to [`Client::check_password`] to finish.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use ferogram::Client;
    /// # async fn ex(client: Client) -> Result<(), Box<dyn std::error::Error>> {
    /// let name = client.qr_login(|qr| println!("{}", qr.url)).await?;
    /// # Ok(()) }
    /// ```
    pub async fn qr_login(&self, mut show: impl FnMut(&QrCode)) -> Result<String, SignInError> {
        loop {
            let (token, expires) = match self.export_login_token().await {
                Ok(t) => t,
                Err(e) => match self.qr_error(e.into()).await {
                    Some(e) => return Err(e),
                    None => continue,
                },
            };
            // An empty token means the login already went through.
            if token.is_empty() {
                return self.signed_in_name().await;
            }

            show(&QrCode::new(&token, expires));

            // Export again on whichever comes first: the scan or the expiry.
            tokio::select! {
                () = self.inner.login_token_notify.notified() => {}
                () = tokio::time::sleep(lifetime(expires)) => {}
            }
        }
    }

    /// `None` means the code is dead and a new one should be exported.
    async fn qr_error(&self, e: SignInError) -> Option<SignInError> {
        match e {
            SignInError::InvalidCode => None,
            SignInError::Other(e) if e.is("AUTH_TOKEN_*") => None,
            SignInError::Other(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                Some(match self.get_password_info().await {
                    Ok(t) => SignInError::PasswordRequired(Box::new(t)),
                    Err(e) => e.into(),
                })
            }
            e => Some(e),
        }
    }

    async fn signed_in_name(&self) -> Result<String, SignInError> {
        let me = self.get_me().await?;
        Ok(Self::extract_user_name(&tl::enums::User::User(me)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_login_token_update() {
        let short =
            |update| tl::enums::Updates::UpdateShort(tl::types::UpdateShort { update, date: 0 });
        assert!(has_login_token(&short(tl::enums::Update::LoginToken)));
        assert!(!has_login_token(&short(tl::enums::Update::PtsChanged)));
        assert!(!has_login_token(&tl::enums::Updates::TooLong));
    }

    #[test]
    fn link_uses_unpadded_base64url() {
        let qr = QrCode::new(&[0xfb, 0xff], 0);
        assert_eq!(qr.url, "tg://login?token=-_8");
    }

    #[test]
    fn lifetime_is_bounded() {
        assert_eq!(lifetime(0), Duration::from_secs(5));
        assert_eq!(lifetime(i32::MAX), Duration::from_secs(30));
    }

    #[cfg(feature = "qr")]
    #[test]
    fn renders_a_login_link() {
        assert!(QrCode::new(&[7; 32], 0).render().is_some());
    }
}
