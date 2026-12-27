//! AVTransport: what the amp plays.
//!
//! Each function sends one request and reports what the amp said. None of them
//! decides what to play or when. That is the job of `dlna-ctl-core`.

use std::time::Duration;

use crate::address::HttpUrl;
use crate::description::Description;
use crate::http::Limits;
use crate::service::{ServiceClient, ServiceError};
use crate::soap::{Arguments, SoapError};
use crate::time;

/// The only instance that a device without connection handling has.
const INSTANCE: (&str, &str) = ("InstanceID", "0");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvTransport(ServiceClient);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportState {
    Stopped,
    Playing,
    Paused,
    /// Between two states, for example while the amp fills its buffer.
    Transitioning,
    NoMedia,
    /// A state that a player does not use, or one that UPnP does not define.
    Other,
}

/// Each value is missing if the amp does not give it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PositionInfo {
    /// The URL that plays now, byte for byte. Compare it, and do not show it.
    pub track_uri: Option<String>,
    /// The position in the track. Zero is a real position.
    pub position: Option<Duration>,
    pub duration: Option<Duration>,
}

/// Each value is missing if the amp does not give it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub current_uri: Option<String>,
    /// The URL that the amp plays after this one.
    pub next_uri: Option<String>,
}

impl AvTransport {
    pub fn new(renderer: &Description) -> Result<Self, ServiceError> {
        ServiceClient::new(renderer, "AVTransport").map(Self)
    }

    /// Loads a track. `metadata` comes from [`crate::metadata::write`].
    pub async fn set_uri(&self, url: &HttpUrl, metadata: &str) -> Result<(), SoapError> {
        let arguments = [
            INSTANCE,
            ("CurrentURI", url.as_str()),
            ("CurrentURIMetaData", metadata),
        ];
        self.command("SetAVTransportURI", &arguments).await
    }

    /// Tells the amp which track to play after this one, without a gap.
    pub async fn set_next_uri(&self, url: &HttpUrl, metadata: &str) -> Result<(), SoapError> {
        self.set_next(url.as_str(), metadata).await
    }

    /// Tells the amp to stop after this track. Not every amp accepts this.
    pub async fn clear_next_uri(&self) -> Result<(), SoapError> {
        self.set_next("", "").await
    }

    pub async fn play(&self) -> Result<(), SoapError> {
        self.command("Play", &[INSTANCE, ("Speed", "1")]).await
    }

    pub async fn pause(&self) -> Result<(), SoapError> {
        self.command("Pause", &[INSTANCE]).await
    }

    pub async fn stop(&self) -> Result<(), SoapError> {
        self.command("Stop", &[INSTANCE]).await
    }

    /// Goes to a position in the current track, in whole seconds.
    pub async fn seek(&self, position: Duration) -> Result<(), SoapError> {
        let target = time::whole_seconds(position);
        let arguments = [INSTANCE, ("Unit", "REL_TIME"), ("Target", target.as_str())];
        self.command("Seek", &arguments).await
    }

    pub async fn transport_state(&self) -> Result<TransportState, SoapError> {
        let reply = self.query("GetTransportInfo").await?;
        Ok(read_state(&reply))
    }

    pub async fn position_info(&self) -> Result<PositionInfo, SoapError> {
        let reply = self.query("GetPositionInfo").await?;
        Ok(PositionInfo {
            track_uri: read_uri(&reply, "TrackURI"),
            position: reply.get("RelTime").and_then(time::parse),
            duration: reply
                .get("TrackDuration")
                .and_then(time::parse)
                // A zero means that the amp does not know it.
                .filter(|duration| !duration.is_zero()),
        })
    }

    pub async fn media_info(&self) -> Result<MediaInfo, SoapError> {
        let reply = self.query("GetMediaInfo").await?;
        Ok(MediaInfo {
            current_uri: read_uri(&reply, "CurrentURI"),
            next_uri: read_uri(&reply, "NextURI"),
        })
    }

    async fn set_next(&self, uri: &str, metadata: &str) -> Result<(), SoapError> {
        let arguments = [INSTANCE, ("NextURI", uri), ("NextURIMetaData", metadata)];
        self.command("SetNextAVTransportURI", &arguments).await
    }

    async fn command(&self, action: &str, arguments: &[(&str, &str)]) -> Result<(), SoapError> {
        self.0
            .call(action, arguments, Limits::SOAP_REPLY)
            .await
            .map(drop)
    }

    async fn query(&self, action: &str) -> Result<Arguments, SoapError> {
        self.0.call(action, &[INSTANCE], Limits::SOAP_REPLY).await
    }
}

fn read_state(reply: &Arguments) -> TransportState {
    match reply.get("CurrentTransportState") {
        Some("STOPPED") => TransportState::Stopped,
        Some("PLAYING") => TransportState::Playing,
        Some("PAUSED_PLAYBACK") => TransportState::Paused,
        Some("TRANSITIONING") => TransportState::Transitioning,
        Some("NO_MEDIA_PRESENT") => TransportState::NoMedia,
        _ => TransportState::Other,
    }
}

fn read_uri(reply: &Arguments, name: &str) -> Option<String> {
    reply
        .get(name)
        .filter(|uri| !uri.is_empty() && *uri != "NOT_IMPLEMENTED")
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::soap::Fault;
    use crate::test_support::{device_with, reply_once};
    use crate::text::DisplayText;

    /// An amp that answers one request with `body`, and the request it got.
    async fn amp(status: u16, body: &str) -> (AvTransport, impl Future<Output = String> + use<>) {
        let (url, serve) = reply_once(status, body).await;
        let amp = AvTransport::new(&device_with("AVTransport", url)).unwrap();
        (amp, serve)
    }

    /// Checks what one command sends.
    macro_rules! assert_sends {
        ($action:literal, $arguments:expr, |$amp:ident| $call:expr) => {
            let ($amp, serve) = amp(200, concat!("<", $action, "Response/>")).await;
            let (request, result) = tokio::join!(serve, $call);
            assert_eq!(result, Ok(()));
            let header = concat!("AVTransport:1#", $action, "\"\r\n");
            assert!(request.contains(header), "{request}");
            let arguments = format!(":1\">{}</u:{}>", $arguments, $action);
            assert!(request.contains(&arguments), "{request}");
        };
    }

    fn track() -> HttpUrl {
        let url = "http://192.168.1.10:8200/item/a$1?x=1&y=2";
        HttpUrl::parse(url, AddressPolicy::PrivateLan).unwrap()
    }

    #[tokio::test]
    async fn a_track_is_sent_with_its_metadata_escaped() {
        let track = track();
        assert_sends!(
            "SetAVTransportURI",
            "<InstanceID>0</InstanceID>\
             <CurrentURI>http://192.168.1.10:8200/item/a$1?x=1&amp;y=2</CurrentURI>\
             <CurrentURIMetaData>&lt;a&gt;&amp;amp;&lt;/a&gt;</CurrentURIMetaData>",
            |amp| amp.set_uri(&track, "<a>&amp;</a>")
        );
        assert_sends!(
            "SetNextAVTransportURI",
            "<InstanceID>0</InstanceID>\
             <NextURI>http://192.168.1.10:8200/item/a$1?x=1&amp;y=2</NextURI>\
             <NextURIMetaData></NextURIMetaData>",
            |amp| amp.set_next_uri(&track, "")
        );
    }

    #[tokio::test]
    async fn the_next_track_can_be_cleared() {
        assert_sends!(
            "SetNextAVTransportURI",
            "<InstanceID>0</InstanceID><NextURI></NextURI><NextURIMetaData></NextURIMetaData>",
            |amp| amp.clear_next_uri()
        );
    }

    #[tokio::test]
    async fn simple_commands_have_their_arguments() {
        assert_sends!(
            "Play",
            "<InstanceID>0</InstanceID><Speed>1</Speed>",
            |amp| amp.play()
        );
        assert_sends!("Pause", "<InstanceID>0</InstanceID>", |amp| amp.pause());
        assert_sends!("Stop", "<InstanceID>0</InstanceID>", |amp| amp.stop());
        assert_sends!(
            "Seek",
            "<InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>00:03:39</Target>",
            |amp| amp.seek(Duration::from_millis(219_999))
        );
    }

    #[tokio::test]
    async fn a_fault_reaches_the_caller() {
        let body = "<Fault><detail><errorCode>701</errorCode>\
                    <errorDescription>Transition not available</errorDescription></detail></Fault>";
        let (amp, serve) = amp(500, body).await;
        let (_, result) = tokio::join!(serve, amp.play());
        assert_eq!(
            result,
            Err(SoapError::Fault(Fault {
                code: Some(701),
                description: DisplayText::new("Transition not available"),
            }))
        );
    }

    #[tokio::test]
    async fn each_transport_state_is_known() {
        for (text, state) in [
            ("STOPPED", TransportState::Stopped),
            ("PLAYING", TransportState::Playing),
            ("PAUSED_PLAYBACK", TransportState::Paused),
            ("TRANSITIONING", TransportState::Transitioning),
            ("NO_MEDIA_PRESENT", TransportState::NoMedia),
            ("RECORDING", TransportState::Other),
            ("", TransportState::Other),
        ] {
            let body = format!(
                "<GetTransportInfoResponse><CurrentTransportState>{text}</CurrentTransportState>\
                 </GetTransportInfoResponse>"
            );
            let (amp, serve) = amp(200, &body).await;
            let (_, result) = tokio::join!(serve, amp.transport_state());
            assert_eq!(result, Ok(state), "{text}");
        }
    }

    async fn position(uri: &str, position: &str, duration: &str) -> PositionInfo {
        let body = format!(
            "<GetPositionInfoResponse><Track>1</Track><TrackDuration>{duration}</TrackDuration>\
             <TrackMetaData></TrackMetaData><TrackURI>{uri}</TrackURI>\
             <RelTime>{position}</RelTime><AbsTime>NOT_IMPLEMENTED</AbsTime>\
             </GetPositionInfoResponse>"
        );
        let (amp, serve) = amp(200, &body).await;
        tokio::join!(serve, amp.position_info()).1.unwrap()
    }

    #[tokio::test]
    async fn the_position_is_read() {
        let info = position(
            "http://192.168.1.10/a?x=1&amp;y=2",
            "00:01:30",
            "0:04:09.533",
        )
        .await;
        assert_eq!(
            info,
            PositionInfo {
                track_uri: Some("http://192.168.1.10/a?x=1&y=2".to_string()),
                position: Some(Duration::from_secs(90)),
                duration: Some(Duration::from_millis(249_533)),
            }
        );
    }

    #[tokio::test]
    async fn a_missing_value_is_not_a_guess() {
        // What the SA2 sends when nothing plays.
        let idle = position("", "00:00:00", "00:00:00").await;
        assert_eq!(idle.track_uri, None);
        assert_eq!(idle.position, Some(Duration::ZERO));
        assert_eq!(idle.duration, None);

        let unknown = "NOT_IMPLEMENTED";
        assert_eq!(
            position(unknown, unknown, unknown).await,
            PositionInfo::default()
        );
    }

    #[tokio::test]
    async fn the_next_track_of_the_amp_is_read() {
        let body = "<GetMediaInfoResponse><NrTracks>1</NrTracks>\
                    <CurrentURI>http://192.168.1.10/a</CurrentURI><NextURI></NextURI>\
                    </GetMediaInfoResponse>";
        let (amp, serve) = amp(200, body).await;
        let (_, result) = tokio::join!(serve, amp.media_info());
        assert_eq!(
            result,
            Ok(MediaInfo {
                current_uri: Some("http://192.168.1.10/a".to_string()),
                next_uri: None,
            })
        );
    }
}
