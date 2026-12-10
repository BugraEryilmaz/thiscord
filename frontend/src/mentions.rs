//! Mention highlighting and caret-aware completion. Browser selections use UTF-16.
use thiscord_shared::chat::MAX_MENTION_QUERY_CHARS;

#[derive(Debug, PartialEq, Eq)]
pub enum Span<'a> {
    Text(&'a str),
    Mention(&'a str),
}

/// Presentation only: account resolution and notifications remain server-owned.
/// Match the server's whitespace-delimited, ASCII @username syntax.
pub fn spans(text: &str) -> Vec<Span<'_>> {
    let mut spans = Vec::new();
    let mut cursor = 0;
    let mut boundary = true;
    for (start, ch) in text.char_indices() {
        if ch == '@' && boundary {
            let name_len = text[start + 1..]
                .bytes()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == b'_')
                .count();
            if name_len > 0 {
                if cursor < start {
                    spans.push(Span::Text(&text[cursor..start]));
                }
                cursor = start + 1 + name_len;
                spans.push(Span::Mention(&text[start..cursor]));
            }
        }
        boundary = ch.is_whitespace();
    }
    if cursor < text.len() {
        spans.push(Span::Text(&text[cursor..]));
    }
    spans
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

fn byte_offset(text: &str, utf16: u32) -> Option<usize> {
    let mut position = 0;
    for (byte, ch) in text.char_indices() {
        if position == utf16 {
            return Some(byte);
        }
        position += ch.len_utf16() as u32;
    }
    (position == utf16).then_some(text.len())
}

pub fn query(text: &str, start: u32, end: u32) -> Option<Query> {
    if start != end {
        return None;
    }
    let caret = byte_offset(text, start)?;
    let at = text[..caret].rfind('@')?;
    // Match the server's whitespace-delimited @username syntax, not emails/URLs.
    if at > 0 && !text[..at].chars().next_back()?.is_whitespace() {
        return None;
    }
    let search = &text[at + 1..caret];
    if search.chars().count() > MAX_MENTION_QUERY_CHARS
        || search.chars().any(char::is_control)
        || search.starts_with(char::is_whitespace)
    {
        return None;
    }
    // Replace the remainder of the current word when completing in its middle.
    let suffix = text[caret..]
        .chars()
        .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
        .map(char::len_utf8)
        .sum::<usize>();
    Some(Query {
        start: at,
        end: caret + suffix,
        text: search.to_owned(),
    })
}

pub fn insert(text: &str, query: &Query, username: &str) -> Option<(String, u32)> {
    let before = text.get(..query.start)?;
    let after = text.get(query.end..)?;
    let prefix = format!("{before}@{username}");
    let space = if after.is_empty() { " " } else { "" };
    let result = format!("{prefix}{space}{after}");
    let caret =
        (prefix.encode_utf16().count() + space.len() + usize::from(after.starts_with(' '))) as u32;
    Some((result, caret))
}

/// Replaces the UTF-16 selection `start..end` (as reported by a textarea) with
/// `insert`, returning the new text and caret. Invalid offsets append at the end.
pub fn splice(text: &str, start: u32, end: u32, insert: &str) -> Option<(String, u32)> {
    let (start, end) = (start.min(end), start.max(end));
    let (a, b) = match (byte_offset(text, start), byte_offset(text, end)) {
        (Some(a), Some(b)) => (a, b),
        _ => (text.len(), text.len()),
    };
    let result = format!("{}{insert}{}", &text[..a], &text[b..]);
    Some((
        result,
        (text[..a].encode_utf16().count() + insert.encode_utf16().count()) as u32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use thiscord_shared::chat::MAX_MESSAGE_CHARS;
    #[test]
    fn highlighting_preserves_text_and_separates_tag_punctuation() {
        let text = "🎮 @jukebox /status\nHi @User_12, thanks!\u{2003}@other.";
        let parts = spans(text);
        assert_eq!(
            parts
                .iter()
                .map(|span| match span {
                    Span::Text(text) | Span::Mention(text) => *text,
                })
                .collect::<String>(),
            text
        );
        assert_eq!(
            parts
                .iter()
                .filter_map(|span| match span {
                    Span::Mention(text) => Some(*text),
                    Span::Text(_) => None,
                })
                .collect::<Vec<_>>(),
            ["@jukebox", "@User_12", "@other"]
        );
        assert_eq!(spans("@jukebox"), [Span::Mention("@jukebox")]);
    }

    #[test]
    fn highlighting_does_not_treat_emails_urls_or_bare_at_signs_as_tags() {
        for text in [
            "hello@example.com",
            "https://example.com/@jukebox",
            "word@jukebox",
            "@@jukebox",
            "@ /status",
            "@",
            "",
        ] {
            assert!(
                spans(text).iter().all(|span| matches!(span, Span::Text(_))),
                "{text}"
            );
        }
    }

    #[test]
    fn searches_profile_names_with_spaces_unicode_and_handles() {
        for text in ["@", "Hi @Ada Lov", "🎮 @Büğra", "@user_12", "line\n@name"] {
            let caret = text.encode_utf16().count() as u32;
            assert!(query(text, caret, caret).is_some(), "{text}");
        }
        for text in ["a@b", "https://a/@b", "@a\nb", "@ name"] {
            let caret = text.encode_utf16().count() as u32;
            assert!(query(text, caret, caret).is_none(), "{text}");
        }
        assert!(query("@abc", 1, 3).is_none());
        assert!(query("🎮 @a", 1, 1).is_none());
        let long = format!("@{}", "a".repeat(65));
        assert!(query(&long, 66, 66).is_none());
    }
    #[test]
    fn splice_uses_utf16_selection_and_respects_length() {
        let text = "🎮 hi";
        let caret = "🎮 ".encode_utf16().count() as u32;
        assert_eq!(
            splice(text, caret, caret, "😀"),
            Some(("🎮 😀hi".into(), caret + 2))
        );
        assert_eq!(
            splice(text, caret + 2, caret, "x"),
            Some(("🎮 x".into(), caret + 1))
        );
        // Offsets inside a surrogate pair or past the end append instead.
        assert_eq!(splice(text, 1, 1, "!"), Some(("🎮 hi!".into(), 6)));
        assert_eq!(splice(text, 99, 99, "!"), Some(("🎮 hi!".into(), 6)));
        // Going over the limit is shown by the composer, never silently refused.
        let (long, _) = splice(&"a".repeat(MAX_MESSAGE_CHARS), 0, 0, "b").unwrap();
        assert_eq!(long.chars().count(), MAX_MESSAGE_CHARS + 1);
    }
    #[test]
    fn insertion_preserves_surroundings_and_utf16_caret() {
        let text = "🎮 @Ada Lov, hello @other";
        let caret = "🎮 @Ada Lov".encode_utf16().count() as u32;
        let q = query(text, caret, caret).unwrap();
        let (result, caret) = insert(text, &q, "ada_2").unwrap();
        assert_eq!(result, "🎮 @ada_2, hello @other");
        assert_eq!(caret, "🎮 @ada_2".encode_utf16().count() as u32);
        let q = query("Hi @albert next", 6, 6).unwrap();
        assert_eq!(
            insert("Hi @albert next", &q, "alice").unwrap(),
            ("Hi @alice next".into(), 10)
        );
    }
    #[test]
    fn insertion_may_pass_message_limit() {
        let text = format!("{} @a", "x".repeat(3997));
        let q = query(&text, 4000, 4000).unwrap();
        let (result, _) = insert(&text, &q, "long_name").unwrap();
        assert!(result.chars().count() > MAX_MESSAGE_CHARS);
    }
}
