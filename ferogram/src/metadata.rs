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

//! Attributes attached to an [`UploadedFile`](crate::media::UploadedFile).
//!
//! Values set on the `UploadedFile` (`.title()`, `.performer()`, `.duration()`,
//! `.dimensions()`, `.thumbnail()`) are used for the document attributes when
//! it is sent through `as_auto_media`. Anything unset keeps the built-in default.

use ferogram_tl_types as tl;

/// Attributes used for the Telegram document when a file is sent as audio,
/// voice or video. Unset fields keep ferogram's built-in defaults.
#[derive(Debug, Clone, Default)]
pub struct MediaMeta {
    /// Audio title. Falls back to the file name without extension.
    pub title: Option<String>,
    /// Audio performer (artist).
    pub performer: Option<String>,
    /// Duration in seconds.
    pub duration: Option<f64>,
    /// Video width in pixels.
    pub width: Option<i32>,
    /// Video height in pixels.
    pub height: Option<i32>,
    /// Uploaded thumbnail, attached to the document when sent.
    pub(crate) thumb: Option<tl::enums::InputFile>,
}

impl MediaMeta {
    /// Duration rounded to whole seconds, as Telegram's audio attribute expects.
    pub(crate) fn duration_secs(&self) -> i32 {
        self.duration
            .map(|d| d.round().clamp(0.0, i32::MAX as f64) as i32)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod attr_tests {
    use crate::media::UploadedFile;
    use ferogram_tl_types as tl;

    fn file(name: &str, mime: &str) -> UploadedFile {
        let inner = tl::enums::InputFile::InputFile(tl::types::InputFile {
            id: 1,
            parts: 1,
            name: name.to_string(),
            md5_checksum: String::new(),
        });
        UploadedFile::new(inner, mime.to_string(), name.to_string())
    }

    fn audio_attr(m: &tl::enums::InputMedia) -> tl::types::DocumentAttributeAudio {
        let tl::enums::InputMedia::UploadedDocument(d) = m else {
            panic!("not a document")
        };
        d.attributes
            .iter()
            .find_map(|a| match a {
                tl::enums::DocumentAttribute::Audio(a) => Some(a.clone()),
                _ => None,
            })
            .expect("audio attribute")
    }

    #[test]
    fn audio_defaults_unchanged() {
        let a = audio_attr(&file("song.mp3", "audio/mpeg").as_auto_media());
        assert_eq!(a.title.as_deref(), Some("song"));
        assert_eq!(a.performer, None);
        assert_eq!(a.duration, 0);
        assert!(!a.voice);
    }

    #[test]
    fn audio_uses_setters() {
        let f = file("song.mp3", "audio/mpeg")
            .title("T")
            .performer("P")
            .duration(212.6);
        let a = audio_attr(&f.as_auto_media());
        assert_eq!(a.title.as_deref(), Some("T"));
        assert_eq!(a.performer.as_deref(), Some("P"));
        assert_eq!(a.duration, 213);
    }

    #[test]
    fn voice_gets_duration_but_no_tags() {
        let f = file("v.ogg", "audio/ogg").title("ignored").duration(7.0);
        let a = audio_attr(&f.as_auto_media());
        assert!(a.voice);
        assert_eq!(a.title, None);
        assert_eq!(a.duration, 7);
    }

    #[test]
    fn thumbnail_is_attached() {
        let thumb = file("t.jpg", "image/jpeg");
        let f = file("song.mp3", "audio/mpeg").thumbnail(&thumb);
        let tl::enums::InputMedia::UploadedDocument(d) = f.as_auto_media() else {
            panic!()
        };
        assert!(d.thumb.is_some());
    }
}
