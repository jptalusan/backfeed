//! Discoverers, looked up by kind from a registry.
//!
//! Phase 2 adds `feed` and `hackernews` as one new struct each plus one line
//! in `Registry::new`.

mod listing;
mod sitemap;

pub use listing::ListingDiscoverer;
pub use sitemap::SitemapDiscoverer;

use crate::core::{Discoverer, DiscoveryKind};
use crate::fetch::Fetcher;
use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;

pub struct Registry {
    by_kind: HashMap<DiscoveryKind, Arc<dyn Discoverer>>,
}

impl Registry {
    pub fn new(fetcher: Fetcher) -> Self {
        let mut by_kind: HashMap<DiscoveryKind, Arc<dyn Discoverer>> = HashMap::new();
        by_kind.insert(
            DiscoveryKind::Sitemap,
            Arc::new(SitemapDiscoverer::new(fetcher.clone())),
        );
        by_kind.insert(
            DiscoveryKind::Listing,
            Arc::new(ListingDiscoverer::new(fetcher)),
        );
        Self { by_kind }
    }

    pub fn get(&self, kind: DiscoveryKind) -> Result<Arc<dyn Discoverer>> {
        self.by_kind
            .get(&kind)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no discoverer registered for `{kind}`"))
    }
}

/// Picks a strategy from the URL. Sitemap first, then listing.
pub async fn detect(fetcher: &Fetcher, url: &url::Url) -> DiscoveryKind {
    if sitemap::has_sitemap(fetcher, url).await {
        DiscoveryKind::Sitemap
    } else {
        DiscoveryKind::Listing
    }
}
