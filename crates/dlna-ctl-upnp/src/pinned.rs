//! Finds a device whose location the user wrote in the config.
//!
//! A device can change its port when it restarts. The SA2 does. The address
//! must stay the same, because another device could take the place of the
//! pinned one.

use std::io;
use std::net::Ipv4Addr;

use crate::address::HttpUrl;
use crate::description::{self, Description, DescriptionError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinnedError {
    /// The location did not give a description with the service, and the
    /// search failed.
    Search(io::ErrorKind),
    /// No device at this address has the service. This is what happened at the
    /// location itself.
    NotFound(NotUsable),
}

/// Why the location in the config does not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotUsable {
    Description(DescriptionError),
    /// There is a device, but without the service.
    NoService,
}

/// Gets the description at `location`. If it is not there, or if it has no
/// `service`, looks at each location that `search` finds on the same address.
///
/// `search` is the future of [`crate::discovery::search`]. It starts only if
/// it is needed.
pub async fn find(
    location: &HttpUrl,
    service: &str,
    search: impl Future<Output = io::Result<Vec<HttpUrl>>>,
) -> Result<(HttpUrl, Description), PinnedError> {
    let reason = match fetch_with(location, service).await {
        Ok(description) => return Ok((location.clone(), description)),
        Err(reason) => reason,
    };
    let found = search
        .await
        .map_err(|error| PinnedError::Search(error.kind()))?;
    for candidate in others_at(location.host(), location, found) {
        if let Ok(description) = fetch_with(&candidate, service).await {
            return Ok((candidate, description));
        }
    }
    Err(PinnedError::NotFound(reason))
}

/// The locations at this address, without the one that did not work.
fn others_at(
    address: Ipv4Addr,
    location: &HttpUrl,
    found: Vec<HttpUrl>,
) -> impl Iterator<Item = HttpUrl> {
    found
        .into_iter()
        .filter(move |url| url.host() == address && url != location)
}

async fn fetch_with(location: &HttpUrl, service: &str) -> Result<Description, NotUsable> {
    let description = description::fetch(location)
        .await
        .map_err(NotUsable::Description)?;
    match description.service(service) {
        Some(_) => Ok(description),
        None => Err(NotUsable::NoService),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::test_support::reply_in_turn;
    use std::future::{pending, ready};

    const SERVICE: &str = "AVTransport";

    /// A device that sends its description once.
    async fn device(service: &str) -> (HttpUrl, impl Future<Output = Vec<String>>) {
        let body = format!(
            "<root><device><friendlyName>{service}</friendlyName><serviceList><service>\
             <serviceType>urn:schemas-upnp-org:service:{service}:1</serviceType>\
             <controlURL>/c</controlURL><SCPDURL>/s</SCPDURL>\
             </service></serviceList></device></root>"
        );
        let length = body.len();
        let reply = format!("HTTP/1.1 200 X\r\nContent-Length: {length}\r\n\r\n{body}");
        reply_in_turn(vec![reply.into_bytes()]).await
    }

    /// A location where nothing listens.
    async fn nowhere() -> HttpUrl {
        reply_in_turn(vec![]).await.0
    }

    fn name(result: Result<(HttpUrl, Description), PinnedError>) -> (HttpUrl, String) {
        let (url, description) = result.unwrap();
        (url, description.friendly_name.as_str().to_string())
    }

    #[tokio::test]
    async fn a_device_that_answers_needs_no_search() {
        let (location, serve) = device(SERVICE).await;
        let (_, found) = tokio::join!(serve, find(&location, SERVICE, pending()));
        assert_eq!(name(found), (location, SERVICE.to_string()));
    }

    #[tokio::test]
    async fn a_device_with_a_new_port_is_found() {
        let (other, serve_other) = device("ContentDirectory").await;
        let (moved, serve) = device(SERVICE).await;
        let old = nowhere().await;
        let search = ready(Ok(vec![old.clone(), other, moved.clone()]));
        let (_, _, found) = tokio::join!(serve_other, serve, find(&old, SERVICE, search));
        assert_eq!(name(found), (moved, SERVICE.to_string()));
    }

    #[tokio::test]
    async fn the_old_port_can_belong_to_another_service() {
        let (old, serve_old) = device("ContentDirectory").await;
        let (moved, serve) = device(SERVICE).await;
        let search = ready(Ok(vec![moved.clone()]));
        let (_, _, found) = tokio::join!(serve_old, serve, find(&old, SERVICE, search));
        assert_eq!(name(found).0, moved);
    }

    #[test]
    fn a_device_at_another_address_is_never_used() {
        let url = |text| HttpUrl::parse(text, AddressPolicy::PrivateLan).unwrap();
        let pinned = url("http://192.168.1.20:49152/description.xml");
        let moved = url("http://192.168.1.20:49153/description.xml");
        let found = vec![
            url("http://192.168.1.21:49152/description.xml"),
            pinned.clone(),
            url("http://192.168.1.2:49153/description.xml"),
            moved.clone(),
        ];
        let others: Vec<_> = others_at(pinned.host(), &pinned, found).collect();
        assert_eq!(others, [moved]);
    }

    #[tokio::test]
    async fn the_error_says_what_happened_at_the_location() {
        let (old, serve) = device("ContentDirectory").await;
        let (_, found) = tokio::join!(serve, find(&old, SERVICE, ready(Ok(vec![]))));
        assert_eq!(found, Err(PinnedError::NotFound(NotUsable::NoService)));

        let old = nowhere().await;
        let failed = ready(Err(io::ErrorKind::NetworkUnreachable.into()));
        assert_eq!(
            find(&old, SERVICE, failed).await,
            Err(PinnedError::Search(io::ErrorKind::NetworkUnreachable))
        );
    }
}
