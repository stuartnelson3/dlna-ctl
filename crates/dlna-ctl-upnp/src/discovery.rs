//! Discovery: ask the LAN which media servers and renderers it has.
//!
//! This opens one UDP socket, sends a search, reads replies for a short time
//! and closes the socket. It never listens for announcements.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::address::{AddressPolicy, HttpUrl, UrlError};

const MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

/// The longest reply that is read, in bytes.
const MAX_REPLY: usize = 2048;

/// The most devices that one search returns.
const MAX_DEVICES: usize = 64;

/// A device waits for a random time up to this many seconds before it replies.
const MAX_DELAY_SECONDS: u8 = 1;

/// UDP can lose a packet, so each search goes out twice.
const REPEAT_AFTER: Duration = Duration::from_millis(500);

const SEARCH_TARGETS: [&str; 2] = [
    "urn:schemas-upnp-org:device:MediaServer:1",
    "urn:schemas-upnp-org:device:MediaRenderer:1",
];

/// Why a reply was ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyError {
    TooLong,
    /// It is not a successful reply to a search.
    NotAReply,
    NoLocation,
    Location(UrlError),
}

/// Finds the description URLs of the servers and renderers on the LAN.
///
/// `interface` is the address of the network interface to use. Without it, the
/// system chooses one, which can be wrong when a VPN or Docker is active. The
/// search takes the whole of `duration`.
pub async fn search(
    interface: Option<Ipv4Addr>,
    duration: Duration,
    policy: AddressPolicy,
) -> io::Result<Vec<HttpUrl>> {
    search_at(MULTICAST, interface, duration, policy).await
}

/// The IPv4 address of the interface with this name, such as `eth0`.
pub fn interface_address(name: &str) -> io::Result<Option<Ipv4Addr>> {
    let address = if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|interface| interface.name == name)
        .find_map(|interface| match interface.ip() {
            IpAddr::V4(address) => Some(address),
            IpAddr::V6(_) => None,
        });
    Ok(address)
}

async fn search_at(
    destination: SocketAddrV4,
    interface: Option<Ipv4Addr>,
    duration: Duration,
    policy: AddressPolicy,
) -> io::Result<Vec<HttpUrl>> {
    let socket = open_socket(interface)?;
    let start = Instant::now();
    let send = async {
        send_searches(&socket, destination).await?;
        sleep_until(start + REPEAT_AFTER).await;
        send_searches(&socket, destination).await?;
        std::future::pending().await
    };
    let receive = async {
        let mut found = Vec::new();
        while found.len() < MAX_DEVICES {
            let Ok(datagram) = timeout_at(start + duration, receive_one(&socket)).await else {
                break;
            };
            let (reply, sender) = datagram?;
            // Ignore a bad reply. Any device can send one.
            if let Ok(location) = read_reply(&reply, sender, policy)
                && !found.contains(&location)
            {
                found.push(location);
            }
        }
        Ok(found)
    };
    tokio::select! {
        failed = send => failed,
        found = receive => found,
    }
}

fn open_socket(interface: Option<Ipv4Addr>) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let local = interface.unwrap_or(Ipv4Addr::UNSPECIFIED);
    socket.bind(&SocketAddrV4::new(local, 0).into())?;
    if let Some(interface) = interface {
        socket.set_multicast_if_v4(&interface)?;
    }
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

async fn send_searches(socket: &UdpSocket, destination: SocketAddrV4) -> io::Result<()> {
    for target in SEARCH_TARGETS {
        let message = search_message(target);
        socket.send_to(message.as_bytes(), destination).await?;
    }
    Ok(())
}

fn search_message(target: &str) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: {MULTICAST}\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: {MAX_DELAY_SECONDS}\r\n\
         ST: {target}\r\n\
         \r\n"
    )
}

/// Receives one packet. One byte more than the limit shows that a packet was
/// too long, because the system drops the rest of it.
async fn receive_one(socket: &UdpSocket) -> io::Result<(Vec<u8>, Ipv4Addr)> {
    let mut buffer = vec![0; MAX_REPLY + 1];
    loop {
        let (length, sender) = socket.recv_from(&mut buffer).await?;
        if let SocketAddr::V4(sender) = sender {
            buffer.truncate(length);
            return Ok((buffer, *sender.ip()));
        }
    }
}

/// Reads the `LOCATION` of a reply. It must name the device that sent it.
pub(crate) fn read_reply(
    reply: &[u8],
    sender: Ipv4Addr,
    policy: AddressPolicy,
) -> Result<HttpUrl, ReplyError> {
    if reply.len() > MAX_REPLY {
        return Err(ReplyError::TooLong);
    }
    // A bad byte in another header must not hide the location. In the location
    // itself, the replacement character is refused.
    let text = String::from_utf8_lossy(reply);
    let mut lines = text.lines();

    let mut status_line = lines.next().unwrap_or_default().split_whitespace();
    let is_http = status_line
        .next()
        .is_some_and(|version| version.starts_with("HTTP/1."));
    let is_success = status_line.next() == Some("200");
    if !(is_http && is_success) {
        return Err(ReplyError::NotAReply);
    }

    let location = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("location"))
        .map(|(_, value)| value.trim())
        .ok_or(ReplyError::NoLocation)?;
    HttpUrl::parse_on_host(location, sender, policy).map_err(ReplyError::Location)
}

#[cfg(test)]
mod tests {
    use super::*;
    use AddressPolicy::{PrivateLan, PrivateLanAndLoopback};

    const SENDER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 20);

    fn reply(location: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nEXT:\r\n\
             LOCATION: {location}\r\nST: x\r\nUSN: uuid:x::y\r\n\r\n"
        )
    }

    fn read(reply: impl AsRef<[u8]>) -> Result<HttpUrl, ReplyError> {
        read_reply(reply.as_ref(), SENDER, PrivateLan)
    }

    #[test]
    fn a_search_has_the_required_headers() {
        assert_eq!(
            search_message("urn:x"),
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n\
             MAN: \"ssdp:discover\"\r\nMX: 1\r\nST: urn:x\r\n\r\n"
        );
    }

    #[test]
    fn the_location_is_read_in_any_form() {
        let url = "http://192.168.1.20:49152/description.xml";
        for text in [
            reply(url),
            reply(url).replace("LOCATION: ", "Location:"),
            reply(url).replace("LOCATION: ", "location :  "),
            reply(url).replace("\r\n", "\n"),
            format!("HTTP/1.0 200\r\nLOCATION: {url}"),
        ] {
            assert_eq!(read(&text).unwrap().as_str(), url, "{text:?}");
        }
    }

    #[test]
    fn a_bad_byte_in_another_header_does_not_hide_the_location() {
        let mut bytes = b"HTTP/1.1 200 OK\r\nSERVER: caf\xe9\r\n".to_vec();
        bytes.extend_from_slice(b"LOCATION: http://192.168.1.20/\r\n\r\n");
        assert!(read(&bytes).is_ok());
    }

    #[test]
    fn a_location_on_another_host_is_refused() {
        assert_eq!(
            read(reply("http://192.168.1.1/admin")),
            Err(ReplyError::Location(UrlError::DifferentHost {
                expected: SENDER,
                found: Ipv4Addr::new(192, 168, 1, 1),
            }))
        );
    }

    #[test]
    fn other_packets_are_refused() {
        let notify = "NOTIFY * HTTP/1.1\r\nLOCATION: http://192.168.1.20/\r\n\r\n";
        let error = "HTTP/1.1 404 Not Found\r\nLOCATION: http://192.168.1.20/\r\n\r\n";
        for packet in [notify, error, "", "\r\n", "HTTP/1.1"] {
            assert_eq!(read(packet), Err(ReplyError::NotAReply), "{packet:?}");
        }
        for packet in [
            "HTTP/1.1 200 OK\r\n\r\n",
            // After the headers end, nothing counts.
            "HTTP/1.1 200 OK\r\n\r\nLOCATION: http://192.168.1.20/\r\n",
        ] {
            assert_eq!(read(packet), Err(ReplyError::NoLocation), "{packet:?}");
        }
    }

    #[test]
    fn the_length_limit_is_exact() {
        let start = reply("http://192.168.1.20/");
        let fits = format!("{start}{}", " ".repeat(MAX_REPLY - start.len()));
        assert!(read(&fits).is_ok());
        assert_eq!(read(format!("{fits} ")), Err(ReplyError::TooLong));
    }

    #[test]
    fn an_interface_is_found_by_its_name() {
        // The loopback interface is `lo` on Linux and `lo0` on macOS.
        let loopback = if_addrs::get_if_addrs()
            .unwrap()
            .into_iter()
            .find(|interface| interface.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST))
            .unwrap();
        assert_eq!(
            interface_address(&loopback.name).unwrap(),
            Some(Ipv4Addr::LOCALHOST)
        );
        assert_eq!(interface_address("no-such-interface").unwrap(), None);
    }

    /// Runs a search against a fake network that sends `replies` for the first
    /// message it gets. Returns the result and all messages of the search.
    async fn search_fake(replies: Vec<String>, duration: Duration) -> (Vec<HttpUrl>, Vec<String>) {
        let network = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let SocketAddr::V4(destination) = network.local_addr().unwrap() else {
            unreachable!();
        };
        let mut messages = Vec::new();
        let answer = async {
            loop {
                let mut buffer = [0; 1024];
                let (length, sender) = network.recv_from(&mut buffer).await.unwrap();
                if messages.is_empty() {
                    for reply in &replies {
                        network.send_to(reply.as_bytes(), sender).await.unwrap();
                    }
                }
                messages.push(String::from_utf8(buffer[..length].to_vec()).unwrap());
            }
        };
        let interface = Some(Ipv4Addr::LOCALHOST);
        let search = search_at(destination, interface, duration, PrivateLanAndLoopback);
        let found = tokio::select! {
            found = search => found.unwrap(),
            () = answer => unreachable!(),
        };
        (found, messages)
    }

    #[tokio::test]
    async fn a_search_returns_each_good_location_once() {
        let replies = vec![
            reply("http://127.0.0.1:1/a"),
            "garbage".to_string(),
            reply("http://127.0.0.1:2/b"),
            reply("http://127.0.0.1:1/a"),
            reply("http://192.168.1.1/other-host"),
        ];
        let (found, messages) = search_fake(replies, Duration::from_millis(700)).await;
        let found: Vec<_> = found.iter().map(HttpUrl::as_str).collect();
        assert_eq!(found, ["http://127.0.0.1:1/a", "http://127.0.0.1:2/b"]);

        // Each target goes out twice.
        for target in SEARCH_TARGETS {
            let count = messages.iter().filter(|m| m.contains(target)).count();
            assert_eq!(count, 2, "{target}");
        }
    }

    #[tokio::test]
    async fn a_search_stops_at_the_device_limit() {
        let replies = (0..MAX_DEVICES + 10)
            .map(|n| reply(&format!("http://127.0.0.1/{n}")))
            .collect();
        // The limit ends the search long before the time does.
        let search = search_fake(replies, Duration::from_secs(60));
        let (found, _) = tokio::time::timeout(Duration::from_secs(5), search)
            .await
            .unwrap();
        assert_eq!(found.len(), MAX_DEVICES);
    }

    #[tokio::test]
    async fn a_silent_network_gives_an_empty_result() {
        let (found, _) = search_fake(Vec::new(), Duration::from_millis(50)).await;
        assert!(found.is_empty());
    }
}
