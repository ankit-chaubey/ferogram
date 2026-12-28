use crate::{generate_html, generate_markdown_v2, parse_html, parse_markdown};
use ferogram_tl_types as tl;
use tl::enums::MessageEntity as ME;

fn bold(offset: i32, length: i32) -> ME {
    ME::Bold(tl::types::MessageEntityBold { offset, length })
}

fn italic(offset: i32, length: i32) -> ME {
    ME::Italic(tl::types::MessageEntityItalic { offset, length })
}

#[test]
fn html_adjacent_entities_do_not_interleave() {
    let html = generate_html("abcd", &[bold(0, 2), italic(2, 2)]);
    assert_eq!(html, "<b>ab</b><i>cd</i>");
}

#[test]
fn html_same_span_entities_nest() {
    let html = generate_html("abcd", &[bold(0, 4), italic(0, 4)]);
    assert_eq!(html, "<b><i>abcd</i></b>");
}

#[test]
fn html_nesting_ignores_entity_order() {
    let html = generate_html("abcd", &[italic(0, 2), bold(0, 4)]);
    assert_eq!(html, "<b><i>ab</i>cd</b>");
}

#[test]
fn html_empty_entity_is_skipped() {
    assert_eq!(generate_html("ab", &[bold(1, 0)]), "ab");
}

#[test]
fn html_pre_language_is_escaped() {
    let pre = ME::Pre(tl::types::MessageEntityPre {
        offset: 0,
        length: 1,
        language: "a\"b".into(),
    });
    assert_eq!(
        generate_html("x", &[pre]),
        "<pre><code class=\"language-a&quot;b\">x</code></pre>"
    );
}

#[test]
fn markdown_adjacent_entities_do_not_interleave() {
    let md = generate_markdown_v2("abcd", &[bold(0, 2), italic(2, 2)]);
    assert_eq!(md, "*ab*_cd_");
}

#[test]
fn markdown_same_span_entities_nest() {
    let md = generate_markdown_v2("abcd", &[bold(0, 4), italic(0, 4)]);
    assert_eq!(md, "*_abcd_*");
}

#[test]
fn markdown_link_url_with_parenthesis_round_trips() {
    let url = "https://example.com/a(b)\\c";
    let ent = ME::TextUrl(tl::types::MessageEntityTextUrl {
        offset: 0,
        length: 4,
        url: url.into(),
    });
    let md = generate_markdown_v2("link", &[ent]);
    let (text, ents) = parse_markdown(&md);
    assert_eq!(text, "link");
    match &ents[..] {
        [ME::TextUrl(e)] => assert_eq!(e.url, url),
        other => panic!("unexpected entities: {other:?}"),
    }
}

#[test]
fn html_stray_angle_bracket_keeps_text() {
    let (text, ents) = parse_html("1 < 2 <b>x</b>");
    assert_eq!(text, "1 < 2 x");
    match &ents[..] {
        [ME::Bold(e)] => assert_eq!((e.offset, e.length), (6, 1)),
        other => panic!("unexpected entities: {other:?}"),
    }
}

#[test]
fn html_comment_is_dropped() {
    assert_eq!(parse_html("a<!-- x > <b> -->b").0, "ab");
}

#[cfg(not(feature = "html5ever"))]
#[test]
fn html_unterminated_comment_is_kept() {
    assert_eq!(parse_html("a <!-- open").0, "a <!-- open");
}

#[cfg(not(feature = "html5ever"))]
#[test]
fn html_unterminated_angle_bracket_keeps_rest() {
    let (text, ents) = parse_html("a <b and more");
    assert_eq!(text, "a <b and more");
    assert!(ents.is_empty());
}
