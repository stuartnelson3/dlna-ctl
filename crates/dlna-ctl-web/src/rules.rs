//! Which request gets an answer. These are pure functions.
//!
//! The main danger is a website on the internet, not a guest in the house. A
//! browser at home opens the website, and the website can then try to send
//! requests to a private address.

use std::net::Ipv4Addr;

use hyper::header::{CONTENT_TYPE, HOST, HeaderMap, HeaderName, ORIGIN};
use hyper::{Method, StatusCode, Uri};

use crate::config::Settings;
use crate::files::{self, File};

/// The names of this server, each with its port.
#[derive(Debug, Clone)]
pub struct Hosts(Vec<String>);

/// What the browser wants.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    File(&'static File),
    /// A request to the player.
    Request,
    /// The state of the player, and each change.
    Events,
}

/// Why a request gets no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The browser believes that it talks to someone else.
    WrongHost,
    /// Another website sent the request.
    WrongOrigin,
    NotFound,
    /// The one that is allowed.
    WrongMethod(&'static str),
    /// A browser asks the server before it lets another website send JSON. It
    /// does not ask for text or a form.
    NotJson,
}

impl Refusal {
    pub fn status(self) -> StatusCode {
        match self {
            Self::WrongHost => StatusCode::MISDIRECTED_REQUEST,
            Self::WrongOrigin => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::WrongMethod(_) => StatusCode::METHOD_NOT_ALLOWED,
            Self::NotJson => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::WrongHost => {
                "This name is not one of this server. Use its address, or add the name to web.toml."
            }
            Self::WrongOrigin => "Another website cannot use this server.",
            Self::NotFound => "There is nothing here.",
            Self::WrongMethod(_) => "This method does not work here.",
            Self::NotJson => "The content type must be application/json.",
        }
    }
}

impl Hosts {
    pub fn new(settings: &Settings, port: u16) -> Self {
        let address = settings.address.to_string();
        let names = std::iter::once(&address).chain(&settings.names);
        Self(names.map(|name| format!("{name}:{port}")).collect())
    }

    /// Every request goes through this, whatever it asks for.
    pub fn check(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<Route, Refusal> {
        let host = only(headers, &HOST).ok_or(Refusal::WrongHost)?;
        let is_known = self.0.iter().any(|known| known.eq_ignore_ascii_case(host));
        // A request can also have the host in its first line.
        let is_same = uri
            .authority()
            .is_none_or(|authority| authority.as_str().eq_ignore_ascii_case(host));
        if !is_known || !is_same {
            return Err(Refusal::WrongHost);
        }
        // A browser adds this if another website sends the request. It also
        // adds it for the page itself, but not always.
        let is_other = |origin: &str| {
            origin
                .strip_prefix("http://")
                .is_none_or(|origin| !origin.eq_ignore_ascii_case(host))
        };
        if headers.contains_key(ORIGIN) && only(headers, &ORIGIN).is_none_or(is_other) {
            return Err(Refusal::WrongOrigin);
        }
        let (route, allowed) = match uri.path() {
            "/request" => (Route::Request, Method::POST),
            "/events" => (Route::Events, Method::GET),
            path => {
                let file = files::find(path).ok_or(Refusal::NotFound)?;
                (Route::File(file), Method::GET)
            }
        };
        if *method != allowed {
            let allowed = if allowed == Method::GET {
                "GET"
            } else {
                "POST"
            };
            return Err(Refusal::WrongMethod(allowed));
        }
        if route == Route::Request && !only(headers, &CONTENT_TYPE).is_some_and(is_json) {
            return Err(Refusal::NotJson);
        }
        Ok(route)
    }
}

/// The value, if there is exactly one. Two different ones would let the
/// browser and this program see different things.
fn only<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn is_json(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or_default();
    kind.trim().eq_ignore_ascii_case("application/json")
}

/// What the browser lets the page do. Titles come from strangers, so this is
/// the second line of defence if one of them ever became a part of the page.
/// The covers come from the media server.
pub fn page_policy(media_server: Option<Ipv4Addr>) -> String {
    let covers = media_server.map_or(String::new(), |host| format!(" http://{host}:*"));
    format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
         img-src 'self'{covers}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Network;
    use proptest::prelude::*;

    const HERE: &str = "192.168.1.10:8203";

    fn hosts() -> Hosts {
        let settings = Settings {
            address: Ipv4Addr::new(192, 168, 1, 10),
            port: 8203,
            names: vec!["music.local".to_string()],
            network: Network::Lan,
        };
        Hosts::new(&settings, settings.port)
    }

    fn check(method: &str, uri: &str, headers: &[(&str, &str)]) -> Result<Route, Refusal> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let name: HeaderName = name.parse().unwrap();
            map.append(name, value.parse().unwrap());
        }
        hosts().check(&method.parse().unwrap(), &uri.parse().unwrap(), &map)
    }

    #[test]
    fn the_page_can_do_what_it_needs() {
        let page = files::find("/").unwrap();
        for host in [HERE, "music.local:8203", "Music.LOCAL:8203"] {
            let get = |path| check("GET", path, &[("host", host)]);
            assert_eq!(get("/"), Ok(Route::File(page)));
            assert_eq!(get("/events"), Ok(Route::Events));
            let origin = format!("http://{host}");
            for json in ["application/json", "Application/JSON; charset=utf-8"] {
                let headers = [("host", host), ("origin", &origin), ("content-type", json)];
                assert_eq!(check("POST", "/request", &headers), Ok(Route::Request));
            }
        }
    }

    /// A website can give its own name the address of this server. The browser
    /// then sends that name.
    #[test]
    fn a_wrong_host_gets_nothing() {
        for host in [
            "evil.example:8203",
            "192.168.1.10",
            "192.168.1.10:80",
            "192.168.1.11:8203",
            "music.local",
            "music.local:8203.evil.example",
            "music.local.:8203",
            "x@192.168.1.10:8203",
            "192.168.1.10:8203 ",
            "",
        ] {
            for path in ["/", "/events", "/nothing"] {
                let result = check("GET", path, &[("host", host)]);
                assert_eq!(result, Err(Refusal::WrongHost), "{host:?} {path}");
            }
            let headers = [("host", host), ("content-type", "application/json")];
            let result = check("POST", "/request", &headers);
            assert_eq!(result, Err(Refusal::WrongHost), "{host:?}");
        }
        assert_eq!(check("GET", "/", &[]), Err(Refusal::WrongHost));
        let two = [("host", HERE), ("host", "evil.example:8203")];
        assert_eq!(check("GET", "/", &two), Err(Refusal::WrongHost));
        // The first line of the request names another host.
        let full = check("GET", "http://evil.example:8203/", &[("host", HERE)]);
        assert_eq!(full, Err(Refusal::WrongHost));
        assert!(check("GET", &format!("http://{HERE}/"), &[("host", HERE)]).is_ok());
    }

    #[test]
    fn another_website_gets_nothing() {
        for origin in [
            "http://evil.example",
            "null",
            "",
            "https://192.168.1.10:8203",
            "http://192.168.1.10",
            "http://192.168.1.10:8203/",
            "http://music.local:8203",
            "http://192.168.1.10:8203.evil.example",
        ] {
            for (method, path) in [("GET", "/"), ("GET", "/events"), ("POST", "/request")] {
                let headers = [
                    ("host", HERE),
                    ("origin", origin),
                    ("content-type", "application/json"),
                ];
                let result = check(method, path, &headers);
                assert_eq!(result, Err(Refusal::WrongOrigin), "{origin:?} {path}");
            }
        }
        let here = format!("http://{HERE}");
        let two = [("host", HERE), ("origin", &here), ("origin", "null")];
        assert_eq!(check("GET", "/", &two), Err(Refusal::WrongOrigin));
    }

    /// A website can send these without a question to this server.
    #[test]
    fn only_json_reaches_the_player() {
        for kind in [
            "text/plain",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
            "text/plain; application/json",
            "application/jsonp",
            "",
        ] {
            let headers = [("host", HERE), ("content-type", kind)];
            let result = check("POST", "/request", &headers);
            assert_eq!(result, Err(Refusal::NotJson), "{kind:?}");
        }
        let none = check("POST", "/request", &[("host", HERE)]);
        assert_eq!(none, Err(Refusal::NotJson));
    }

    #[test]
    fn other_methods_and_paths_get_nothing() {
        for method in ["OPTIONS", "HEAD", "PUT", "DELETE", "GET", "CONNECT"] {
            let result = check(method, "/request", &[("host", HERE)]);
            assert_eq!(result, Err(Refusal::WrongMethod("POST")), "{method}");
        }
        for path in ["/", "/events"] {
            let result = check("POST", path, &[("host", HERE)]);
            assert_eq!(result, Err(Refusal::WrongMethod("GET")), "{path}");
        }
        for path in [
            "/../etc/passwd",
            "//",
            "/index.html",
            "/%2e%2e/",
            "/events/",
        ] {
            let result = check("GET", path, &[("host", HERE)]);
            assert_eq!(result, Err(Refusal::NotFound), "{path}");
        }
    }

    #[test]
    fn the_policy_names_the_media_server() {
        let policy = page_policy(Some(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(policy.contains("img-src 'self' http://10.0.0.1:*;"));
        assert!(page_policy(None).contains("img-src 'self';"));
        assert!(!policy.contains("unsafe"));
    }

    proptest! {
        /// Nothing passes that is not one of the two names with the port.
        #[test]
        fn no_other_host_passes(host in "[ -~]{0,40}") {
            let is_known = [HERE, "music.local:8203"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(host.trim()));
            prop_assume!(!is_known);
            let result = check("GET", "/events", &[("host", &host)]);
            prop_assert_eq!(result, Err(Refusal::WrongHost));
        }
    }
}
