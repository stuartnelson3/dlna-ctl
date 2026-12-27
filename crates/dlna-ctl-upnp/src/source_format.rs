//! The format of a file on the media server.

use quick_xml::events::BytesStart;

use crate::time::number;
use crate::xml::{XmlError, attribute};

/// What the server says about the format of a file.
///
/// This is not the format that the amp plays, because the amp can convert it.
/// Each value is missing if the server does not send it or sends nonsense.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceFormat {
    pub file_type: Option<FileType>,
    pub bits_per_second: Option<u64>,
    pub sample_frequency_hz: Option<u32>,
    /// Usually missing for a lossy format, such as MP3.
    pub bits_per_sample: Option<u32>,
}

/// The type of an audio file.
///
/// `Mp4` and `Ogg` are containers. The MIME type does not say what is inside:
/// an MP4 file can hold AAC, which is lossy, or ALAC, which is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileType {
    Aac,
    Aiff,
    Ape,
    Flac,
    Mp3,
    Mp4,
    Ogg,
    Opus,
    Pcm,
    Wav,
    WavPack,
    Wma,
}

/// Each type can have more than one MIME type, because servers disagree.
const MIME_TYPES: [(&str, FileType); 24] = [
    ("audio/aac", FileType::Aac),
    ("audio/x-aac", FileType::Aac),
    ("audio/vnd.dlna.adts", FileType::Aac),
    ("audio/aiff", FileType::Aiff),
    ("audio/x-aiff", FileType::Aiff),
    ("audio/x-ape", FileType::Ape),
    ("audio/x-monkeys-audio", FileType::Ape),
    ("audio/flac", FileType::Flac),
    ("audio/x-flac", FileType::Flac),
    ("audio/mpeg", FileType::Mp3),
    ("audio/mp3", FileType::Mp3),
    ("audio/mp4", FileType::Mp4),
    ("audio/m4a", FileType::Mp4),
    ("audio/x-m4a", FileType::Mp4),
    ("audio/ogg", FileType::Ogg),
    ("application/ogg", FileType::Ogg),
    ("audio/opus", FileType::Opus),
    ("audio/l16", FileType::Pcm),
    ("audio/l24", FileType::Pcm),
    ("audio/wav", FileType::Wav),
    ("audio/x-wav", FileType::Wav),
    ("audio/wave", FileType::Wav),
    ("audio/x-wavpack", FileType::WavPack),
    ("audio/x-ms-wma", FileType::Wma),
];

impl FileType {
    /// The usual name, for a person to read.
    pub fn name(self) -> &'static str {
        match self {
            Self::Aac => "AAC",
            Self::Aiff => "AIFF",
            Self::Ape => "APE",
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
            Self::Mp4 => "MP4",
            Self::Ogg => "Ogg",
            Self::Opus => "Opus",
            Self::Pcm => "PCM",
            Self::Wav => "WAV",
            Self::WavPack => "WavPack",
            Self::Wma => "WMA",
        }
    }

    /// Reads the MIME type, which is the third of the four parts, as in
    /// `http-get:*:audio/flac:*`. It can have parameters after a semicolon.
    fn from_protocol_info(protocol_info: &str) -> Option<Self> {
        let mime_type = protocol_info.split(':').nth(2)?.split(';').next()?.trim();
        MIME_TYPES
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(mime_type))
            .map(|(_, file_type)| *file_type)
    }
}

impl SourceFormat {
    /// Reads the format of a `<res>` element.
    pub(crate) fn read(element: &BytesStart<'_>, protocol_info: &str) -> Result<Self, XmlError> {
        // A zero means that the server does not know the value.
        let positive = |name| -> Result<Option<u32>, XmlError> {
            let value = attribute(element, name)?;
            Ok(value
                .and_then(|value| number(&value))
                .filter(|number| *number > 0))
        };
        Ok(Self {
            file_type: FileType::from_protocol_info(protocol_info),
            // UPnP defines `bitrate` in bytes per second, against its name.
            bits_per_second: positive("bitrate")?.map(|bytes| u64::from(bytes) * 8),
            sample_frequency_hz: positive("sampleFrequency")?,
            bits_per_sample: positive("bitsPerSample")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::XmlReader;
    use quick_xml::events::Event;

    fn read(attributes: &str) -> SourceFormat {
        let element = format!("<res {attributes}/>");
        match XmlReader::new(&element).next().unwrap() {
            Event::Start(element) => {
                SourceFormat::read(&element, "http-get:*:audio/flac:*").unwrap()
            }
            other => panic!("not an element: {other:?}"),
        }
    }

    fn file_type(protocol_info: &str) -> Option<FileType> {
        FileType::from_protocol_info(protocol_info)
    }

    #[test]
    fn every_value_is_read_and_the_bitrate_is_in_bits() {
        let attributes = r#"bitrate="99250" sampleFrequency="192000" bitsPerSample="24""#;
        assert_eq!(
            read(attributes),
            SourceFormat {
                file_type: Some(FileType::Flac),
                bits_per_second: Some(794_000),
                sample_frequency_hz: Some(192_000),
                bits_per_sample: Some(24),
            }
        );
    }

    #[test]
    fn each_value_is_optional() {
        let nothing = SourceFormat {
            file_type: Some(FileType::Flac),
            ..SourceFormat::default()
        };
        assert_eq!(read(""), nothing);

        let mp3 = read(r#"bitrate="40000" sampleFrequency="44100""#);
        assert_eq!(mp3.bits_per_second, Some(320_000));
        assert_eq!(mp3.sample_frequency_hz, Some(44_100));
        assert_eq!(mp3.bits_per_sample, None);

        for value in ["0", "", "-1", "+24", "24.0", "abc", "4294967296", " 24"] {
            let attributes =
                format!(r#"bitrate="{value}" sampleFrequency="{value}" bitsPerSample="{value}""#);
            assert_eq!(read(&attributes), nothing, "{value}");
        }
    }

    #[test]
    fn the_largest_bitrate_does_not_overflow() {
        assert_eq!(
            read(r#"bitrate="4294967295""#).bits_per_second,
            Some(34_359_738_360)
        );
    }

    #[test]
    fn the_file_type_comes_from_the_mime_type() {
        for (protocol_info, expected) in [
            (
                "http-get:*:audio/flac:DLNA.ORG_OP=01;DLNA.ORG_FLAGS=01700000000000000000000000000000",
                FileType::Flac,
            ),
            ("http-get:*:audio/x-flac:*", FileType::Flac),
            ("http-get:*:audio/mpeg:DLNA.ORG_PN=MP3", FileType::Mp3),
            ("http-get:*:audio/mp4:*", FileType::Mp4),
            (
                "http-get:*:Audio/L16;rate=44100;channels=2:*",
                FileType::Pcm,
            ),
            ("http-get:*:audio/wav", FileType::Wav),
        ] {
            assert_eq!(file_type(protocol_info), Some(expected), "{protocol_info}");
        }
    }

    #[test]
    fn an_unknown_type_is_missing() {
        for protocol_info in [
            "http-get:*:application/octet-stream:*",
            "http-get:*:audio/flac2:*",
            "http-get:*:\u{1b}[2J:*",
            "http-get:*:*:*",
            "http-get:*",
            "",
        ] {
            assert_eq!(file_type(protocol_info), None, "{protocol_info:?}");
        }
    }
}
