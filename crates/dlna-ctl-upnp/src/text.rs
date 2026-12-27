//! Text from the network that a person will read.

use std::fmt;

/// Text that is safe to print on a terminal.
///
/// A title can contain an escape sequence that moves the cursor or changes the
/// screen, or a character that reverses the text around it. This type removes
/// them. Use it for each name, title and message, after the XML references are
/// resolved. Never use it for an ID or a URL, because those must not change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct DisplayText(String);

impl DisplayText {
    pub fn new(untrusted: &str) -> Self {
        Self(untrusted.chars().filter_map(clean).collect())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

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

    fn cleaned(text: &str) -> String {
        DisplayText::new(text).to_string()
    }

    #[test]
    fn ordinary_text_does_not_change() {
        for text in [
            "Danger Mouse & Black Thought",
            "Sigur Rós – ágætis byrjun",
            "音楽 🎵",
            "<b>\"quoted\"</b>",
            "  spaces  ",
            // Right-to-left text needs no control characters.
            "שלום \u{200f}(1)",
            "",
        ] {
            assert_eq!(cleaned(text), text);
        }
    }

    #[test]
    fn escape_sequences_lose_their_control_characters() {
        assert_eq!(cleaned("a\u{1b}[2Jb"), "a[2Jb");
        assert_eq!(cleaned("a\u{9b}2Jb"), "a2Jb");
        assert_eq!(cleaned("a\u{1b}]0;title\u{7}b"), "a]0;titleb");
    }

    #[test]
    fn every_control_character_is_gone() {
        let controls: String = ('\0'..='\u{9f}').filter(|c| c.is_control()).collect();
        assert_eq!(controls.chars().count(), 65);
        assert_eq!(cleaned(&controls), "   ");
    }

    #[test]
    fn a_line_break_becomes_a_space() {
        assert_eq!(cleaned("a\nb\tc\u{2028}d"), "a b c d");
    }

    #[test]
    fn direction_overrides_are_removed() {
        let all = "\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}";
        assert_eq!(cleaned(&format!("a{all}b")), "ab");
    }
}
