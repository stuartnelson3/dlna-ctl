//! ContentDirectory: the library of a media server.

use crate::address::HttpUrl;
use crate::description::Description;
use crate::didl::{self, Object, ObjectId};
use crate::http::Limits;
use crate::service::{ServiceClient, ServiceError};
use crate::soap::{Arguments, SoapError};
use crate::time;
use crate::xml::XmlError;

/// How many objects to ask for at a time. Without a limit, the server sends
/// everything in the container.
pub const PAGE_SIZE: u32 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentDirectory(ServiceClient);

/// A part of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// In the order of the server. Do not sort them.
    pub objects: Vec<Object>,
    /// How many objects the container has. `None` if the server does not know.
    /// This is a claim, so do not reserve memory for it.
    pub total: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseError {
    Soap(SoapError),
    /// The reply has no list of objects.
    NoResult,
    /// The list is not valid.
    List(XmlError),
}

impl ContentDirectory {
    pub fn new(server: &Description) -> Result<Self, ServiceError> {
        ServiceClient::new(server, "ContentDirectory").map(Self)
    }

    /// Gets up to [`PAGE_SIZE`] objects that are directly inside a container.
    /// `start` is how many objects to pass over.
    pub async fn browse(&self, container: &ObjectId, start: u32) -> Result<Page, BrowseError> {
        let reply = self
            .0
            .call(
                "Browse",
                &[
                    ("ObjectID", container.as_str()),
                    ("BrowseFlag", "BrowseDirectChildren"),
                    ("Filter", "*"),
                    ("StartingIndex", &start.to_string()),
                    ("RequestedCount", &PAGE_SIZE.to_string()),
                    // The order of the server is the only track order.
                    ("SortCriteria", ""),
                ],
                Limits::BROWSE_PAGE,
            )
            .await
            .map_err(BrowseError::Soap)?;
        read_page(&reply, self.0.control_url())
    }
}

fn read_page(reply: &Arguments, server: &HttpUrl) -> Result<Page, BrowseError> {
    let list = reply.get("Result").ok_or(BrowseError::NoResult)?;
    let objects = didl::parse(list, server).map_err(BrowseError::List)?;
    // Zero means "unknown", unless the container is empty.
    let total = reply
        .get("TotalMatches")
        .and_then(time::number)
        .filter(|total| *total > 0 || objects.is_empty());
    Ok(Page { objects, total })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soap::Fault;
    use crate::test_support::{device_with, reply_once};
    use crate::text::DisplayText;

    fn response(result: &str, total: &str) -> String {
        let result = quick_xml::escape::escape(result);
        format!(
            "<BrowseResponse><Result>{result}</Result><NumberReturned>1</NumberReturned>\
             <TotalMatches>{total}</TotalMatches><UpdateID>1</UpdateID></BrowseResponse>"
        )
    }

    /// Browses `container` on a server that sends `body`. Returns the request
    /// and the result.
    async fn browse(
        container: &str,
        start: u32,
        status: u16,
        body: &str,
    ) -> (String, Result<Page, BrowseError>) {
        let (url, server) = reply_once(status, body).await;
        let client = ContentDirectory::new(&device_with("ContentDirectory", url)).unwrap();
        let container = ObjectId::new(container);
        tokio::join!(server, client.browse(&container, start))
    }

    #[tokio::test]
    async fn a_page_is_requested_and_read() {
        let list =
            r#"<DIDL-Lite><container id="a$1"><title>Q &amp; A</title></container></DIDL-Lite>"#;
        let (request, page) = browse("al<b>&ums$0", 400, 200, &response(list, "1028")).await;

        assert!(request.contains("#Browse\"\r\n"));
        assert!(request.contains(concat!(
            "<ObjectID>al&lt;b&gt;&amp;ums$0</ObjectID>",
            "<BrowseFlag>BrowseDirectChildren</BrowseFlag><Filter>*</Filter>",
            "<StartingIndex>400</StartingIndex><RequestedCount>200</RequestedCount>",
            "<SortCriteria></SortCriteria>",
        )));

        let page = page.unwrap();
        assert_eq!(page.total, Some(1028));
        match page.objects.as_slice() {
            [Object::Container(container)] => {
                assert_eq!(container.id, ObjectId::new("a$1"));
                assert_eq!(container.title.as_str(), "Q & A");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn the_total_is_missing_if_the_server_does_not_know_it() {
        let one = r#"<DIDL-Lite><container id="1"/></DIDL-Lite>"#;
        for (list, total, expected) in [
            (one, "0", None),
            (one, "", None),
            (one, "-1", None),
            ("<DIDL-Lite/>", "0", Some(0)),
        ] {
            let page = browse("0", 0, 200, &response(list, total)).await.1;
            assert_eq!(page.unwrap().total, expected, "{total:?}");
        }
    }

    #[tokio::test]
    async fn an_unknown_container_is_a_fault() {
        let body = "<Fault><detail><errorCode>701</errorCode>\
                    <errorDescription>No Such Object</errorDescription></detail></Fault>";
        let fault = Fault {
            code: Some(701),
            description: DisplayText::new("No Such Object"),
        };
        assert_eq!(
            browse("x", 0, 500, body).await.1,
            Err(BrowseError::Soap(SoapError::Fault(fault)))
        );
    }

    #[tokio::test]
    async fn a_reply_without_a_valid_list_is_an_error() {
        assert_eq!(
            browse("0", 0, 200, "<BrowseResponse/>").await.1,
            Err(BrowseError::NoResult)
        );
        assert_eq!(
            browse("0", 0, 200, &response("not a list", "1")).await.1,
            Err(BrowseError::List(XmlError::Missing))
        );
    }
}
