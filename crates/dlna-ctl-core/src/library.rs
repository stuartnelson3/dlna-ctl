//! The media server.

use std::sync::{Mutex, PoisonError};

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::content_directory::{BrowseError, ContentDirectory, Listing, Page};
use dlna_ctl_upnp::didl::ObjectId;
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
        let result = self.directory().await?.browse(container, start).await;
        if !is_unreachable(&result) {
            return result.map_err(LibraryError::Browse);
        }
        // The server can have started again, with another port.
        self.forget();
        let again = self.directory().await?.browse(container, start).await;
        again.map_err(LibraryError::Browse)
    }

    pub(crate) async fn all(&self, container: &ObjectId) -> Result<Listing, LibraryError> {
        let result = self
            .directory()
            .await?
            .browse_all(container, MAX_ENTRIES)
            .await;
        if !is_unreachable(&result) {
            return result.map_err(LibraryError::Browse);
        }
        self.forget();
        let again = self
            .directory()
            .await?
            .browse_all(container, MAX_ENTRIES)
            .await;
        again.map_err(LibraryError::Browse)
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

    fn forget(&self) {
        *self.lock() = None;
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
