use crate::*;
use tl::enums::{Document, InputMedia, MessageMedia, Photo};

fn input_document(d: &Document) -> Option<tl::enums::InputDocument> {
    let Document::Document(d) = d else {
        return None;
    };
    Some(tl::enums::InputDocument::InputDocument(
        tl::types::InputDocument {
            id: d.id,
            access_hash: d.access_hash,
            file_reference: d.file_reference.clone(),
        },
    ))
}

fn cover_of(original: &InputMedia) -> Option<tl::enums::InputPhoto> {
    match original {
        InputMedia::UploadedDocument(m) => m.video_cover.clone(),
        InputMedia::DocumentExternal(m) => m.video_cover.clone(),
        _ => None,
    }
}

fn input_photo(p: Photo) -> Option<tl::enums::InputPhoto> {
    let Photo::Photo(p) = p else {
        return None;
    };
    Some(tl::enums::InputPhoto::InputPhoto(tl::types::InputPhoto {
        id: p.id,
        access_hash: p.access_hash,
        file_reference: p.file_reference,
    }))
}

fn ttl_of(original: &InputMedia) -> Option<i32> {
    match original {
        InputMedia::UploadedPhoto(m) => m.ttl_seconds,
        InputMedia::PhotoExternal(m) => m.ttl_seconds,
        InputMedia::UploadedDocument(m) => m.ttl_seconds,
        InputMedia::DocumentExternal(m) => m.ttl_seconds,
        _ => None,
    }
}

pub(crate) fn stored_media(original: &InputMedia, uploaded: MessageMedia) -> Option<InputMedia> {
    match uploaded {
        MessageMedia::Photo(m) => {
            let Photo::Photo(photo) = m.photo? else {
                return None;
            };
            Some(InputMedia::Photo(tl::types::InputMediaPhoto {
                spoiler: m.spoiler,
                live_photo: m.live_photo,
                id: tl::enums::InputPhoto::InputPhoto(tl::types::InputPhoto {
                    id: photo.id,
                    access_hash: photo.access_hash,
                    file_reference: photo.file_reference,
                }),
                ttl_seconds: ttl_of(original),
                video: m.video.as_ref().and_then(input_document),
            }))
        }
        MessageMedia::Document(m) => Some(InputMedia::Document(tl::types::InputMediaDocument {
            spoiler: m.spoiler,
            id: input_document(&m.document?)?,
            video_cover: cover_of(original).or_else(|| m.video_cover.and_then(input_photo)),
            video_timestamp: m.video_timestamp,
            ttl_seconds: ttl_of(original),
            query: None,
        })),
        _ => None,
    }
}

impl Client {
    pub(crate) async fn store_album_media(
        &self,
        peer: &tl::enums::InputPeer,
        media: InputMedia,
    ) -> Result<InputMedia, InvocationError> {
        if matches!(media, InputMedia::Photo(_) | InputMedia::Document(_)) {
            return Ok(media);
        }
        let uploaded = self
            .invoke(&tl::functions::messages::UploadMedia {
                business_connection_id: None,
                peer: peer.clone(),
                media: media.clone(),
            })
            .await?;
        stored_media(&media, uploaded).ok_or_else(|| {
            InvocationError::Deserialize(
                "messages.uploadMedia returned no photo or document".into(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(id: i64) -> Document {
        Document::Document(tl::types::Document {
            id,
            access_hash: 11,
            file_reference: vec![1, 2],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 10,
            thumbs: None,
            video_thumbs: None,
            dc_id: 2,
            attributes: Vec::new(),
        })
    }

    fn photo(id: i64) -> Photo {
        Photo::Photo(tl::types::Photo {
            has_stickers: false,
            id,
            access_hash: 22,
            file_reference: vec![3],
            date: 0,
            sizes: Vec::new(),
            video_sizes: None,
            dc_id: 2,
        })
    }

    fn external_photo() -> InputMedia {
        InputMedia::PhotoExternal(tl::types::InputMediaPhotoExternal {
            spoiler: false,
            url: "https://example.com/a.jpg".into(),
            ttl_seconds: Some(7),
        })
    }

    #[test]
    fn photo_becomes_a_stored_photo_and_keeps_the_ttl() {
        let uploaded = MessageMedia::Photo(tl::types::MessageMediaPhoto {
            spoiler: true,
            live_photo: false,
            photo: Some(photo(5)),
            ttl_seconds: None,
            video: None,
        });
        match stored_media(&external_photo(), uploaded) {
            Some(InputMedia::Photo(p)) => {
                assert!(p.spoiler);
                assert_eq!(p.ttl_seconds, Some(7));
                let tl::enums::InputPhoto::InputPhoto(id) = p.id else {
                    panic!("empty input photo");
                };
                assert_eq!((id.id, id.access_hash, id.file_reference), (5, 22, vec![3]));
            }
            other => panic!("unexpected media: {other:?}"),
        }
    }

    #[test]
    fn document_becomes_a_stored_document() {
        let uploaded = MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: true,
            round: false,
            voice: false,
            document: Some(document(9)),
            alt_documents: None,
            video_cover: None,
            video_timestamp: Some(3),
            ttl_seconds: None,
        });
        match stored_media(&external_photo(), uploaded) {
            Some(InputMedia::Document(d)) => {
                assert_eq!(d.video_timestamp, Some(3));
                let tl::enums::InputDocument::InputDocument(id) = d.id else {
                    panic!("empty input document");
                };
                assert_eq!((id.id, id.access_hash), (9, 11));
            }
            other => panic!("unexpected media: {other:?}"),
        }
    }

    #[test]
    fn document_keeps_the_video_cover() {
        let original = InputMedia::DocumentExternal(tl::types::InputMediaDocumentExternal {
            spoiler: false,
            url: "https://example.com/a.mp4".into(),
            ttl_seconds: None,
            video_cover: input_photo(photo(5)),
            video_timestamp: None,
        });
        let uploaded = MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: true,
            round: false,
            voice: false,
            document: Some(document(9)),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        match stored_media(&original, uploaded) {
            Some(InputMedia::Document(d)) => assert_eq!(d.video_cover, input_photo(photo(5))),
            other => panic!("unexpected media: {other:?}"),
        }
    }

    #[test]
    fn media_without_a_file_is_rejected() {
        let uploaded = MessageMedia::Photo(tl::types::MessageMediaPhoto {
            spoiler: false,
            live_photo: false,
            photo: None,
            ttl_seconds: None,
            video: None,
        });
        assert!(stored_media(&external_photo(), uploaded).is_none());
    }
}
