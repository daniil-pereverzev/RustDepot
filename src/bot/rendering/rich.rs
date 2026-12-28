//! Rich Message payload construction from the existing view text and keyboard.
//!
//! This is a payload adapter, not a second catalog/keyboard system: handlers
//! still use the same services, `Renderer` text and `Kb` inline keyboards.
//! Unsupported formatting or button actions return `None`, allowing
//! navigation to use the established classic representation instead.

use telers::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, InputMediaPhoto, InputRichBlock,
    InputRichBlockBlockQuotation, InputRichBlockButtons, InputRichBlockExpandableBlockQuotation,
    InputRichBlockParagraph, InputRichBlockPhoto, InputRichBlockPullQuotation, InputRichMessage,
    RichMessageButton, RichText, RichTextBold, RichTextCode, RichTextCustomEmoji, RichTextUrl,
};

use crate::bot::branding::PhotoSource;
use crate::bot::keyboards::custom_button_label;
use crate::bot::rendering::localization::{Footer, SPONSOR_FALLBACK};

const MAX_BUTTONS_PER_ROW: usize = 8;

/// Build a block-based rich message. The optional footer is appended after
/// all built-in button rows, as required by the main-menu layout.
pub fn build_message(
    text: &str,
    markup: Option<&InlineKeyboardMarkup>,
    photo: Option<&PhotoSource>,
    footer: Option<(&Footer, Option<&str>)>,
    icons_enabled: bool,
) -> Option<InputRichMessage> {
    let mut blocks = Vec::new();
    if let Some(photo) = photo {
        blocks.push(InputRichBlockPhoto::new(InputMediaPhoto::new(photo.input_file())).into());
    }
    blocks.extend(parse_text_blocks(text)?);

    if let Some(markup) = markup {
        for row in markup.inline_keyboard.iter() {
            for chunk in row.chunks(MAX_BUTTONS_PER_ROW) {
                let buttons: Option<Vec<RichMessageButton>> = chunk
                    .iter()
                    .map(|button| rich_button(button, icons_enabled))
                    .collect();
                let buttons = buttons?;
                if !buttons.is_empty() {
                    blocks.push(InputRichBlockButtons::new(buttons).into());
                }
            }
        }
    }

    if let Some((footer, sponsor_icon)) = footer {
        for line in footer_lines(footer, sponsor_icon.filter(|_| icons_enabled))? {
            blocks.push(InputRichBlockPullQuotation::new(line).into());
        }
    }
    if blocks.is_empty() {
        return None;
    }

    let mut message = InputRichMessage::new();
    message.blocks = Some(blocks.into_boxed_slice());
    // User content must not turn into unexpected entities. Explicit footer
    // RichTextUrl objects remain clickable independently of this flag.
    message.skip_entity_detection = Some(true);
    Some(message)
}

/// Validate the safe HTML subset accepted from localization administrators.
pub fn validate_formatting(html: &str) -> bool {
    parse_text_blocks(html).is_some()
}

/// Validate inline-only formatting used by footer labels and link names.
pub fn validate_inline(html: &str) -> bool {
    parse_inline(html).is_some()
}

/// Inline formatting for link labels: formatting is allowed, anchors are not,
/// because the renderer wraps the complete label in one outer link.
pub fn validate_inline_no_links(html: &str) -> bool {
    parse_inline_inner(html, false).is_some()
}

fn plain(text: impl Into<String>) -> RichText {
    RichText::Plain(text.into().into_boxed_str())
}

fn join_parts(mut parts: Vec<RichText>) -> RichText {
    match parts.len() {
        0 => plain(""),
        1 => parts.pop().expect("one part"),
        _ => RichText::Multiple(parts.into_boxed_slice()),
    }
}

fn decode_entities(input: &str) -> String {
    // Decode &amp; last so `&amp;lt;` becomes the literal `&lt;`, not `<`.
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn valid_entities(mut text: &str) -> bool {
    const ENTITIES: [&str; 5] = ["amp;", "lt;", "gt;", "quot;", "#39;"];
    while let Some(index) = text.find('&') {
        let after = &text[index + 1..];
        let Some(entity) = ENTITIES.iter().find(|entity| after.starts_with(**entity)) else {
            return false;
        };
        text = &after[entity.len()..];
    }
    true
}

fn push_plain(parts: &mut Vec<RichText>, text: &str) -> Option<()> {
    if !valid_entities(text) {
        return None;
    }
    if !text.is_empty() {
        parts.push(plain(decode_entities(text)));
    }
    Some(())
}

/// Parse the small HTML subset emitted by `rendering.rs`. Unknown tags return
/// `None` rather than silently dropping formatting.
fn parse_inline(input: &str) -> Option<RichText> {
    parse_inline_inner(input, true)
}

fn parse_inline_inner(input: &str, allow_links: bool) -> Option<RichText> {
    let mut parts = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        let Some(start) = rest.find('<') else {
            push_plain(&mut parts, rest)?;
            break;
        };
        push_plain(&mut parts, &rest[..start])?;
        let open_end = rest[start..].find('>')? + start;
        let tag = &rest[start + 1..open_end];
        if tag.starts_with('/') {
            return None;
        }
        let (name, href) = parse_open_tag(tag)?;
        if name == "a" && !allow_links {
            return None;
        }
        let closing = format!("</{name}>");
        let content_start = open_end + 1;
        let close_start = rest[content_start..].find(&closing)? + content_start;
        let inner = parse_inline_inner(
            &rest[content_start..close_start],
            allow_links && name != "a",
        )?;
        let formatted = match name {
            "b" => RichTextBold::new(inner).into(),
            "code" => RichTextCode::new(inner).into(),
            "a" => RichTextUrl::new(inner, href?).into(),
            _ => return None,
        };
        parts.push(formatted);
        rest = &rest[close_start + closing.len()..];
    }
    Some(join_parts(parts))
}

fn parse_open_tag(tag: &str) -> Option<(&str, Option<String>)> {
    match tag.trim() {
        "b" => Some(("b", None)),
        "code" => Some(("code", None)),
        _ => {
            let rest = tag.trim().strip_prefix("a ")?.trim();
            let url = rest
                .strip_prefix("href=\"")
                .and_then(|value| value.strip_suffix('"'))
                .or_else(|| {
                    rest.strip_prefix("href='")
                        .and_then(|value| value.strip_suffix('\''))
                })?;
            let url = decode_entities(url);
            if !valid_link(&url) {
                return None;
            }
            Some(("a", Some(url)))
        }
    }
}

fn push_paragraphs(blocks: &mut Vec<InputRichBlock>, text: &str) -> Option<()> {
    for segment in text.split("\n\n") {
        let segment = segment.trim_matches(['\r', '\n']);
        if segment.trim().is_empty() {
            continue;
        }
        blocks.push(InputRichBlockParagraph::new(parse_inline(segment)?).into());
    }
    Some(())
}

/// Convert paragraphs and normal/expandable blockquotes into rich blocks.
fn parse_text_blocks(html: &str) -> Option<Vec<InputRichBlock>> {
    let mut blocks = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<blockquote") {
        push_paragraphs(&mut blocks, &rest[..start])?;
        let open_end = rest[start..].find('>')? + start;
        let open_tag = &rest[start..=open_end];
        let closing = "</blockquote>";
        let content_start = open_end + 1;
        let close_start = rest[content_start..].find(closing)? + content_start;
        let inner = parse_text_blocks(&rest[content_start..close_start])?;
        if inner.is_empty() {
            return None;
        }
        let expandable = match open_tag {
            "<blockquote>" => false,
            "<blockquote expandable>" => true,
            _ => return None,
        };
        if expandable {
            blocks.push(InputRichBlockExpandableBlockQuotation::new(inner).into());
        } else {
            blocks.push(InputRichBlockBlockQuotation::new(inner).into());
        }
        rest = &rest[close_start + closing.len()..];
    }
    push_paragraphs(&mut blocks, rest)?;
    Some(blocks)
}

fn rich_button(button: &InlineKeyboardButton, icons_enabled: bool) -> Option<RichMessageButton> {
    // RichMessageButton has no callback_game/pay equivalents.
    if button.callback_game.is_some() || button.pay.is_some() {
        return None;
    }
    let actions = usize::from(button.url.is_some())
        + usize::from(button.callback_data.is_some())
        + usize::from(button.web_app.is_some())
        + usize::from(button.login_url.is_some())
        + usize::from(button.switch_inline_query.is_some())
        + usize::from(button.switch_inline_query_current_chat.is_some())
        + usize::from(button.switch_inline_query_chosen_chat.is_some())
        + usize::from(button.copy_text.is_some())
        + usize::from(button.disabled.is_some());
    if actions != 1 {
        return None;
    }

    let mut text_parts = Vec::new();
    let mut label = button.text.as_ref();
    if icons_enabled && let Some(icon) = button.icon_custom_emoji_id.as_deref() {
        let (fallback, plain_label) = custom_button_label(label);
        label = plain_label;
        text_parts.push(RichTextCustomEmoji::new(icon, fallback).into());
        text_parts.push(plain(" "));
    }
    text_parts.push(plain(label));

    let mut rich = RichMessageButton::new(join_parts(text_parts));
    rich.style = button.style.clone();
    rich.url = button.url.clone();
    rich.callback_data = button.callback_data.clone();
    rich.web_app = button.web_app.clone();
    rich.login_url = button.login_url.clone();
    rich.switch_inline_query = button.switch_inline_query.clone();
    rich.switch_inline_query_current_chat = button.switch_inline_query_current_chat.clone();
    rich.switch_inline_query_chosen_chat = button.switch_inline_query_chosen_chat.clone();
    rich.copy_text = button.copy_text.clone();
    rich.disabled = button.disabled.clone();
    Some(rich)
}

pub fn valid_link(url: &str) -> bool {
    crate::services::localization::valid_url(url)
}

fn linked(text: &str, url: &str) -> Option<RichText> {
    let formatted = parse_inline_inner(text, false)?;
    if valid_link(url) {
        Some(RichTextUrl::new(formatted, url).into())
    } else {
        Some(formatted)
    }
}

fn footer_lines(footer: &Footer, sponsor_icon: Option<&str>) -> Option<[RichText; 2]> {
    let [sponsor, developer] = &footer.lines;
    let bolt = sponsor_icon.map_or_else(
        || plain(SPONSOR_FALLBACK),
        |id| RichTextCustomEmoji::new(id, SPONSOR_FALLBACK).into(),
    );
    Some([
        join_parts(vec![
            bolt,
            plain(" "),
            parse_inline(&sponsor.label)?,
            plain(sponsor.separator),
            linked(&sponsor.name, &sponsor.url)?,
        ]),
        join_parts(vec![
            parse_inline(&developer.label)?,
            plain(developer.separator),
            linked(&developer.name, &developer.url)?,
        ]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::rendering::Renderer;
    use crate::localization::Locales;
    use telers::types::InlineKeyboardButton;

    fn locales() -> Locales {
        Locales::load_embedded().expect("embedded locales")
    }

    fn button(text: &str, callback: &str) -> InlineKeyboardButton {
        InlineKeyboardButton::new(text).callback_data(callback)
    }

    fn block_types(value: &serde_json::Value) -> Vec<&str> {
        value["blocks"]
            .as_array()
            .expect("blocks array")
            .iter()
            .map(|block| block["type"].as_str().expect("block type"))
            .collect()
    }

    #[test]
    fn main_menu_serializes_photo_two_column_buttons_and_real_footer() {
        let locales = locales();
        let first = button("ChatGPT", "rd.cat.1.0.0").icon_custom_emoji_id("101");
        let second = button("Claude", "rd.cat.2.0.0").icon_custom_emoji_id("202");
        let markup = InlineKeyboardMarkup::new(vec![
            vec![first, second],
            vec![button("Search", "rd.search")],
        ]);
        let photo = PhotoSource::FileId("banner-file".to_string());
        let message = build_message(
            "<b>RustDepot</b>\n\nWelcome &amp; friends",
            Some(&markup),
            Some(&photo),
            Renderer::new(&locales, "en")
                .footer_view()
                .as_ref()
                .map(|footer| (footer, Some("505"))),
            true,
        )
        .expect("supported main menu converts to rich blocks");
        let value = serde_json::to_value(&message).expect("rich JSON");

        assert_eq!(value["skip_entity_detection"], true);
        assert!(value.get("html").is_none());
        assert!(value.get("markdown").is_none());
        assert_eq!(
            block_types(&value),
            [
                "photo",
                "paragraph",
                "paragraph",
                "buttons",
                "buttons",
                "pullquote",
                "pullquote"
            ]
        );
        assert_eq!(value["blocks"][0]["photo"]["media"], "banner-file");
        let category_row = &value["blocks"][3]["buttons"];
        assert_eq!(category_row.as_array().map(Vec::len), Some(2));
        assert_eq!(category_row[0]["callback_data"], "rd.cat.1.0.0");
        assert_eq!(category_row[1]["callback_data"], "rd.cat.2.0.0");
        let icon_text = serde_json::to_string(&category_row[0]["text"]).expect("icon text");
        assert!(icon_text.contains("custom_emoji"));
        assert!(icon_text.contains("101"));
        assert!(icon_text.contains("ChatGPT"));

        let footer = &value["blocks"].as_array().unwrap()[5..];
        let footer_json = serde_json::to_string(footer).expect("footer JSON");
        for expected in [
            "Project sponsor",
            "Foxter",
            "https://foxter.net",
            "pereverzev",
            "https://t.me/Zil6n",
            "505",
            "custom_emoji",
        ] {
            assert!(
                footer_json.contains(expected),
                "missing {expected}: {footer_json}"
            );
        }
    }

    #[test]
    fn button_rows_are_chunked_at_eight_and_keep_callback_data() {
        let buttons: Vec<_> = (0..10)
            .map(|index| button(&format!("B{index}"), &format!("rd.cat.{index}")))
            .collect();
        let markup = InlineKeyboardMarkup::new(vec![buttons]);
        let message =
            build_message("Menu", Some(&markup), None, None, false).expect("rich message");
        let value = serde_json::to_value(message).expect("rich JSON");
        let rows: Vec<_> = value["blocks"]
            .as_array()
            .expect("blocks")
            .iter()
            .filter(|block| block["type"] == "buttons")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["buttons"].as_array().map(Vec::len), Some(8));
        assert_eq!(rows[1]["buttons"].as_array().map(Vec::len), Some(2));
        assert_eq!(rows[1]["buttons"][1]["callback_data"], "rd.cat.9");
    }

    #[test]
    fn footer_is_per_locale_overridable_and_can_be_disabled() {
        let locales = locales();
        for (locale, label) in [
            ("en", "Project sponsor"),
            ("ru", "Спонсор"),
            ("uk", "Спонсор"),
        ] {
            let message = build_message(
                "Menu",
                None,
                None,
                Renderer::new(&locales, locale)
                    .footer_view()
                    .as_ref()
                    .map(|footer| (footer, Some("505"))),
                false,
            )
            .expect("localized footer");
            let json = serde_json::to_string(&message).expect("footer JSON");
            assert!(json.contains(label), "{locale}: {json}");
            assert!(json.contains("https://foxter.net"));
        }

        locales.set_override("ru", "footer.hosting_name", "Локальный хостинг".into());
        let customized = build_message(
            "Menu",
            None,
            None,
            Renderer::new(&locales, "ru")
                .footer_view()
                .as_ref()
                .map(|footer| (footer, Some("505"))),
            false,
        )
        .expect("enabled customized footer");
        let customized_json = serde_json::to_string(&customized).unwrap();
        assert!(customized_json.contains("Локальный хостинг"));
        assert!(customized_json.contains("https://foxter.net"));

        locales.set_override("ru", "footer.enabled", "0".into());
        let disabled = build_message(
            "Menu",
            None,
            None,
            Renderer::new(&locales, "ru")
                .footer_view()
                .as_ref()
                .map(|footer| (footer, Some("505"))),
            false,
        )
        .expect("message without footer");
        assert_eq!(
            block_types(&serde_json::to_value(disabled).unwrap()),
            ["paragraph"]
        );
        let english = build_message(
            "Menu",
            None,
            None,
            Renderer::new(&locales, "en")
                .footer_view()
                .as_ref()
                .map(|footer| (footer, Some("505"))),
            false,
        )
        .expect("english footer remains enabled");
        let english_json = serde_json::to_string(&english).unwrap();
        assert!(english_json.contains("Foxter"));
        assert!(!english_json.contains("Локальный хостинг"));
    }

    #[test]
    fn formatting_is_whitelisted_and_raw_ampersand_falls_back() {
        assert!(validate_formatting(
            "<b>Bold</b> &amp; <a href=\"https://example.com\">link</a>"
        ));
        assert!(validate_inline("<code>code</code>"));
        assert!(!validate_formatting("Raw & ampersand"));
        assert!(!validate_formatting("<i>unsupported</i>"));
        assert!(!validate_formatting("<blockquotefoo>bad</blockquote>"));
        assert!(!validate_formatting(
            "<a href=\"javascript:alert(1)\">bad</a>"
        ));
        assert!(!validate_inline("<blockquote>not inline</blockquote>"));
        assert!(!validate_formatting("&nbsp;"));
        assert!(!validate_inline_no_links(
            "<a href=\"https://example.com\">nested</a>"
        ));
        assert!(!validate_formatting(
            "<a href=\"https://outer.example\"><a href=\"https://inner.example\">x</a></a>"
        ));
        assert!(!valid_link("https://example.com/\" onclick=\"x"));
        assert!(!valid_link("https://"));

        let locales = locales();
        assert!(build_message("Raw & ampersand", None, None, None, false).is_none());
        locales.set_override(
            "en",
            "footer.hosting_name",
            "<a href=\"https://inner.example\">Foxter</a>".into(),
        );
        assert!(
            build_message(
                "Menu",
                None,
                None,
                Renderer::new(&locales, "en")
                    .footer_view()
                    .as_ref()
                    .map(|footer| (footer, Some("505"))),
                false
            )
            .is_none(),
            "a link name containing an anchor must use the safe classic fallback"
        );
    }

    #[test]
    fn expandable_quotation_and_icon_fallback_are_serialized() {
        let quotation = build_message(
            "<blockquote expandable>Details</blockquote>",
            None,
            None,
            None,
            false,
        )
        .expect("quotation");
        let value = serde_json::to_value(quotation).unwrap();
        assert_eq!(block_types(&value), ["expandable_blockquote"]);
        assert_eq!(value["blocks"][0]["blocks"][0]["type"], "paragraph");

        let markup = InlineKeyboardMarkup::new(vec![vec![
            button("Category", "rd.cat.1").icon_custom_emoji_id("303"),
        ]]);
        let plain =
            build_message("Menu", Some(&markup), None, None, false).expect("plain icon fallback");
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("custom_emoji"));
        assert!(!json.contains("303"));
        assert!(json.contains("Category"));
    }
}
