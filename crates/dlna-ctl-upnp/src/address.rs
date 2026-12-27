//! Which hosts this program may contact.
//!
//! A device on the LAN can put any URL in its replies. These functions decide
//! which of those URLs are acceptable. An [`HttpUrl`] exists only if its host
//! passed the policy, so code that takes one does not check it again.

use std::net::Ipv4Addr;

/// The longest URL that is accepted, in bytes. Real ones are far shorter.
const MAX_URL_LEN: usize = 2048;

const DEFAULT_PORT: u16 = 80;

/// The addresses that a URL may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressPolicy {
    /// `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`.
    PrivateLan,
    /// The same, and `127.0.0.0/8`. For tests against fake devices only. The
    /// program must never offer a way to select it.
    PrivateLanAndLoopback,
}

impl AddressPolicy {
    pub fn allows(self, address: Ipv4Addr) -> bool {
        match self {
            Self::PrivateLan => address.is_private(),
            Self::PrivateLanAndLoopback => address.is_private() || address.is_loopback(),
        }
    }
}

/// Why a URL was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlError {
    TooLong,
    /// It contains a space, a control character, a backslash or non-ASCII text.
    BadCharacter,
    /// It is not an `http://` URL.
    NotHttp,
    /// The host is a name, an IPv6 address or not a valid IPv4 address.
    HostNotIpv4,
    BadPort,
    /// The policy does not allow the address.
    AddressNotAllowed(Ipv4Addr),
    /// The URL must stay on one host, but it names another.
    DifferentHost {
        expected: Ipv4Addr,
        found: Ipv4Addr,
    },
}

/// An `http` URL whose host passed the [`AddressPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HttpUrl {
    text: String,
    host: Ipv4Addr,
    port: u16,
    /// The path and the query, as they go into an HTTP request.
    target: String,
}

impl HttpUrl {
    /// Accepts an absolute URL. Use this for a URL from the config.
    pub fn parse(text: &str, policy: AddressPolicy) -> Result<Self, UrlError> {
        let url = Self::split(text)?;
        if policy.allows(url.host) {
            Ok(url)
        } else {
            Err(UrlError::AddressNotAllowed(url.host))
        }
    }

    /// Accepts an absolute URL that names `host`.
    ///
    /// Use this for the `LOCATION` of a discovery reply, with the address that
    /// sent the reply, and for a track, with the address of the media server.
    pub fn parse_on_host(
        text: &str,
        host: Ipv4Addr,
        policy: AddressPolicy,
    ) -> Result<Self, UrlError> {
        Self::parse(text, policy)?.require_host(host)
    }

    /// Resolves a URL that a device description contains, such as a control
    /// URL. It can be absolute or relative, but it must stay on this host.
    ///
    /// The port can differ. `.` and `..` in the path are sent as they are.
    pub fn resolve(&self, reference: &str) -> Result<Self, UrlError> {
        check_text(reference)?;
        let authority = format!("http://{}:{}", self.host, self.port);
        let absolute = if has_scheme(reference) {
            reference.to_string()
        } else if reference.starts_with("//") {
            format!("http:{reference}")
        } else if reference.starts_with('/') {
            format!("{authority}{reference}")
        } else if reference.is_empty() {
            self.text.clone()
        } else {
            let path = self.target.split('?').next().unwrap_or("/");
            let kept = if reference.starts_with('?') {
                path
            } else {
                path.rsplit_once('/').map_or("", |(directory, _)| directory)
            };
            let separator = if reference.starts_with('?') { "" } else { "/" };
            format!("{authority}{kept}{separator}{reference}")
        };
        // This host already passed the policy, so the same host passes too.
        Self::split(&absolute)?.require_host(self.host)
    }

    /// The URL as it was given, byte for byte, but without a fragment.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn host(&self) -> Ipv4Addr {
        self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The path and the query. It always starts with `/`.
    pub fn target(&self) -> &str {
        &self.target
    }

    fn require_host(self, expected: Ipv4Addr) -> Result<Self, UrlError> {
        if self.host == expected {
            Ok(self)
        } else {
            Err(UrlError::DifferentHost {
                expected,
                found: self.host,
            })
        }
    }

    /// Reads the parts of a URL. It does not apply the policy, so it is private.
    fn split(text: &str) -> Result<Self, UrlError> {
        check_text(text)?;
        // A fragment is for the client only. Programs disagree on where the
        // host ends if there is one, so the amp must not get it either.
        let text = text.split('#').next().unwrap_or(text);
        let (scheme, rest) = text.split_once("://").ok_or(UrlError::NotHttp)?;
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(UrlError::NotHttp);
        }

        let authority_len = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(authority_len);

        // A user name ("name@host") stays in the host part, which then fails
        // to parse as an address.
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, parse_port(port)?),
            None => (authority, DEFAULT_PORT),
        };
        let host = host.parse().map_err(|_| UrlError::HostNotIpv4)?;

        let target = if target.starts_with('/') {
            target.to_string()
        } else {
            format!("/{target}")
        };
        Ok(Self {
            text: text.to_string(),
            host,
            port,
            target,
        })
    }
}

fn check_text(text: &str) -> Result<(), UrlError> {
    if text.len() > MAX_URL_LEN {
        return Err(UrlError::TooLong);
    }
    let is_allowed = |byte: u8| byte.is_ascii_graphic() && byte != b'\\';
    if text.bytes().all(is_allowed) {
        Ok(())
    } else {
        Err(UrlError::BadCharacter)
    }
}

/// True if a colon comes before any `/`, `?` or `#`, as in `https:` or `urn:`.
fn has_scheme(reference: &str) -> bool {
    reference
        .find([':', '/', '?', '#'])
        .is_some_and(|at| reference[at..].starts_with(':'))
}

fn parse_port(text: &str) -> Result<u16, UrlError> {
    // `u16::from_str` accepts a leading `+`, which is not valid here.
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    match text.parse() {
        Ok(port) if is_number && port != 0 => Ok(port),
        _ => Err(UrlError::BadPort),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AddressPolicy::{PrivateLan, PrivateLanAndLoopback};

    const DEVICE: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 20);

    fn device_url(target: &str) -> HttpUrl {
        HttpUrl::parse(&format!("http://192.168.1.20:49152{target}"), PrivateLan).unwrap()
    }

    #[test]
    fn the_amp_never_gets_a_fragment() {
        // Some old programs take the host after the `@`.
        let url = HttpUrl::parse("http://10.0.0.1#@evil.example/", PrivateLan).unwrap();
        assert_eq!(url.as_str(), "http://10.0.0.1");
        assert_eq!(url.target(), "/");
    }

    #[test]
    fn a_private_address_is_split_into_its_parts() {
        let url = HttpUrl::parse("http://192.168.1.20:49152/a/b.xml?x=1", PrivateLan).unwrap();
        assert_eq!(url.host(), DEVICE);
        assert_eq!(url.port(), 49152);
        assert_eq!(url.target(), "/a/b.xml?x=1");
    }

    #[test]
    fn port_and_path_are_optional() {
        for (text, target) in [
            ("http://10.0.0.1", "/"),
            ("http://10.0.0.1/", "/"),
            ("HTTP://10.0.0.1?x=1", "/?x=1"),
            ("http://10.0.0.1/a#part", "/a"),
        ] {
            let url = HttpUrl::parse(text, PrivateLan).unwrap();
            assert_eq!((url.port(), url.target()), (80, target), "{text}");
        }
    }

    #[test]
    fn the_text_is_kept_byte_for_byte() {
        // The shape of a dlna-rs track URL. The player compares it with the
        // `TrackURI` that the amp reports.
        for text in [
            "http://192.168.1.10:8200/item/albums$3ec0387b62228d00",
            "HTTP://192.168.1.10:80/%7Ea/../b?c=%20",
        ] {
            assert_eq!(HttpUrl::parse(text, PrivateLan).unwrap().as_str(), text);
        }
    }

    #[test]
    fn only_private_ranges_are_allowed() {
        for allowed in [
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
        ] {
            assert!(PrivateLan.allows(allowed.parse().unwrap()), "{allowed}");
        }
        for refused in [
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "8.8.8.8",
            "0.0.0.0",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "239.255.255.250",
            "255.255.255.255",
        ] {
            let address = refused.parse().unwrap();
            assert_eq!(
                HttpUrl::parse(&format!("http://{refused}/"), PrivateLan),
                Err(UrlError::AddressNotAllowed(address)),
            );
        }
    }

    #[test]
    fn the_test_policy_adds_loopback_and_nothing_else() {
        assert!(PrivateLanAndLoopback.allows(Ipv4Addr::LOCALHOST));
        assert!(PrivateLanAndLoopback.allows(DEVICE));
        assert!(!PrivateLanAndLoopback.allows(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(!PrivateLanAndLoopback.allows(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(!PrivateLanAndLoopback.allows(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn a_host_must_be_a_plain_ipv4_address() {
        for text in [
            "http://localhost/",
            "http://amp.local:80/",
            "http://192.168.1.20.example.com/",
            "http:///path",
            "http://",
            // Other ways to write an address, which some parsers accept.
            "http://3232235796/",
            "http://0xc0a80114/",
            "http://192.168.276/",
            "http://192.168.001.020/",
            "http://192.168.1.20./",
            // A user name must not hide the real host.
            "http://192.168.1.20@8.8.8.8/",
            "http://user@192.168.1.20/",
        ] {
            assert_eq!(
                HttpUrl::parse(text, PrivateLan),
                Err(UrlError::HostNotIpv4),
                "{text}"
            );
        }
        for text in [
            "http://[::1]/",
            "http://[fe80::1]:80/",
            "http://a:b@10.0.0.1/",
        ] {
            assert!(HttpUrl::parse(text, PrivateLan).is_err(), "{text}");
        }
    }

    #[test]
    fn other_schemes_are_refused() {
        for text in [
            "https://192.168.1.20/",
            "file:///etc/passwd",
            "ftp://192.168.1.20/",
            "http:/192.168.1.20/",
            "192.168.1.20/",
            "/path",
            "",
        ] {
            assert_eq!(
                HttpUrl::parse(text, PrivateLan),
                Err(UrlError::NotHttp),
                "{text}"
            );
        }
    }

    #[test]
    fn bad_ports_are_refused() {
        for port in ["", "0", "65536", "+80", "-1", "8o", "80:80"] {
            assert_eq!(
                HttpUrl::parse(&format!("http://10.0.0.1:{port}/"), PrivateLan),
                Err(UrlError::BadPort),
                "{port}"
            );
        }
    }

    #[test]
    fn characters_that_could_change_a_request_are_refused() {
        for text in [
            "http://10.0.0.1/a b",
            "http://10.0.0.1/a\r\nHost: x",
            "http://10.0.0.1/\0",
            "http://10.0.0.1/\u{1b}[2J",
            "http://10.0.0.1/é",
            "http://10.0.0.1\\@8.8.8.8/",
            " http://10.0.0.1/",
        ] {
            assert_eq!(
                HttpUrl::parse(text, PrivateLan),
                Err(UrlError::BadCharacter),
                "{text:?}"
            );
            assert_eq!(
                device_url("/").resolve(text),
                Err(UrlError::BadCharacter),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_length_limit_is_exact() {
        let start = "http://10.0.0.1/";
        let longest = format!("{start}{}", "a".repeat(MAX_URL_LEN - start.len()));
        assert!(HttpUrl::parse(&longest, PrivateLan).is_ok());
        assert_eq!(
            HttpUrl::parse(&format!("{longest}a"), PrivateLan),
            Err(UrlError::TooLong)
        );
        // Each part is short enough, but the result is not.
        let base = HttpUrl::parse(&longest, PrivateLan).unwrap();
        assert_eq!(base.resolve(&"b/".repeat(1020)), Err(UrlError::TooLong));
    }

    #[test]
    fn a_location_must_name_the_device_that_sent_it() {
        let parse = |text| HttpUrl::parse_on_host(text, DEVICE, PrivateLan);
        assert!(parse("http://192.168.1.20:49152/description.xml").is_ok());
        assert_eq!(
            parse("http://192.168.1.1/admin"),
            Err(UrlError::DifferentHost {
                expected: DEVICE,
                found: Ipv4Addr::new(192, 168, 1, 1),
            })
        );
    }

    #[test]
    fn a_public_sender_is_refused_even_if_the_location_matches() {
        let public = Ipv4Addr::new(8, 8, 8, 8);
        assert_eq!(
            HttpUrl::parse_on_host("http://8.8.8.8/", public, PrivateLan),
            Err(UrlError::AddressNotAllowed(public))
        );
    }

    #[test]
    fn a_control_url_resolves_against_the_description() {
        let base = device_url("/upnp/description.xml?v=1");
        for (reference, expected) in [
            (
                "/AVTransport/control",
                "http://192.168.1.20:49152/AVTransport/control",
            ),
            ("control", "http://192.168.1.20:49152/upnp/control"),
            (
                "av/control:1",
                "http://192.168.1.20:49152/upnp/av/control:1",
            ),
            (
                "?id=2",
                "http://192.168.1.20:49152/upnp/description.xml?id=2",
            ),
            ("", "http://192.168.1.20:49152/upnp/description.xml?v=1"),
            // The same host on another port is allowed.
            ("http://192.168.1.20:8080/c", "http://192.168.1.20:8080/c"),
            ("//192.168.1.20:8080/c", "http://192.168.1.20:8080/c"),
        ] {
            assert_eq!(base.resolve(reference).unwrap().as_str(), expected);
        }
        assert_eq!(
            device_url("").resolve("control").unwrap().target(),
            "/control"
        );
        // A slash in the query is not part of the path.
        assert_eq!(
            device_url("/a/b?c=/d/e").resolve("f").unwrap().target(),
            "/a/f"
        );
    }

    #[test]
    fn a_control_url_cannot_leave_the_host() {
        let base = device_url("/description.xml");
        for reference in [
            "http://192.168.1.1/x",
            "//192.168.1.1/x",
            "http://8.8.8.8/x",
        ] {
            assert!(
                matches!(base.resolve(reference), Err(UrlError::DifferentHost { .. })),
                "{reference}"
            );
        }
        for reference in ["https://192.168.1.20/", "urn:x", "javascript:x"] {
            assert_eq!(
                base.resolve(reference),
                Err(UrlError::NotHttp),
                "{reference}"
            );
        }
    }
}
