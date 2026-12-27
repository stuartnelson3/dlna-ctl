//! The time format of UPnP.

use std::time::Duration;

/// Reads `H+:MM:SS`, with an optional fraction of a second: `.F+` or `.F0/F1`.
///
/// Anything else is `None`, such as `NOT_IMPLEMENTED`. Zero is a valid time.
pub(crate) fn parse(text: &str) -> Option<Duration> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut parts = whole.split(':').map(number);
    let hours = parts.next()??;
    let minutes = parts.next()??;
    let seconds = parts.next()??;
    if parts.next().is_some() || minutes >= 60 || seconds >= 60 {
        return None;
    }
    // Each value is a `u32`, so this fits in a `u64`.
    let seconds = u64::from(hours) * 3600 + u64::from(minutes) * 60 + u64::from(seconds);
    Some(Duration::new(seconds, nanoseconds(fraction)?))
}

/// Writes `H:MM:SS.mmm`, the form for the duration of a file.
pub(crate) fn with_milliseconds(time: Duration) -> String {
    let (hours, minutes, seconds) = split(time);
    let milliseconds = time.subsec_millis();
    format!("{hours}:{minutes:02}:{seconds:02}.{milliseconds:03}")
}

/// Writes `HH:MM:SS`, the form for a seek. A fraction is optional in UPnP, and
/// an amp can reject one, so it is cut off.
pub(crate) fn whole_seconds(time: Duration) -> String {
    let (hours, minutes, seconds) = split(time);
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn split(time: Duration) -> (u64, u64, u64) {
    let seconds = time.as_secs();
    (seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// Digits only. `u32::from_str` also accepts a leading `+`.
pub(crate) fn number(text: &str) -> Option<u32> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then(|| text.parse().ok())?
}

fn nanoseconds(fraction: &str) -> Option<u32> {
    if let Some((numerator, denominator)) = fraction.split_once('/') {
        let (numerator, denominator) = (number(numerator)?, number(denominator)?);
        if numerator >= denominator {
            return None;
        }
        let nanoseconds = u64::from(numerator) * 1_000_000_000 / u64::from(denominator);
        return u32::try_from(nanoseconds).ok();
    }
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // Nine digits are nanoseconds. More digits have no effect.
    let digits: String = fraction
        .chars()
        .chain("000000000".chars())
        .take(9)
        .collect();
    number(&digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_times_are_read() {
        for (text, milliseconds) in [
            // The forms that dlna-rs and the SA2 send.
            ("0:04:09.533", 249_533),
            ("00:00:00", 0),
            ("1:02:03", 3_723_000),
            ("123:00:00", 442_800_000),
            ("0:0:1", 1_000),
            ("0:00:01.5", 1_500),
            ("0:00:01.", 1_000),
            ("0:00:01.1/4", 1_250),
            ("0:00:01.0009999999999", 1_000),
        ] {
            let milliseconds = Duration::from_millis(milliseconds);
            let time = parse(text).map(|time| Duration::from_millis(time.as_millis() as u64));
            assert_eq!(time, Some(milliseconds), "{text}");
        }
    }

    #[test]
    fn anything_else_is_none() {
        for text in [
            "",
            "NOT_IMPLEMENTED",
            "4:09",
            "0:0:0:0",
            "0:60:00",
            "0:00:60",
            "-0:00:01",
            "+0:00:01",
            "0:00: 1",
            "0::01",
            "99999999999:00:00",
            "0:00:01.x",
            "0:00:01.1/0",
            "0:00:01.4/4",
            "0:00:01.1/x",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn times_are_written() {
        for (milliseconds, precise, whole) in [
            (0, "0:00:00.000", "00:00:00"),
            (249_533, "0:04:09.533", "00:04:09"),
            (3_599_999, "0:59:59.999", "00:59:59"),
            (442_805_007, "123:00:05.007", "123:00:05"),
        ] {
            let time = Duration::from_millis(milliseconds);
            assert_eq!(with_milliseconds(time), precise);
            assert_eq!(whole_seconds(time), whole);
            assert_eq!(parse(precise), Some(time));
        }
    }

    #[test]
    fn the_largest_time_does_not_overflow() {
        let text = "4294967295:59:59.4294967294/4294967295";
        assert!(parse(text).is_some());
    }
}
