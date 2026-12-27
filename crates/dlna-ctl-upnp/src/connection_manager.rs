//! ConnectionManager: which formats the amp says it accepts.

use crate::description::Description;
use crate::http::Limits;
use crate::service::{ServiceClient, ServiceError};
use crate::soap::SoapError;
use crate::text::DisplayText;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionManager(ServiceClient);

impl ConnectionManager {
    pub fn new(renderer: &Description) -> Result<Self, ServiceError> {
        ServiceClient::new(renderer, "ConnectionManager").map(Self)
    }

    /// The `Sink` list of the amp, for a person to read.
    ///
    /// It is a claim. It does not prove that the amp plays a format, and it
    /// says nothing about the output of the amp.
    pub async fn sink(&self) -> Result<Vec<DisplayText>, SoapError> {
        let reply = self
            .0
            .call("GetProtocolInfo", &[], Limits::SOAP_REPLY)
            .await?;
        Ok(reply
            .get("Sink")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(DisplayText::new)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{device_with, reply_once};

    async fn sink(body: &str) -> Vec<String> {
        let (url, serve) = reply_once(200, body).await;
        let amp = ConnectionManager::new(&device_with("ConnectionManager", url)).unwrap();
        let (request, sink) = tokio::join!(serve, amp.sink());
        assert!(request.contains("ConnectionManager:1#GetProtocolInfo\"\r\n"));
        sink.unwrap().iter().map(ToString::to_string).collect()
    }

    #[tokio::test]
    async fn the_list_is_split_and_cleaned() {
        let body = "<GetProtocolInfoResponse><Source></Source>\
                    <Sink>http-get:*:audio/flac:*, http-get:*:audio/&#27;[2Jwav:*,,</Sink>\
                    </GetProtocolInfoResponse>";
        assert_eq!(
            sink(body).await,
            ["http-get:*:audio/flac:*", "http-get:*:audio/[2Jwav:*"]
        );
    }

    #[tokio::test]
    async fn an_empty_or_missing_list_is_empty() {
        for body in [
            "<GetProtocolInfoResponse><Sink></Sink></GetProtocolInfoResponse>",
            "<GetProtocolInfoResponse/>",
        ] {
            assert!(sink(body).await.is_empty());
        }
    }
}
