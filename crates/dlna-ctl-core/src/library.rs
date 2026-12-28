//! The media server.

use std::sync::{Mutex, MutexGuard, PoisonError};

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::content_directory::{BrowseError, ContentDirectory, Listing, Page};
use dlna_ctl_upnp::didl::{Object, ObjectId};
use dlna_ctl_upnp::pinned::PinnedError;
use dlna_ctl_upnp::service::ServiceError;
use dlna_ctl_upnp::soap::SoapError;
use dlna_ctl_upnp::text::DisplayText;

use crate::devices::{Finder, Pinned};
use crate::queue::MAX_ENTRIES;
use crate::saved::ServerIdentity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryError {
    /// The media server does not answer.
    NotFound(PinnedError),
    Service(ServiceError),
    Browse(BrowseError),
    /// The program ends.
    Closed,
}

#[derive(Debug)]
pub(crate) struct Library {
    location: HttpUrl,
    pinned: Pinned,
    /// The server that answered last, with its `UDN`.
    found: Mutex<Option<(ContentDirectory, Option<DisplayText>)>>,
}

impl Library {
    pub(crate) fn new(location: HttpUrl, finder: Finder) -> Self {
        Self {
            location: location.clone(),
            pinned: Pinned::new(location, "ContentDirectory", finder),
            found: Mutex::default(),
        }
    }

    pub(crate) async fn identity(&self) -> Result<ServerIdentity, LibraryError> {
        let (_, udn) = self.server().await?;
        Ok(ServerIdentity {
            location: self.location.as_str().to_string(),
            udn: udn.map(|udn| udn.as_str().to_string()),
        })
    }

    pub(crate) async fn page(
        &self,
        container: &ObjectId,
        start: u32,
    ) -> Result<Page, LibraryError> {
        let mut result = self.directory().await?.browse(container, start).await;
        if is_unreachable(&result) {
            result = self.new_directory().await?.browse(container, start).await;
        }
        result.map_err(LibraryError::Browse)
    }

    pub(crate) async fn object(&self, id: &ObjectId) -> Result<Object, LibraryError> {
        let mut result = self.directory().await?.object(id).await;
        if is_unreachable(&result) {
            result = self.new_directory().await?.object(id).await;
        }
        result.map_err(LibraryError::Browse)
    }

    pub(crate) async fn all(&self, container: &ObjectId) -> Result<Listing, LibraryError> {
        let mut result = self
            .directory()
            .await?
            .browse_all(container, MAX_ENTRIES)
            .await;
        if is_unreachable(&result) {
            result = self
                .new_directory()
                .await?
                .browse_all(container, MAX_ENTRIES)
                .await;
        }
        result.map_err(LibraryError::Browse)
    }

    pub(crate) async fn search(&self, words: &[String]) -> Result<Listing, LibraryError> {
        let mut result = self.directory().await?.search_all(words, MAX_ENTRIES).await;
        if is_unreachable(&result) {
            let directory = self.new_directory().await?;
            result = directory.search_all(words, MAX_ENTRIES).await;
        }
        result.map_err(LibraryError::Browse)
    }

    async fn directory(&self) -> Result<ContentDirectory, LibraryError> {
        self.server().await.map(|(directory, _)| directory)
    }

    async fn server(&self) -> Result<(ContentDirectory, Option<DisplayText>), LibraryError> {
        let known = self.lock().clone();
        if let Some(server) = known {
            return Ok(server);
        }
        let description = self.pinned.find().await.map_err(LibraryError::NotFound)?;
        let directory = ContentDirectory::new(&description).map_err(LibraryError::Service)?;
        let server = (directory, description.udn);
        *self.lock() = Some(server.clone());
        Ok(server)
    }

    /// The server can have started again, with another port.
    async fn new_directory(&self) -> Result<ContentDirectory, LibraryError> {
        *self.lock() = None;
        self.directory().await
    }

    fn lock(&self) -> MutexGuard<'_, Option<(ContentDirectory, Option<DisplayText>)>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn is_unreachable<T>(result: &Result<T, BrowseError>) -> bool {
    matches!(result, Err(BrowseError::Soap(SoapError::Http(_))))
}
