//! From a message to a line, and back.

use std::io;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{PROTOCOL, Text};

/// The message with a line break at its end. JSON writes a line break inside a
/// text as `\n`, so there is no other one.
pub fn encode(message: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}

/// Reads a line. A line break at its end does not matter.
///
/// The error says where the line is wrong, and does not repeat its content.
pub fn decode<T: DeserializeOwned>(line: &[u8]) -> io::Result<T> {
    serde_json::from_slice(line).map_err(|error| {
        let place = error.column();
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the message is not valid at byte {place}"),
        )
    })
}

/// Why the first line of the other side is no use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloError {
    /// It speaks another protocol. The version is for the user.
    OtherProtocol { protocol: u32, version: Text },
    /// It is not a hello.
    NotValid,
}

/// Reads the first line of the other side: a [`ToPlayer`] or a [`ToClient`].
///
/// The rest of a hello can look different in another protocol. So the number
/// comes first, and then everything else.
///
/// [`ToPlayer`]: crate::ToPlayer
/// [`ToClient`]: crate::ToClient
pub fn read_hello<T: DeserializeOwned>(line: &[u8]) -> Result<T, HelloError> {
    #[derive(Deserialize)]
    struct Start {
        hello: Greeting,
    }
    #[derive(Deserialize)]
    struct Greeting {
        protocol: u32,
        version: Text,
    }
    let Start { hello } = decode(line).map_err(|_| HelloError::NotValid)?;
    if hello.protocol != PROTOCOL {
        return Err(HelloError::OtherProtocol {
            protocol: hello.protocol,
            version: hello.version,
        });
    }
    decode(line).map_err(|_| HelloError::NotValid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientHello, ToClient, ToPlayer};

    #[test]
    fn a_hello_of_another_protocol_gives_its_version() {
        let line = br#"{"hello":{"protocol":2,"version":"9.0.0","new":[1,{"a":null}]}}"#;
        let other = HelloError::OtherProtocol {
            protocol: 2,
            version: Text::new("9.0.0"),
        };
        assert_eq!(read_hello::<ToPlayer>(line), Err(other.clone()));
        assert_eq!(read_hello::<ToClient>(line), Err(other));
    }

    #[test]
    fn only_a_hello_is_a_hello() {
        let hello = ToPlayer::Hello(ClientHello::new("0.5.0"));
        assert_eq!(read_hello(&encode(&hello).unwrap()), Ok(hello));
        for line in [
            &b""[..],
            b"\n",
            b"status\0",
            b"{}",
            br#"{"request":{"number":1,"ask":"state"}}"#,
            br#"{"hello":{"version":"0.5.0"}}"#,
            // This one is for a client, and has no run.
            br#"{"hello":{"protocol":1,"version":"0.5.0"}}"#,
        ] {
            assert_eq!(read_hello::<ToClient>(line), Err(HelloError::NotValid));
        }
    }

    #[test]
    fn an_error_does_not_repeat_the_line() {
        let line = br#"{"request":{"number":1,"ask":"secret"}}"#;
        let error = decode::<ToPlayer>(line).unwrap_err().to_string();
        assert!(!error.contains("secret"), "{error}");
    }
}
