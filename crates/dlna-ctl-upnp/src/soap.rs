//! SOAP calls to a UPnP service.
//!
//! [`build_request`] is the only place that writes a request, and it escapes
//! every value. [`read_reply`] turns any reply into arguments or an error.

use quick_xml::escape::escape;
use quick_xml::events::Event;

use crate::address::HttpUrl;
use crate::http::{self, HttpError, Limits, Reply};
use crate::text::DisplayText;
use crate::xml::{XmlError, XmlReader, local_name};

const OK: u16 = 200;

/// The arguments of a reply, in the order of the document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arguments(Vec<(String, String)>);

impl Arguments {
    /// The first argument with this name.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoapError {
    Http(HttpError),
    /// The device refused the action.
    Fault(Fault),
    /// The HTTP status is an error, and the body is not a SOAP fault.
    Status(u16),
    /// The status is good, but the body is not a reply to this action.
    BadReply(XmlError),
}

/// A UPnP error, such as 701 "Transition not available".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// Missing if the device sent a fault without a UPnP code.
    pub code: Option<u32>,
    pub description: DisplayText,
}

/// Calls `action` on a service and returns the arguments of its reply.
pub async fn call(
    control_url: &HttpUrl,
    service_type: &str,
    action: &str,
    arguments: &[(&str, &str)],
    limits: Limits,
) -> Result<Arguments, SoapError> {
    let envelope = build_request(service_type, action, arguments);
    let action_header = format!("{service_type}#{action}");
    let reply = http::post_soap(control_url, &action_header, envelope, limits)
        .await
        .map_err(SoapError::Http)?;
    read_reply(action, &reply)
}

/// Writes a request. The action and the argument names come from this crate.
/// Everything else can come from the network, so it is escaped.
fn build_request(service_type: &str, action: &str, arguments: &[(&str, &str)]) -> String {
    let arguments: String = arguments
        .iter()
        .map(|(name, value)| format!("<{name}>{}</{name}>", escape(*value)))
        .collect();
    let service_type = escape(service_type);
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" "#,
            r#"s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">"#,
            r#"<s:Body><u:{action} xmlns:u="{service_type}">{arguments}</u:{action}>"#,
            r#"</s:Body></s:Envelope>"#,
        ),
        action = action,
        service_type = service_type,
        arguments = arguments,
    )
}

pub(crate) fn read_reply(action: &str, reply: &Reply) -> Result<Arguments, SoapError> {
    match (parse_body(action, &reply.body), reply.status) {
        // UPnP sends a fault with status 500, but the body is what counts.
        (Ok(Body::Fault(fault)), _) => Err(SoapError::Fault(fault)),
        (Ok(Body::Arguments(arguments)), OK) => Ok(arguments),
        (Err(error), OK) => Err(SoapError::BadReply(error)),
        (_, status) => Err(SoapError::Status(status)),
    }
}

enum Body {
    Arguments(Arguments),
    Fault(Fault),
}

fn parse_body(action: &str, document: &[u8]) -> Result<Body, XmlError> {
    let mut reader = XmlReader::from_bytes(document)?;
    find_body(&mut reader)?;

    let expected = format!("{action}Response");
    loop {
        match reader.next()? {
            Event::Start(element) if local_name(&element) == expected => {
                return read_arguments(&mut reader).map(Body::Arguments);
            }
            Event::Start(element) if local_name(&element) == "Fault" => {
                return read_fault(&mut reader).map(Body::Fault);
            }
            // The SA2 puts a second envelope around a fault.
            Event::Start(element) if local_name(&element) == "Envelope" => {
                find_body(&mut reader)?;
            }
            // Another element, or the end of the body.
            Event::Start(_) | Event::End(_) => return Err(XmlError::Missing),
            _ => {}
        }
    }
}

fn find_body(reader: &mut XmlReader<'_>) -> Result<(), XmlError> {
    loop {
        if let Event::Start(element) = reader.next()?
            && local_name(&element) == "Body"
        {
            return Ok(());
        }
    }
}

/// Reads each element up to the end tag of the response.
fn read_arguments(reader: &mut XmlReader<'_>) -> Result<Arguments, XmlError> {
    let mut arguments = Vec::new();
    loop {
        match reader.next()? {
            Event::Start(element) => {
                arguments.push((local_name(&element), reader.read_text()?));
            }
            Event::End(_) => return Ok(Arguments(arguments)),
            _ => {}
        }
    }
}

/// Reads up to the end tag of the fault. The UPnP error can be at any depth.
fn read_fault(reader: &mut XmlReader<'_>) -> Result<Fault, XmlError> {
    let mut code = None;
    let mut description = DisplayText::default();
    let mut depth = 0_usize;
    loop {
        match reader.next()? {
            Event::Start(element) => match local_name(&element).as_str() {
                "errorCode" => code = reader.read_text()?.parse().ok(),
                "errorDescription" => description = DisplayText::new(&reader.read_text()?),
                _ => depth += 1,
            },
            Event::End(_) if depth == 0 => return Ok(Fault { code, description }),
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AV_TRANSPORT: &str = "urn:schemas-upnp-org:service:AVTransport:1";

    fn envelope(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>{body}</s:Body></s:Envelope>"#
        )
    }

    fn reply(status: u16, body: &str) -> Reply {
        Reply {
            status,
            body: body.into(),
        }
    }

    fn read_play(status: u16, body: &str) -> Result<Arguments, SoapError> {
        read_reply("Play", &reply(status, body))
    }

    /// The fault that dlna-rs sends, and most other devices.
    fn fault_body(code: &str, description: &str) -> String {
        envelope(&format!(
            r#"<s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{code}</errorCode><errorDescription>{description}</errorDescription></UPnPError></detail></s:Fault>"#
        ))
    }

    #[test]
    fn a_fault_in_a_second_envelope_is_read() {
        // What the SA2 sends for an empty next URI, with status 200.
        let body = "<s:Envelope xmlns:s=\"x\"><s:Body>\n<s:Envelope xmlns:s=\"x\">\n<s:Body>\n\
                    <s:Fault>\n<faultcode>s:Client</faultcode>\n<detail>\n<UPnPError>\n\
                    <errorCode>402</errorCode>\n<errorDescription>Invalid Argument\
                    </errorDescription>\n</UPnPError>\n</detail>\n</s:Fault>\n</s:Body>\n\
                    </s:Envelope>\n</s:Body> </s:Envelope>";
        assert_eq!(
            read_play(OK, body),
            Err(SoapError::Fault(Fault {
                code: Some(402),
                description: DisplayText::new("Invalid Argument"),
            }))
        );
    }

    #[test]
    fn a_request_has_the_action_and_its_arguments_in_order() {
        let request = build_request(AV_TRANSPORT, "Play", &[("InstanceID", "0"), ("Speed", "1")]);
        assert_eq!(
            request,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">"#,
                r#"<s:Body><u:Play xmlns:u="urn:schemas-upnp-org:service:AVTransport:1">"#,
                r#"<InstanceID>0</InstanceID><Speed>1</Speed></u:Play></s:Body></s:Envelope>"#,
            )
        );
    }

    #[test]
    fn a_value_cannot_add_xml_to_a_request() {
        let value = r#"</ObjectID><X a="1">&amp;'"#;
        let request = build_request(r#"urn:x" y="z"#, "Browse", &[("ObjectID", value)]);
        assert!(!request.contains("<X"));
        assert!(!request.contains(r#"y="z""#));

        // The other side reads back the same value.
        let mut reader = XmlReader::new(&request);
        while !matches!(reader.next().unwrap(), Event::Start(e) if local_name(&e) == "ObjectID") {}
        assert_eq!(reader.read_text().unwrap(), value);
    }

    #[test]
    fn arguments_are_read_by_name() {
        let body = envelope(
            r#"<u:PlayResponse xmlns:u="urn:x"><A>1 &amp; 2</A><B/><C></C>
            <D>&lt;DIDL-Lite&gt;&amp;amp;&lt;/DIDL-Lite&gt;</D><A>second</A></u:PlayResponse>"#,
        );
        let arguments = read_play(200, &body).unwrap();
        assert_eq!(arguments.get("A"), Some("1 & 2"));
        assert_eq!(arguments.get("B"), Some(""));
        assert_eq!(arguments.get("C"), Some(""));
        assert_eq!(arguments.get("D"), Some("<DIDL-Lite>&amp;</DIDL-Lite>"));
        assert_eq!(arguments.get("E"), None);
    }

    #[test]
    fn any_prefix_and_an_empty_response_are_accepted() {
        for body in [
            r#"<SOAP-ENV:Envelope xmlns:SOAP-ENV="x"><SOAP-ENV:Header><a>1</a></SOAP-ENV:Header><SOAP-ENV:Body><m:PlayResponse xmlns:m="urn:x"/></SOAP-ENV:Body></SOAP-ENV:Envelope>"#,
            "<Envelope><Body>\n<PlayResponse>\n</PlayResponse></Body></Envelope>",
        ] {
            assert_eq!(read_play(200, body), Ok(Arguments::default()));
        }
    }

    #[test]
    fn an_argument_with_elements_inside_does_not_hide_the_next_one() {
        // Some devices do not escape the metadata of a track.
        let body = envelope("<PlayResponse><M><item><t>x</t></item></M><N>1</N></PlayResponse>");
        assert_eq!(read_play(200, &body).unwrap().get("N"), Some("1"));
    }

    #[test]
    fn a_fault_has_its_code_and_a_clean_description() {
        let body = fault_body(" 701 ", "Transition &#27;[2Jnot available");
        let expected = Err(SoapError::Fault(Fault {
            code: Some(701),
            description: DisplayText::new("Transition [2Jnot available"),
        }));
        assert_eq!(read_play(500, &body), expected);
        // Some devices send a fault with the wrong status.
        assert_eq!(read_play(200, &body), expected);
    }

    #[test]
    fn a_fault_without_a_usable_code_is_still_a_fault() {
        let no_detail = envelope("<s:Fault><faultstring>x</faultstring></s:Fault>");
        for body in [
            no_detail,
            fault_body("", ""),
            fault_body("-1", ""),
            fault_body("99999999999", ""),
        ] {
            assert_eq!(
                read_play(500, &body),
                Err(SoapError::Fault(Fault {
                    code: None,
                    description: DisplayText::default(),
                }))
            );
        }
    }

    #[test]
    fn an_error_status_without_a_fault_is_a_status_error() {
        let response = envelope("<PlayResponse/>");
        for (status, body) in [
            (404, "<html><body>Not found</body></html>"),
            (302, ""),
            (500, "not XML"),
            (500, &response),
        ] {
            assert_eq!(read_play(status, body), Err(SoapError::Status(status)));
        }
    }

    #[test]
    fn a_body_that_is_not_the_reply_is_refused() {
        let other_action = envelope("<StopResponse/>");
        let empty = envelope("");
        let cut_off = envelope("<PlayResponse><A>1</A>").replace("</s:Body></s:Envelope>", "");
        let doctype = format!("<!DOCTYPE x>{}", envelope("<PlayResponse/>"));
        for (body, error) in [
            (other_action.as_str(), XmlError::Missing),
            (&empty, XmlError::Missing),
            (&cut_off, XmlError::Missing),
            ("", XmlError::Missing),
            (&doctype, XmlError::Doctype),
        ] {
            assert_eq!(
                read_play(200, body),
                Err(SoapError::BadReply(error)),
                "{body}"
            );
        }
    }
}
