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

// MtProxyConfig has moved to ferogram-connect. Re-export for backward compatibility.
pub use ferogram_connect::MtProxyConfig;

/// Parse a Telegram MTProxy link (`https://t.me/proxy?...` or `tg://proxy?...`).
/// Returns `None` if the URL is invalid or not an MTProxy link.
pub fn parse_proxy_link(url: &str) -> Option<MtProxyConfig> {
    use ferogram_connect::TransportKind;
    let (query, port_str, host) = {
        let rest = url
            .strip_prefix("https://t.me/proxy?")
            .or_else(|| url.strip_prefix("tg://proxy?"))?;
        let params: std::collections::HashMap<_, _> = rest
            .split('&')
            .filter_map(|kv| {
                let mut it = kv.splitn(2, '=');
                Some((it.next()?, it.next()?))
            })
            .collect();
        let server = params.get("server")?.to_string();
        let port = params.get("port")?.to_string();
        let secret = params.get("secret")?.to_string();
        (secret, port, server)
    };
    let port: u16 = port_str.parse().ok()?;
    let secret_bytes = if query.len() >= 32
        && query.len() % 2 == 0
        && query.chars().all(|c| c.is_ascii_hexdigit())
    {
        (0..query.len())
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(&query[i..i + 2], 16).ok())
            .collect::<Vec<u8>>()
    } else {
        use base64::{
            Engine as _, engine::general_purpose::STANDARD_NO_PAD,
            engine::general_purpose::URL_SAFE_NO_PAD,
        };
        let padded = query.replace('-', "+").replace('_', "/");
        STANDARD_NO_PAD
            .decode(&padded)
            .or_else(|_| URL_SAFE_NO_PAD.decode(&query))
            .ok()?
    };
    let transport = match secret_bytes.first() {
        Some(&0xDD) => {
            let mut key = [0u8; 16];
            if let Some(slice) = secret_bytes.get(1..17) {
                key.copy_from_slice(slice);
            }
            TransportKind::PaddedIntermediate { secret: Some(key) }
        }
        Some(&0xEE) => {
            let mut key = [0u8; 16];
            if let Some(slice) = secret_bytes.get(1..17) {
                key.copy_from_slice(slice);
            }
            let domain = if secret_bytes.len() > 17 {
                String::from_utf8_lossy(&secret_bytes[17..]).into_owned()
            } else {
                host.clone()
            };
            TransportKind::FakeTls {
                secret: key,
                domain,
            }
        }
        _ => {
            let mut key = [0u8; 16];
            if let Some(slice) = secret_bytes.get(0..16) {
                key.copy_from_slice(slice);
            }
            TransportKind::Obfuscated {
                secret: if key == [0u8; 16] { None } else { Some(key) },
            }
        }
    };
    Some(MtProxyConfig {
        host,
        port,
        secret: secret_bytes,
        transport,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Client, Config, InvocationError};

    const SECRET: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn odd_length_hex_secret_is_rejected_without_panic() {
        let url = format!("tg://proxy?server=h&port=443&secret={}", "a".repeat(33));
        assert!(parse_proxy_link(&url).is_none());
    }

    #[test]
    fn valid_link_sets_the_proxy() {
        let url = format!("tg://proxy?server=1.2.3.4&port=443&secret={SECRET}");
        let cfg = Config::default().proxy_link(&url);
        assert!(cfg.mtproxy.is_some());
        assert!(cfg.invalid_proxy.is_none());
    }

    #[test]
    fn invalid_link_is_kept_instead_of_panicking() {
        let cfg = Config::default().proxy_link("https://t.me/proxy?server=only");
        assert!(cfg.mtproxy.is_none());
        assert!(cfg.invalid_proxy.is_some());
    }

    #[test]
    fn builder_keeps_an_invalid_link_for_connect() {
        let cfg = Client::builder()
            .api_id(1)
            .api_hash("hash")
            .proxy_link("bad")
            .build()
            .unwrap();
        assert!(cfg.invalid_proxy.is_some());
    }

    #[tokio::test]
    async fn connect_reports_an_invalid_link() {
        let cfg = Config {
            api_id: 1,
            api_hash: "hash".into(),
            ..Config::default().proxy_link("not a link")
        };
        match Client::connect(cfg).await {
            Err(InvocationError::Deserialize(msg)) => assert!(msg.contains("invalid MTProxy link")),
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("connect succeeded"),
        }
    }
}
