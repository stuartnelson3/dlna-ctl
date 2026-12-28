//! What the typed clients for each service have in common.

use crate::address::{HttpUrl, UrlError};
use crate::description::Description;
use crate::http::Limits;
use crate::soap::{self, Arguments, SoapError};

/// A service of one device, ready to call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceClient {
    control_url: HttpUrl,
    scpd_url: Result<HttpUrl, UrlError>,
    service_type: String,
}

/// Why a device cannot be used for a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceError {
    /// The device does not have this service.
    NotOffered,
    /// The control URL was refused.
    ControlUrl(UrlError),
}

impl ServiceClient {
    /// Finds a service by its short name, such as `AVTransport`.
    pub(crate) fn new(device: &Description, name: &str) -> Result<Self, ServiceError> {
        let service = device.service(name).ok_or(ServiceError::NotOffered)?;
        Ok(Self {
            control_url: service
                .control_url
                .clone()
                .map_err(ServiceError::ControlUrl)?,
            scpd_url: service.scpd_url.clone(),
            service_type: service.service_type.clone(),
        })
    }

    /// The URL of the service description.
    pub(crate) fn scpd_url(&self) -> Result<&HttpUrl, UrlError> {
        self.scpd_url.as_ref().map_err(|error| *error)
    }

    pub(crate) fn control_url(&self) -> &HttpUrl {
        &self.control_url
    }

    pub(crate) async fn call(
        &self,
        action: &str,
        arguments: &[(&str, &str)],
        limits: Limits,
    ) -> Result<Arguments, SoapError> {
        soap::call(
            &self.control_url,
            &self.service_type,
            action,
            arguments,
            limits,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::description::Service;
    use crate::text::DisplayText;

    fn device(control_url: Result<HttpUrl, UrlError>) -> Description {
        Description {
            friendly_name: DisplayText::default(),
            model_name: DisplayText::default(),
            udn: None,
            services: vec![Service {
                service_type: "urn:schemas-upnp-org:service:AVTransport:2".to_string(),
                scpd_url: control_url.clone(),
                control_url,
            }],
        }
    }

    #[test]
    fn a_client_uses_the_url_and_the_version_of_the_device() {
        let url = HttpUrl::parse("http://10.0.0.1/c", AddressPolicy::PrivateLan).unwrap();
        let client = ServiceClient::new(&device(Ok(url.clone())), "AVTransport").unwrap();
        assert_eq!(client.control_url(), &url);
        assert_eq!(
            client.service_type,
            "urn:schemas-upnp-org:service:AVTransport:2"
        );
    }

    #[test]
    fn the_reason_for_no_client_is_kept() {
        let device = device(Err(UrlError::NotHttp));
        assert_eq!(
            ServiceClient::new(&device, "RenderingControl"),
            Err(ServiceError::NotOffered)
        );
        assert_eq!(
            ServiceClient::new(&device, "AVTransport"),
            Err(ServiceError::ControlUrl(UrlError::NotHttp))
        );
    }
}
