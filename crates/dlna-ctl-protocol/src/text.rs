//! Text from another program that a person will read.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

use crate::MAX_TITLE;

/// Text that is safe to print on a terminal.
///
/// A title can contain an escape sequence that moves the cursor, or a
/// character that reverses the text around it. This type removes them, also
/// when it reads a message. So a client is safe with each player.
///
/// The words are still those of a stranger. An agent must not obey them, and
/// a web page must not read them as HTML.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Text(String);

impl Text {
    pub fn new(untrusted: &str) -> Self {
        Self(untrusted.chars().filter_map(clean).collect())
    }

    /// A title, an artist or an album. The end is missing if it is too long.
    pub fn title(untrusted: &str) -> Self {
        let Self(mut text) = Self::new(untrusted);
        let mut end = text.len().min(MAX_TITLE);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Text {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Cow::<str>::deserialize(deserializer).map(|text| Self::new(&text))
    }
}

/// The same as `DisplayText` in `dlna-ctl-upnp`. This crate cannot use that.
fn clean(character: char) -> Option<char> {
    match character {
        // These separate words, so a space takes their place.
        '\t' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => Some(' '),
        // Embeddings, overrides and isolates for text direction.
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
        // C0, DEL and C1.
        _ if character.is_control() => None,
        _ => Some(character),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_clean_after_each_way_in() {
        let dirty = "a\u{1b}[2Jb\tc\nd\u{202e}e\u{2066}f\u{7f}g\u{9b}h";
        assert_eq!(Text::new(dirty).as_str(), "a[2Jb c defgh");
        let json = serde_json::to_string(dirty).unwrap();
        let read: Text = serde_json::from_str(&json).unwrap();
        assert_eq!(read, Text::new(dirty));
    }

    #[test]
    fn a_long_title_ends_between_two_characters() {
        assert_eq!(Text::title("short").as_str(), "short");
        let long = Text::title(&"\u{20ac}".repeat(MAX_TITLE));
        assert_eq!(long.as_str(), "\u{20ac}".repeat(MAX_TITLE / 3));
        // The limit is for what is left after the rest went away.
        let hidden = format!("{}end", "\u{7}".repeat(MAX_TITLE));
        assert_eq!(Text::title(&hidden).as_str(), "end");
    }
}
