//! RenderingControl: the volume of the amp.
//!
//! The amp drives speakers, so a wrong value is loud. This module only sends
//! what it is told. `dlna-ctl-core` decides when a change is allowed.

use quick_xml::events::Event;

use crate::address::{HttpUrl, UrlError};
use crate::description::{self, Description, DescriptionError};
use crate::http::Limits;
use crate::service::{ServiceClient, ServiceError};
use crate::soap::SoapError;
use crate::time;
use crate::xml::{XmlError, XmlReader, local_name};

/// The channel for all speakers together.
const MASTER: [(&str, &str); 2] = [("InstanceID", "0"), ("Channel", "Master")];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderingControl(ServiceClient);

/// The volumes that the amp accepts. `min` is never above `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeRange {
    pub min: u16,
    pub max: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeError {
    Soap(SoapError),
    /// The reply has no volume, or one that is not a valid number.
    NoValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeRangeError {
    /// The URL of the service description was refused.
    Url(UrlError),
    /// The document did not arrive, or it has no valid range.
    Document(DescriptionError),
}

impl RenderingControl {
    pub fn new(renderer: &Description) -> Result<Self, ServiceError> {
        ServiceClient::new(renderer, "RenderingControl").map(Self)
    }

    pub async fn volume(&self) -> Result<u16, VolumeError> {
        let reply = self
            .0
            .call("GetVolume", &MASTER, Limits::SOAP_REPLY)
            .await
            .map_err(VolumeError::Soap)?;
        reply
            .get("CurrentVolume")
            .and_then(volume)
            .ok_or(VolumeError::NoValue)
    }

    /// Changes the volume. Read it first, and stay inside [`VolumeRange`].
    pub async fn set_volume(&self, volume: u16) -> Result<(), SoapError> {
        let [instance, channel] = MASTER;
        let volume = volume.to_string();
        let arguments = [instance, channel, ("DesiredVolume", volume.as_str())];
        self.0
            .call("SetVolume", &arguments, Limits::SOAP_REPLY)
            .await
            .map(drop)
    }

    /// Reads the range from the service description. There is no default,
    /// because the highest volume is different for each device.
    pub async fn volume_range(&self) -> Result<VolumeRange, VolumeRangeError> {
        let url: &HttpUrl = self.0.scpd_url().map_err(VolumeRangeError::Url)?;
        let document = description::fetch_document(url)
            .await
            .map_err(VolumeRangeError::Document)?;
        parse_range(&document)
            .map_err(|error| VolumeRangeError::Document(DescriptionError::Xml(error)))
    }
}

/// UPnP defines the volume as an unsigned number of two bytes.
fn volume(text: &str) -> Option<u16> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    time::number(text)?.try_into().ok()
}

/// Finds the state variable `Volume` and reads its range.
pub(crate) fn parse_range(document: &[u8]) -> Result<VolumeRange, XmlError> {
    let mut reader = XmlReader::from_bytes(document)?;
    loop {
        // The end of the document is an error, so this ends.
        if let Event::Start(element) = reader.next()?
            && local_name(&element) == "stateVariable"
        {
            let variable = read_variable(&mut reader)?;
            if variable.name == "Volume" {
                return variable.range().ok_or(XmlError::Missing);
            }
        }
    }
}

#[derive(Default)]
struct Variable {
    name: String,
    minimum: Option<u16>,
    maximum: Option<u16>,
}

impl Variable {
    fn range(&self) -> Option<VolumeRange> {
        let (min, max) = (self.minimum?, self.maximum?);
        (min <= max).then_some(VolumeRange { min, max })
    }
}

/// Reads up to the end tag of the variable.
fn read_variable(reader: &mut XmlReader<'_>) -> Result<Variable, XmlError> {
    let mut variable = Variable::default();
    let mut depth = 0_usize;
    loop {
        match reader.next()? {
            Event::Start(element) => match local_name(&element).as_str() {
                "name" => variable.name = reader.read_text()?.trim().to_string(),
                "minimum" => variable.minimum = volume(&reader.read_text()?),
                "maximum" => variable.maximum = volume(&reader.read_text()?),
                _ => depth += 1,
            },
            Event::End(_) if depth == 0 => return Ok(variable),
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{device_with, reply_in_turn, reply_once};

    async fn read_volume(body: &str) -> (String, Result<u16, VolumeError>) {
        let (url, serve) = reply_once(200, body).await;
        let amp = RenderingControl::new(&device_with("RenderingControl", url)).unwrap();
        tokio::join!(serve, amp.volume())
    }

    fn volume_reply(value: &str) -> String {
        format!("<GetVolumeResponse><CurrentVolume>{value}</CurrentVolume></GetVolumeResponse>")
    }

    #[tokio::test]
    async fn the_volume_is_read() {
        let (request, volume) = read_volume(&volume_reply("24")).await;
        assert!(request.contains("RenderingControl:1#GetVolume\"\r\n"));
        assert!(request.contains("<InstanceID>0</InstanceID><Channel>Master</Channel></u:"));
        assert_eq!(volume, Ok(24));
        assert_eq!(read_volume(&volume_reply("0")).await.1, Ok(0));
    }

    #[tokio::test]
    async fn a_bad_volume_is_not_a_guess() {
        for value in [
            "",
            "-1",
            "+1",
            "65536",
            "99999999999",
            "2.5",
            "NOT_IMPLEMENTED",
        ] {
            let result = read_volume(&volume_reply(value)).await.1;
            assert_eq!(result, Err(VolumeError::NoValue), "{value:?}");
        }
        let result = read_volume("<GetVolumeResponse/>").await.1;
        assert_eq!(result, Err(VolumeError::NoValue));
    }

    #[tokio::test]
    async fn the_volume_is_sent() {
        let (url, serve) = reply_once(200, "<SetVolumeResponse/>").await;
        let amp = RenderingControl::new(&device_with("RenderingControl", url)).unwrap();
        let (request, result) = tokio::join!(serve, amp.set_volume(26));
        assert_eq!(result, Ok(()));
        assert!(request.contains(
            "<InstanceID>0</InstanceID><Channel>Master</Channel>\
             <DesiredVolume>26</DesiredVolume></u:SetVolume>"
        ));
    }

    fn variable(name: &str, rest: &str) -> String {
        format!("<stateVariable sendEvents=\"no\"><name>{name}</name>{rest}</stateVariable>")
    }

    fn range(minimum: &str, maximum: &str) -> String {
        format!(
            "<dataType>ui2</dataType><allowedValueRange><minimum>{minimum}</minimum>\
             <maximum>{maximum}</maximum><step>1</step></allowedValueRange>"
        )
    }

    fn document(variables: &[String]) -> String {
        let variables = variables.concat();
        format!("<scpd><serviceStateTable>{variables}</serviceStateTable></scpd>")
    }

    #[test]
    fn the_range_of_the_volume_is_found() {
        let other = variable("VolumeDB", &range("-32768", "0"));
        let volume = variable(" Volume ", &range("0", "100"));
        let last = variable("Loudness", &range("7", "8"));
        let document = document(&[other, volume, last]);
        assert_eq!(
            parse_range(document.as_bytes()),
            Ok(VolumeRange { min: 0, max: 100 })
        );
    }

    #[test]
    fn a_missing_or_bad_range_is_an_error() {
        for variables in [
            vec![],
            vec![variable("VolumeDB", &range("0", "100"))],
            vec![variable("Volume", "")],
            vec![variable("Volume", &range("", "100"))],
            vec![variable("Volume", &range("0", "70000"))],
            vec![variable("Volume", &range("10", "9"))],
        ] {
            let document = document(&variables);
            assert!(parse_range(document.as_bytes()).is_err(), "{document}");
        }
        assert!(parse_range(b"").is_err());
        assert!(parse_range(b"<scpd><stateVariable><name>Volume").is_err());
    }

    #[tokio::test]
    async fn the_range_comes_from_the_service_description() {
        let body = document(&[variable("Volume", &range("1", "50"))]);
        let good = format!(
            "HTTP/1.1 200 X\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let bad = "HTTP/1.1 404 X\r\nContent-Length: 0\r\n\r\n".to_string();
        let (url, serve) = reply_in_turn(vec![good.into_bytes(), bad.into_bytes()]).await;
        let amp = RenderingControl::new(&device_with("RenderingControl", url)).unwrap();
        let (_, (first, second)) = tokio::join!(serve, async {
            (amp.volume_range().await, amp.volume_range().await)
        });
        assert_eq!(first, Ok(VolumeRange { min: 1, max: 50 }));
        let missing = VolumeRangeError::Document(DescriptionError::Status(404));
        assert_eq!(second, Err(missing));
    }
}
