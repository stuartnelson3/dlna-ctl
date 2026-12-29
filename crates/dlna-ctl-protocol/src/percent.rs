//! An ID as one word that a shell and a file with tabs keep as it is.

use std::fmt::Write;

/// Writes `%XX` for each byte that is not a letter, a digit, `.`, `_` or `-`.
///
/// The IDs of a real server contain `$`, and a shell would replace that and
/// the text after it. In a message, an ID needs none of this.
pub fn write_id(id: &str) -> String {
    let mut text = String::new();
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) {
            text.push(char::from(byte));
        } else {
            // Writing to a `String` does not fail.
            let _ = write!(text, "%{byte:02X}");
        }
    }
    text
}

/// Any other character stands for itself. `None` if a code is not valid, or if
/// nothing is left.
pub fn read_id(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let (code, rest) = part.split_at_checked(2)?;
        // `from_str_radix` alone would also accept a plus sign.
        let is_code = code.bytes().all(|byte| byte.is_ascii_hexdigit());
        let byte = u8::from_str_radix(code, 16).ok().filter(|_| is_code)?;
        bytes.push(byte);
        bytes.extend_from_slice(rest.as_bytes());
    }
    String::from_utf8(bytes).ok().filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_shell_changes_nothing() {
        assert_eq!(write_id("albums$1 a\tb%é"), "albums%241%20a%09b%25%C3%A9");
        assert_eq!(read_id("albums$1"), Some("albums$1".to_string()));
        for wrong in ["", "%", "%2", "%+1", "%2G", "%FF"] {
            assert_eq!(read_id(wrong), None, "{wrong:?}");
        }
    }

    proptest! {
        #[test]
        fn every_id_survives(id in ".{1,40}") {
            prop_assert_eq!(read_id(&write_id(&id)), Some(id));
        }
    }
}
