//! The media server.

use std::sync::{Mutex, PoisonError};

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::content_directory::{BrowseError, ContentDirectory, Listing, Page};
use dlna_ctl_upnp::didl::{Object, ObjectId};
use dlna_ctl_upnp::pinned::PinnedError;
use dlna_ctl_upnp::service::ServiceError;
use dlna_ctl_upnp::soap::SoapError;

use crate::devices::{Finder, Pinned};
use crate::queue::MAX_ENTRIES;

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
    pinned: Pinned,
    directory: Mutex<Option<ContentDirectory>>,
}

impl Library {
    pub(crate) fn new(location: HttpUrl, finder: Finder) -> Self {
        Self {
            pinned: Pinned::new(location, "ContentDirectory", finder),
            directory: Mutex::default(),
        }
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
        let known = self.lock().clone();
        if let Some(directory) = known {
            return Ok(directory);
        }
        let description = self.pinned.find().await.map_err(LibraryError::NotFound)?;
        let directory = ContentDirectory::new(&description).map_err(LibraryError::Service)?;
        *self.lock() = Some(directory.clone());
        Ok(directory)
    }

    /// The server can have started again, with another port.
    async fn new_directory(&self) -> Result<ContentDirectory, LibraryError> {
        *self.lock() = None;
        self.directory().await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ContentDirectory>> {
        self.directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn is_unreachable<T>(result: &Result<T, BrowseError>) -> bool {
    matches!(result, Err(BrowseError::Soap(SoapError::Http(_))))
}
