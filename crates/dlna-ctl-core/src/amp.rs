//! Runs one request to the amp at a time, and finds the amp again after it
//! was away.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::av_transport::AvTransport;
use dlna_ctl_upnp::description::DescriptionError;
use dlna_ctl_upnp::metadata;
use dlna_ctl_upnp::rendering_control::{
    RenderingControl, VolumeError, VolumeRange, VolumeRangeError,
};
use dlna_ctl_upnp::soap::SoapError;
use dlna_ctl_upnp::source_format::SourceFormat;

use crate::devices::{Finder, Pinned};
use crate::player::{AmpError, AmpRequest, Poll, Reply};
use crate::queue::Entry;

#[derive(Debug)]
pub(crate) struct Amp {
    pinned: Pinned,
    services: Mutex<Option<Arc<Services>>>,
}

#[derive(Debug)]
struct Services {
    transport: AvTransport,
    /// Some renderers have no volume.
    volume: Option<(RenderingControl, Option<VolumeRange>)>,
}

impl Amp {
    pub(crate) fn new(location: HttpUrl, finder: Finder) -> Self {
        Self {
            pinned: Pinned::new(location, "AVTransport", finder),
            services: Mutex::default(),
        }
    }

    /// The amp never changes its address, only its port.
    pub(crate) fn address(&self) -> Ipv4Addr {
        self.pinned.address()
    }

    pub(crate) async fn run(&self, request: AmpRequest) -> Result<Reply, AmpError> {
        let result = match self.services().await {
            Some(services) => services.run(request).await,
            None => Err(AmpError::NoReply),
        };
        if result == Err(AmpError::NoReply) {
            // The port can be another one when it comes back.
            self.keep(None);
        }
        result
    }

    async fn services(&self) -> Option<Arc<Services>> {
        let known = self
            .services
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if known.is_some() {
            return known;
        }
        let description = self
            .pinned
            .find()
            .await
            .inspect_err(|error| log::debug!("the amp was not found: {error:?}"))
            .ok()?;
        let volume = match RenderingControl::new(&description) {
            Ok(control) => {
                let range = control.volume_range().await;
                log::debug!("volume range: {range:?}");
                // It has a range, and we do not know it. Without the range,
                // nobody can check the volume, so try again.
                if let Err(VolumeRangeError::Document(DescriptionError::Http(_))) = range {
                    return None;
                }
                Some((control, range.ok()))
            }
            Err(_) => None,
        };
        let services = Arc::new(Services {
            transport: AvTransport::new(&description).ok()?,
            volume,
        });
        self.keep(Some(Arc::clone(&services)));
        Some(services)
    }

    fn keep(&self, services: Option<Arc<Services>>) {
        *self.services.lock().unwrap_or_else(PoisonError::into_inner) = services;
    }
}

impl Services {
    async fn run(&self, request: AmpRequest) -> Result<Reply, AmpError> {
        let transport = &self.transport;
        let result = match request {
            AmpRequest::SetUri(url, entry) => {
                transport.set_uri(&url, &metadata_for(&url, &entry)).await
            }
            AmpRequest::Play => transport.play().await,
            AmpRequest::Pause => transport.pause().await,
            AmpRequest::Stop => transport.stop().await,
            AmpRequest::Seek(position) => transport.seek(position).await,
            AmpRequest::Poll => return self.poll().await.map_err(amp_error),
            AmpRequest::GetVolume => return self.volume().await,
            AmpRequest::SetVolume(volume) => match &self.volume {
                Some((control, _)) => control.set_volume(volume).await,
                None => return Err(AmpError::Fault(None)),
            },
        };
        result.map(|()| Reply::Accepted).map_err(amp_error)
    }

    async fn poll(&self) -> Result<Reply, SoapError> {
        let state = self.transport.transport_state().await?;
        let info = self.transport.position_info().await?;
        Ok(Reply::Poll(Poll {
            state,
            track_uri: info.track_uri,
            position: info.position,
            duration: info.duration,
        }))
    }

    async fn volume(&self) -> Result<Reply, AmpError> {
        let Some((control, range)) = &self.volume else {
            return Ok(Reply::Volume {
                volume: None,
                range: None,
            });
        };
        let volume = match control.volume().await {
            Ok(volume) => Some(volume),
            Err(VolumeError::NoValue) => None,
            Err(VolumeError::Soap(error)) => return Err(amp_error(error)),
        };
        Ok(Reply::Volume {
            volume,
            range: *range,
        })
    }
}

fn amp_error(error: SoapError) -> AmpError {
    log::debug!("the amp: {error:?}");
    match error {
        SoapError::Fault(fault) => AmpError::Fault(fault.code),
        SoapError::Http(_) | SoapError::Status(_) | SoapError::BadReply(_) => AmpError::NoReply,
    }
}

/// Our own stream has no known length, and its own URL and type.
fn metadata_for(url: &HttpUrl, entry: &Entry) -> String {
    let track = &entry.track;
    let mut resource = track.resource.clone();
    if *url != resource.url {
        resource.url = url.clone();
        resource.protocol_info = "http-get:*:audio/flac:*".to_string();
        resource.duration = None;
        resource.source_format = SourceFormat::default();
    }
    metadata::write(&track.item, &resource)
}
