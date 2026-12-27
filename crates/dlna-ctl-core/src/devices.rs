//! Finds devices on the network.

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::description::{self, Description};
use dlna_ctl_upnp::discovery;
use dlna_ctl_upnp::pinned::{self, PinnedError};
use dlna_ctl_upnp::text::DisplayText;

/// How to search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finder {
    /// The network interface, such as `eth0`. Without it, the system chooses.
    pub interface: Option<String>,
    pub duration: Duration,
    /// Only tests need another value than `PrivateLan`.
    pub policy: AddressPolicy,
}

impl Finder {
    async fn search(&self) -> io::Result<Vec<HttpUrl>> {
        let interface = match &self.interface {
            Some(name) => {
                Some(discovery::interface_address(name)?.ok_or(io::ErrorKind::AddrNotAvailable)?)
            }
            None => None,
        };
        discovery::search(interface, self.duration, self.policy).await
    }
}

/// A device that answered a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// For the config.
    pub location: HttpUrl,
    pub name: DisplayText,
    pub model: DisplayText,
    pub is_server: bool,
    pub is_renderer: bool,
}

/// Searches for media servers and renderers. This blocks for a few seconds.
/// A device that does not describe itself is left out.
pub fn discover(finder: &Finder) -> io::Result<Vec<Device>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut requests = tokio::task::JoinSet::new();
        for location in finder.search().await? {
            requests.spawn(async move {
                let description = description::fetch(&location).await.ok()?;
                device(location, &description)
            });
        }
        let mut devices: Vec<_> = requests.join_all().await.into_iter().flatten().collect();
        devices.sort_by(|a, b| {
            let key = |device: &Device| {
                (
                    device.name.as_str().to_lowercase(),
                    device.location.as_str().to_string(),
                )
            };
            key(a).cmp(&key(b))
        });
        Ok(devices)
    })
}

/// `None` if it is neither a server nor a renderer that we can use.
fn device(location: HttpUrl, description: &Description) -> Option<Device> {
    let is_server = description.service("ContentDirectory").is_some();
    let is_renderer = description.service("AVTransport").is_some();
    (is_server || is_renderer).then(|| Device {
        location,
        name: description.friendly_name.clone(),
        model: description.model_name.clone(),
        is_server,
        is_renderer,
    })
}

/// A device that the user chose.
#[derive(Debug)]
pub(crate) struct Pinned {
    location: HttpUrl,
    service: &'static str,
    finder: Finder,
}

impl Pinned {
    pub(crate) fn new(location: HttpUrl, service: &'static str, finder: Finder) -> Self {
        Self {
            location,
            service,
            finder,
        }
    }

    pub(crate) fn address(&self) -> Ipv4Addr {
        self.location.host()
    }

    pub(crate) async fn find(&self) -> Result<Description, PinnedError> {
        let search = self.finder.search();
        let (location, description) = pinned::find(&self.location, self.service, search).await?;
        log::debug!("found {} at {}", self.service, location.as_str());
        Ok(description)
    }
}
