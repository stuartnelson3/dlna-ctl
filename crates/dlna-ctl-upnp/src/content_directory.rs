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

/// The most text that all pages of one container may have together, in bytes.
/// A real page of 200 albums has about 60 KB.
const MAX_LISTING: usize = 64 * 1024 * 1024;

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

/// Everything in a container, up to a limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// In the order of the server. Do not sort them.
    pub objects: Vec<Object>,
    /// False if a limit left out some of the objects.
    pub is_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseError {
    Soap(SoapError),
    /// The reply has no list of objects.
    NoResult,
    /// The list is not valid.
    List(XmlError),
}

/// What a page contains.
#[derive(Debug, Clone, Copy)]
enum Question<'a> {
    Children(&'a ObjectId),
    /// In the language of `SearchCriteria`.
    Matches(&'a str),
}

impl ContentDirectory {
    pub fn new(server: &Description) -> Result<Self, ServiceError> {
        ServiceClient::new(server, "ContentDirectory").map(Self)
    }

    /// Gets up to [`PAGE_SIZE`] objects that are directly inside a container.
    /// `start` is how many objects to pass over.
    pub async fn browse(&self, container: &ObjectId, start: u32) -> Result<Page, BrowseError> {
        let reply = self
            .request_page(Question::Children(container), start)
            .await?;
        read_page(&reply, self.0.control_url())
    }

    /// Gets the objects that are directly inside a container, page by page.
    /// It stops after `max_objects`, whatever the server says.
    pub async fn browse_all(
        &self,
        container: &ObjectId,
        max_objects: usize,
    ) -> Result<Listing, BrowseError> {
        self.all_pages(Question::Children(container), max_objects)
            .await
    }

    async fn all_pages(
        &self,
        question: Question<'_>,
        max_objects: usize,
    ) -> Result<Listing, BrowseError> {
        let mut objects = Vec::new();
        let mut size = 0_usize;
        while let Ok(start) = u32::try_from(objects.len()) {
            let reply = self.request_page(question, start).await?;
            size = size.saturating_add(reply.get("Result").map_or(0, str::len));
            let page = read_page(&reply, self.0.control_url())?;
            // An empty page is the end, also if the total is larger.
            let is_empty = page.objects.is_empty();
            objects.extend(page.objects);
            let has_all = page
                .total
                .is_some_and(|total| usize::try_from(total).is_ok_and(|n| objects.len() >= n));
            if objects.len() <= max_objects && (is_empty || has_all) {
                return Ok(Listing {
                    objects,
                    is_complete: true,
                });
            }
            if objects.len() >= max_objects || size >= MAX_LISTING {
                break;
            }
        }
        objects.truncate(max_objects);
        Ok(Listing {
            objects,
            is_complete: false,
        })
    }

    /// Gets one object. An ID alone does not say whether it is a track or a
    /// container.
    pub async fn object(&self, id: &ObjectId) -> Result<Object, BrowseError> {
        let reply = self.request(id, "BrowseMetadata", 0, 0).await?;
        let page = read_page(&reply, self.0.control_url())?;
        page.objects.into_iter().next().ok_or(BrowseError::NoResult)
    }

    /// Finds the containers and tracks that have every word in the title, the
    /// artist or the album. A word can contain spaces. A server does not have
    /// to support this, and answers with a fault then.
    pub async fn search_all(
        &self,
        words: &[String],
        max_objects: usize,
    ) -> Result<Listing, BrowseError> {
        let criteria = criteria(words);
        self.all_pages(Question::Matches(&criteria), max_objects)
            .await
    }

    async fn request_page(
        &self,
        question: Question<'_>,
        start: u32,
    ) -> Result<Arguments, BrowseError> {
        match question {
            Question::Children(container) => {
                self.request(container, "BrowseDirectChildren", start, PAGE_SIZE)
                    .await
            }
            Question::Matches(criteria) => self
                .0
                .call(
                    "Search",
                    &[
                        ("ContainerID", ObjectId::root().as_str()),
                        ("SearchCriteria", criteria),
                        ("Filter", "*"),
                        ("StartingIndex", &start.to_string()),
                        ("RequestedCount", &PAGE_SIZE.to_string()),
                        ("SortCriteria", ""),
                    ],
                    Limits::BROWSE_PAGE,
                )
                .await
                .map_err(BrowseError::Soap),
        }
    }

    async fn request(
        &self,
        id: &ObjectId,
        flag: &str,
        start: u32,
        count: u32,
    ) -> Result<Arguments, BrowseError> {
        self.0
            .call(
                "Browse",
                &[
                    ("ObjectID", id.as_str()),
                    ("BrowseFlag", flag),
                    ("Filter", "*"),
                    ("StartingIndex", &start.to_string()),
                    ("RequestedCount", &count.to_string()),
                    // The order of the server is the only track order.
                    ("SortCriteria", ""),
                ],
                Limits::BROWSE_PAGE,
            )
            .await
            .map_err(BrowseError::Soap)
    }
}

fn criteria(words: &[String]) -> String {
    let words = words.iter().map(|word| {
        let word = word.replace('\\', r"\\").replace('"', "\\\"");
        format!(
            "(dc:title contains \"{word}\" or upnp:artist contains \"{word}\" \
             or upnp:album contains \"{word}\")"
        )
    });
    words.collect::<Vec<_>>().join(" and ")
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
    use crate::test_support::{device_with, reply_in_turn, reply_once};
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
    async fn one_object_is_requested_and_read() {
        let item = r#"<DIDL-Lite><item id="a$1"><title>One</title></item></DIDL-Lite>"#;
        let empty = "<DIDL-Lite/>";
        for (list, is_found) in [(item, true), (empty, false)] {
            let (url, server) = reply_once(200, &response(list, "1")).await;
            let client = ContentDirectory::new(&device_with("ContentDirectory", url)).unwrap();
            let id = ObjectId::new("a$1");
            let (request, object) = tokio::join!(server, client.object(&id));
            assert!(request.contains(concat!(
                "<ObjectID>a$1</ObjectID><BrowseFlag>BrowseMetadata</BrowseFlag>",
                "<Filter>*</Filter><StartingIndex>0</StartingIndex>",
                "<RequestedCount>0</RequestedCount>",
            )));
            match object {
                Ok(Object::Item(item)) => assert!(is_found && item.id == id),
                other => assert!(!is_found && other == Err(BrowseError::NoResult)),
            }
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

    /// Browses all of a container on a server that sends these pages. Each page
    /// has a number of objects and a total. Returns the start index of each
    /// request.
    async fn browse_all(
        pages: &[(usize, &str)],
        max_objects: usize,
    ) -> (Vec<String>, Result<Listing, BrowseError>) {
        let replies = pages
            .iter()
            .map(|(count, total)| {
                let list = r#"<container id="1"/>"#.repeat(*count);
                let body = response(&format!("<DIDL-Lite>{list}</DIDL-Lite>"), total);
                let body = format!("<Envelope><Body>{body}</Body></Envelope>");
                let length = body.len();
                format!("HTTP/1.1 200 X\r\nContent-Length: {length}\r\n\r\n{body}").into_bytes()
            })
            .collect();
        let (url, server) = reply_in_turn(replies).await;
        let client = ContentDirectory::new(&device_with("ContentDirectory", url)).unwrap();
        let container = ObjectId::new("0");
        let (requests, listing) = tokio::join!(server, client.browse_all(&container, max_objects));
        let starts = requests
            .iter()
            .map(|request| {
                let (_, rest) = request.split_once("<StartingIndex>").unwrap();
                rest.split_once('<').unwrap().0.to_string()
            })
            .collect();
        (starts, listing)
    }

    #[tokio::test]
    async fn all_pages_of_a_container_are_read() {
        for (pages, starts, count) in [
            (
                vec![(200, "450"), (200, "450"), (50, "450")],
                vec!["0", "200", "400"],
                450,
            ),
            // The server sends fewer than we ask for.
            (vec![(2, "3"), (1, "3")], vec!["0", "2"], 3),
            // Without a total, only an empty page is the end.
            (vec![(2, ""), (0, "")], vec!["0", "2"], 2),
            // The total is too large.
            (
                vec![(2, "4000000000"), (0, "4000000000")],
                vec!["0", "2"],
                2,
            ),
            (vec![(0, "0")], vec!["0"], 0),
            // Exactly as many as the limit below.
            (vec![(500, "1000"), (500, "1000")], vec!["0", "500"], 1000),
        ] {
            let (requests, listing) = browse_all(&pages, 1000).await;
            let listing = listing.unwrap();
            assert_eq!(requests, starts, "{pages:?}");
            assert_eq!(listing.objects.len(), count, "{pages:?}");
            assert!(listing.is_complete, "{pages:?}");
        }
    }

    #[test]
    fn each_word_must_be_in_one_of_three_places() {
        let words =
            |words: &[&str]| -> Vec<String> { words.iter().map(ToString::to_string).collect() };
        assert_eq!(
            criteria(&words(&["low tide", "x"])),
            "(dc:title contains \"low tide\" or upnp:artist contains \"low tide\" \
             or upnp:album contains \"low tide\") and \
             (dc:title contains \"x\" or upnp:artist contains \"x\" \
             or upnp:album contains \"x\")"
        );
        // A word cannot end its own quotes.
        let odd = criteria(&words(&[r#"a" or \"#]));
        assert!(odd.starts_with(r#"(dc:title contains "a\" or \\" or upnp"#));
    }

    #[tokio::test]
    async fn a_search_reads_all_pages_of_the_whole_library() {
        let page = |id: &str| {
            let list = format!(r#"<DIDL-Lite><container id="{id}"/></DIDL-Lite>"#);
            let body = response(&list, "2").replace("Browse", "Search");
            let body = format!("<Envelope><Body>{body}</Body></Envelope>");
            let length = body.len();
            format!("HTTP/1.1 200 X\r\nContent-Length: {length}\r\n\r\n{body}").into_bytes()
        };
        let (url, server) = reply_in_turn(vec![page("a"), page("b")]).await;
        let client = ContentDirectory::new(&device_with("ContentDirectory", url)).unwrap();
        let words = ["tide".to_string()];
        let (requests, found) = tokio::join!(server, client.search_all(&words, 10));
        assert_eq!(found.unwrap().objects.len(), 2);
        assert!(requests[0].contains("#Search\"\r\n"));
        assert!(requests[0].contains("<ContainerID>0</ContainerID><SearchCriteria>(dc:title"));
        assert!(requests[1].contains("<StartingIndex>1</StartingIndex>"));
    }

    #[tokio::test]
    async fn an_endless_container_ends_at_the_limit() {
        for pages in [
            vec![(4, "4000000000"), (4, "4000000000")],
            vec![(4, ""), (4, "")],
            // The server sends more than we ask for.
            vec![(300, "300")],
        ] {
            let (_, listing) = browse_all(&pages, 7).await;
            let listing = listing.unwrap();
            assert_eq!(listing.objects.len(), 7, "{pages:?}");
            assert!(!listing.is_complete, "{pages:?}");
        }
    }
}
