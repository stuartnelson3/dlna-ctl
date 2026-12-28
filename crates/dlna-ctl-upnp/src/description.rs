//! Device descriptions: the document that says what a device can do and where
//! its control URLs are.

use quick_xml::events::Event;

use crate::address::{HttpUrl, UrlError};
use crate::http::{self, HttpError, Limits};
use crate::text::DisplayText;
use crate::xml::{XmlError, XmlReader, local_name};

/// A UPnP device, with the devices inside it.
///
/// A device can contain others, and the service that matters can be in any of
/// them. This holds the services of all of them in one list, and the name of
/// the outer device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    pub friendly_name: DisplayText,
    pub model_name: DisplayText,
    /// The name of the device that no other device has, for example
    /// `uuid:6d1e2a40-...`. Untrusted: a device can take the name of another.
    pub udn: Option<DisplayText>,
    pub services: Vec<Service>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// For example `urn:schemas-upnp-org:service:AVTransport:1`. Untrusted, and
    /// not for display.
    pub service_type: String,
    /// The reason is kept if the URL was refused, so that the user can see why
    /// a device does not work.
    pub control_url: Result<HttpUrl, UrlError>,
    /// The URL of the service description.
    pub scpd_url: Result<HttpUrl, UrlError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptionError {
    Http(HttpError),
    Status(u16),
    Xml(XmlError),
}

impl Description {
    /// The first service with this name, in any version. A device must accept
    /// the actions of each older version of its services.
    pub fn service(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|service| {
            service
                .service_type
                .strip_prefix("urn:schemas-upnp-org:service:")
                .and_then(|rest| rest.strip_prefix(name))
                .is_some_and(|version| version.starts_with(':'))
        })
    }
}

/// Gets and reads the description at `location`.
pub async fn fetch(location: &HttpUrl) -> Result<Description, DescriptionError> {
    let document = fetch_document(location).await?;
    parse(&document, location).map_err(DescriptionError::Xml)
}

/// Gets the description of a device or of a service.
pub(crate) async fn fetch_document(location: &HttpUrl) -> Result<Vec<u8>, DescriptionError> {
    let reply = http::get(location, Limits::DESCRIPTION)
        .await
        .map_err(DescriptionError::Http)?;
    if reply.status != 200 {
        return Err(DescriptionError::Status(reply.status));
    }
    Ok(reply.body)
}

/// Reads a description that came from `location`.
pub(crate) fn parse(document: &[u8], location: &HttpUrl) -> Result<Description, XmlError> {
    let mut reader = XmlReader::from_bytes(document)?;
    find_root(&mut reader)?;

    // The outer device comes before the devices inside it, so the first value
    // of each name is the right one.
    let mut url_base = None;
    let mut friendly_name = None;
    let mut model_name = None;
    let mut udn = None;
    let mut services = Vec::new();
    let mut depth = 0_usize;
    loop {
        match reader.next()? {
            Event::Start(element) => match local_name(&element).as_str() {
                "URLBase" => keep_first(&mut url_base, reader.read_text()?),
                "friendlyName" => keep_first(&mut friendly_name, reader.read_text()?),
                "modelName" => keep_first(&mut model_name, reader.read_text()?),
                "UDN" => keep_first(&mut udn, reader.read_text()?),
                "service" => services.push(read_service(&mut reader)?),
                _ => depth += 1,
            },
            Event::End(_) if depth == 0 => break,
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }

    // Some devices send a base that is wrong or empty. The location is always
    // usable, and both stay on the same host.
    let base = url_base
        .and_then(|url| location.resolve(&url).ok())
        .unwrap_or_else(|| location.clone());
    Ok(Description {
        friendly_name: DisplayText::new(&friendly_name.unwrap_or_default()),
        model_name: DisplayText::new(&model_name.unwrap_or_default()),
        udn: udn
            .map(|udn| DisplayText::new(udn.trim()))
            .filter(|udn| !udn.as_str().is_empty()),
        services: services
            .into_iter()
            .map(|service| Service {
                control_url: base.resolve(&service.control_url),
                scpd_url: base.resolve(&service.scpd_url),
                service_type: service.service_type,
            })
            .collect(),
    })
}

fn find_root(reader: &mut XmlReader<'_>) -> Result<(), XmlError> {
    loop {
        match reader.next()? {
            Event::Start(element) if local_name(&element) == "root" => return Ok(()),
            Event::Start(_) => return Err(XmlError::Missing),
            _ => {}
        }
    }
}

fn keep_first(slot: &mut Option<String>, value: String) {
    slot.get_or_insert(value);
}

/// A service as the document has it, before its URLs are checked.
#[derive(Default)]
struct RawService {
    service_type: String,
    control_url: String,
    scpd_url: String,
}

/// Reads up to the end tag of the service.
fn read_service(reader: &mut XmlReader<'_>) -> Result<RawService, XmlError> {
    let mut service = RawService::default();
    loop {
        match reader.next()? {
            Event::Start(element) => {
                let name = local_name(&element);
                let value = reader.read_text()?;
                match name.as_str() {
                    "serviceType" => service.service_type = value,
                    "controlURL" => service.control_url = value,
                    "SCPDURL" => service.scpd_url = value,
                    _ => {}
                }
            }
            Event::End(_) => return Ok(service),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;

    fn location() -> HttpUrl {
        let text = "http://192.168.1.20:49152/upnp/description.xml";
        HttpUrl::parse(text, AddressPolicy::PrivateLan).unwrap()
    }

    fn service(name: &str, control_url: &str) -> String {
        format!(
            "<service><serviceType>urn:schemas-upnp-org:service:{name}</serviceType>\
             <serviceId>x</serviceId><SCPDURL>/scpd.xml</SCPDURL>\
             <controlURL>{control_url}</controlURL><eventSubURL/></service>"
        )
    }

    fn root(before_device: &str, device: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
            <root xmlns="urn:schemas-upnp-org:device-1-0">
              <specVersion><major>1</major><minor>0</minor></specVersion>
              {before_device}
              <device><friendlyName>Living &amp; dining &#27;[2Jroom</friendlyName>
              <modelName>Amp</modelName>{device}</device>
            </root>"#
        )
    }

    fn read(document: &str) -> Description {
        parse(document.as_bytes(), &location()).unwrap()
    }

    fn control_url(document: &str, name: &str) -> String {
        let description = read(document);
        let service = description.service(name).unwrap();
        service.control_url.as_ref().unwrap().as_str().to_string()
    }

    #[test]
    fn names_and_services_are_read() {
        let services = service("AVTransport:1", "/av") + &service("RenderingControl:1", "/rc");
        let description = read(&root("", &format!("<serviceList>{services}</serviceList>")));
        assert_eq!(
            description.friendly_name.as_str(),
            "Living & dining [2Jroom"
        );
        assert_eq!(description.model_name.as_str(), "Amp");
        assert_eq!(description.services.len(), 2);

        let service = description.service("RenderingControl").unwrap();
        assert_eq!(
            service.service_type,
            "urn:schemas-upnp-org:service:RenderingControl:1"
        );
        let url = |url: &Result<HttpUrl, UrlError>| url.clone().unwrap().as_str().to_string();
        assert_eq!(url(&service.control_url), "http://192.168.1.20:49152/rc");
        assert_eq!(url(&service.scpd_url), "http://192.168.1.20:49152/scpd.xml");
    }

    #[test]
    fn the_name_of_the_outer_device_is_its_identity() {
        let inner = "<deviceList><device><UDN>uuid:inner</UDN></device></deviceList>";
        for (udn, expected) in [
            ("<UDN> uuid:1\n</UDN>", Some("uuid:1")),
            ("<UDN>uuid:1&#9;2</UDN>", Some("uuid:1 2")),
            ("<UDN/>", None),
        ] {
            let description = read(&root("", &format!("{udn}{inner}")));
            let udn = description.udn.as_ref().map(DisplayText::as_str);
            assert_eq!(udn, expected);
        }
        assert_eq!(read(&root("", "")).udn, None);
    }

    #[test]
    fn a_service_is_found_in_any_version_but_only_by_its_full_name() {
        let description = read(&root("", &service("AVTransport:3", "/av")));
        assert!(description.service("AVTransport").is_some());
        for name in ["AVTrans", "AVTransport:3:", "RenderingControl", ""] {
            assert!(description.service(name).is_none(), "{name}");
        }
    }

    #[test]
    fn services_of_devices_inside_are_included_and_the_outer_name_is_kept() {
        let inner = format!(
            "<serviceList>{}</serviceList><deviceList><device>\
             <friendlyName>inner</friendlyName><modelName>inner</modelName>\
             <serviceList>{}</serviceList></device></deviceList>",
            service("ConnectionManager:1", "/cm"),
            service("AVTransport:1", "/av"),
        );
        let description = read(&root("", &inner));
        assert_eq!(description.model_name.as_str(), "Amp");
        assert!(description.service("ConnectionManager").is_some());
        assert!(description.service("AVTransport").is_some());
    }

    #[test]
    fn a_control_url_resolves_against_the_base_or_the_location() {
        let device = service("AVTransport:1", "av/control");
        for (base, expected) in [
            ("", "http://192.168.1.20:49152/upnp/av/control"),
            ("<URLBase/>", "http://192.168.1.20:49152/upnp/av/control"),
            (
                "<URLBase></URLBase>",
                "http://192.168.1.20:49152/upnp/av/control",
            ),
            (
                "<URLBase>http://192.168.1.20:80</URLBase>",
                "http://192.168.1.20:80/av/control",
            ),
            // A base on another host is ignored.
            (
                "<URLBase>http://192.168.1.1/</URLBase>",
                "http://192.168.1.20:49152/upnp/av/control",
            ),
        ] {
            let document = root(base, &device);
            assert_eq!(control_url(&document, "AVTransport"), expected, "{base}");
        }
    }

    #[test]
    fn a_control_url_on_another_host_keeps_the_reason() {
        let description = read(&root(
            "",
            &service("AVTransport:1", "http://192.168.1.1/av"),
        ));
        let service = description.service("AVTransport").unwrap();
        assert!(matches!(
            service.control_url,
            Err(UrlError::DifferentHost { .. })
        ));
        assert!(service.scpd_url.is_ok());
    }

    #[test]
    fn a_device_without_names_or_services_is_valid() {
        for document in ["<root><device></device></root>", "<root/>"] {
            let description = read(document);
            assert_eq!(description.friendly_name.as_str(), "");
            assert!(description.services.is_empty());
        }
    }

    #[test]
    fn other_documents_are_refused() {
        let cut_off = root("", &service("AVTransport:1", "/av")).replace("</root>", "");
        for (document, error) in [
            ("<html><root></root></html>", XmlError::Missing),
            ("", XmlError::Missing),
            (&cut_off, XmlError::Missing),
            ("<!DOCTYPE root><root></root>", XmlError::Doctype),
        ] {
            assert_eq!(parse(document.as_bytes(), &location()), Err(error));
        }
    }
}
