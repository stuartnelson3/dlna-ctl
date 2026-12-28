//! A fake device for the tests of the typed clients.

use std::future::Future;
use std::net::Ipv4Addr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::address::{AddressPolicy, HttpUrl};
use crate::description::{Description, Service};
use crate::text::DisplayText;

/// A device with one service, version 1.
pub(crate) fn device_with(service: &str, control_url: HttpUrl) -> Description {
    Description {
        friendly_name: DisplayText::default(),
        model_name: DisplayText::default(),
        udn: None,
        services: vec![Service {
            service_type: format!("urn:schemas-upnp-org:service:{service}:1"),
            scpd_url: Ok(control_url.clone()),
            control_url: Ok(control_url),
        }],
    }
}

/// A device that answers one SOAP request with `body` in an envelope. The
/// future serves it and returns the request that arrived.
pub(crate) async fn reply_once(
    status: u16,
    body: &str,
) -> (HttpUrl, impl Future<Output = String> + use<>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/control");
    let url = HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap();

    let body = format!("<Envelope><Body>{body}</Body></Envelope>");
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let serve = async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"</s:Envelope>") {
            let count = stream.read_buf(&mut request).await.unwrap();
            assert_ne!(count, 0, "the request ended early");
        }
        stream.write_all(reply.as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap()
    };
    (url, serve)
}

/// A device that takes one connection for each reply, sends the reply as it is
/// and closes the connection. The future gives the requests that arrived.
pub(crate) async fn reply_in_turn(
    replies: Vec<Vec<u8>>,
) -> (HttpUrl, impl Future<Output = Vec<String>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/track");
    let url = HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap();
    let serve = async move {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            if request.starts_with(b"POST") {
                while !request.ends_with(b"</s:Envelope>") {
                    request.push(stream.read_u8().await.unwrap());
                }
            }
            requests.push(String::from_utf8(request).unwrap());
            // The client may close first.
            let _ = stream.write_all(&reply).await;
        }
        requests
    };
    (url, serve)
}
