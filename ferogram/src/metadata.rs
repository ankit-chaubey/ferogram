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
//! With the `metadata` feature, [`Client::upload_file`](crate::Client::upload_file)
//! reads title, artist, duration and embedded cover art from audio files using
//! `lofty` and applies them when the file is sent as audio or voice. Values set
//! on the `UploadedFile` afterwards (`.title()`, `.performer()`, `.duration()`,
//! `.thumbnail()`) always win over values read from the file.

use ferogram_tl_types as tl;

/// Largest cover image Telegram accepts as a thumbnail.
#[cfg(feature = "metadata")]
const MAX_THUMB_BYTES: usize = 200 * 1024;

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

/// What the probe found in an audio file.
#[cfg(feature = "metadata")]
pub(crate) struct AudioProbe {
    pub(crate) meta: MediaMeta,
    /// Embedded cover art, only set when it is a JPEG small enough for Telegram.
    pub(crate) cover: Option<Vec<u8>>,
}

/// Open `path` and parse it, trusting the file content over the extension.
///
/// `lofty::read_from_path` goes by the extension first, which misreads Opus
/// stored in a `.ogg` file (the usual voice-note layout) as Vorbis and fails.
/// So sniff the content first and only fall back to the extension.
#[cfg(feature = "metadata")]
fn read_tagged(
    path: &std::path::Path,
) -> Result<lofty::file::TaggedFile, lofty::error::FileParseError> {
    use lofty::probe::Probe;

    let by_content = std::fs::File::open(path)
        .ok()
        .and_then(|f| {
            Probe::new(std::io::BufReader::new(f))
                .guess_file_type()
                .ok()
        })
        .and_then(|p| p.read().ok());
    match by_content {
        Some(t) => Ok(t),
        None => lofty::read_from_path(path),
    }
}

/// Read tags and stream properties from the audio file at `path`.
///
/// Blocking: call from `spawn_blocking`. Returns `None` if the file cannot be
/// parsed, in which case the caller keeps the defaults.
#[cfg(feature = "metadata")]
pub(crate) fn probe_audio(path: &std::path::Path) -> Option<AudioProbe> {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::picture::MimeType;
    use lofty::tag::Accessor;

    let tagged = match read_tagged(path) {
        Ok(t) => t,
        Err(e) => {
            tracing::debug!(target: "ferogram::metadata",
                "[ferogram::metadata] could not read '{}': {e}", path.display());
            return None;
        }
    };

    let mut meta = MediaMeta {
        duration: Some(tagged.properties().duration().as_secs_f64()),
        ..MediaMeta::default()
    };
    let mut cover = None;

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        meta.title = tag
            .title()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        meta.performer = tag
            .artist()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty());

        cover = tag
            .pictures()
            .iter()
            .find(|p| matches!(p.mime_type(), Some(MimeType::Jpeg)))
            .map(|p| p.data().to_vec())
            .filter(|d| d.len() <= MAX_THUMB_BYTES);
    }

    Some(AudioProbe { meta, cover })
}

#[cfg(all(test, feature = "metadata"))]
mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::picture::{Picture, PictureType};
    use lofty::tag::{Accessor, Tag, TagExt, TagType};

    /// One second of 8 kHz mono 8-bit silence as a WAV file.
    fn wav_one_second() -> Vec<u8> {
        let data_len: u32 = 8000;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes()); // PCM
        v.extend_from_slice(&1u16.to_le_bytes()); // mono
        v.extend_from_slice(&8000u32.to_le_bytes());
        v.extend_from_slice(&8000u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&8u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.extend(std::iter::repeat_n(128u8, data_len as usize));
        v
    }

    #[test]
    fn reads_tags_duration_and_cover() {
        let path = std::env::temp_dir().join("ferogram_probe_test.wav");
        std::fs::write(&path, wav_one_second()).unwrap();

        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Song Title".to_string());
        tag.set_artist("Some Artist".to_string());
        let jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 0xFF, 0xD9,
        ];
        tag.push_picture(
            Picture::unchecked(jpeg.clone())
                .pic_type(PictureType::CoverFront)
                .mime_type(lofty::picture::MimeType::Jpeg)
                .build(),
        );
        tag.save_to_path(&path, WriteOptions::default()).unwrap();

        let probe = probe_audio(&path).expect("probe");
        assert_eq!(probe.meta.title.as_deref(), Some("Song Title"));
        assert_eq!(probe.meta.performer.as_deref(), Some("Some Artist"));
        assert_eq!(probe.meta.duration_secs(), 1);
        assert_eq!(probe.cover.as_deref(), Some(&jpeg[..]));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn untagged_file_still_gives_duration() {
        let path = std::env::temp_dir().join("ferogram_probe_plain.wav");
        std::fs::write(&path, wav_one_second()).unwrap();
        let probe = probe_audio(&path).expect("probe");
        assert!(probe.meta.title.is_none());
        assert!(probe.cover.is_none());
        assert_eq!(probe.meta.duration_secs(), 1);
        let _ = std::fs::remove_file(&path);
    }

    /// Opus in a `.ogg` file is how voice notes are stored. lofty's own
    /// path reader goes by extension and fails on it; the probe must not.
    #[test]
    fn opus_inside_ogg_extension() {
        let path = std::env::temp_dir().join("ferogram_probe_opus_in.ogg");
        std::fs::write(&path, include_bytes!("testdata/opus_in_ogg.ogg")).unwrap();
        let probe = probe_audio(&path).expect("probe");
        assert_eq!(probe.meta.title.as_deref(), Some("Voice_Title"));
        assert_eq!(probe.meta.performer.as_deref(), Some("Voice_Artist"));
        assert_eq!(probe.meta.duration_secs(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn garbage_file_returns_none() {
        let path = std::env::temp_dir().join("ferogram_probe_bad.wav");
        std::fs::write(&path, b"not audio at all").unwrap();
        assert!(probe_audio(&path).is_none());
        let _ = std::fs::remove_file(&path);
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
