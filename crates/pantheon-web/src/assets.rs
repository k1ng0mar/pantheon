//! The design host's sourcing: the search provider `web_search` uses, and
//! the bytes of the one file a person picked.
//!
//! The provider is built by [`crate::websearch::build_provider`] from the
//! session's `[websearch]` section, so the studio and the agent search the
//! same index with the same key, and a provider switch moves both. Nothing
//! here reads env or the vault: the runtime resolves the key and hands the
//! provider in, exactly as it does for `web_search`.
//!
//! A hit is a page, not a picture. The registry's providers return pages,
//! so this module never guesses an image out of one: the operator opens the
//! page and passes the image's own address to the design crate. A guessed
//! `og:image` would be an attribution this module cannot make.

use crate::websearch::{self, SearchOptions, SearchProvider};
use pantheon_design::assets_group::{Fetched, Found, Sourcing, MAX_RESULTS};
use pantheon_design::DesignError;
use std::sync::Arc;

/// `SearchProvider` plus one capped download, as the design crate's
/// [`Sourcing`] seam.
pub struct WebSourcing {
    provider: Arc<dyn SearchProvider>,
}

impl WebSourcing {
    pub fn new(provider: Arc<dyn SearchProvider>) -> Self {
        Self { provider }
    }
}

impl Sourcing for WebSourcing {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<Found>, DesignError> {
        let max_results = limit.clamp(1, MAX_RESULTS) as u8;
        let results = self
            .provider
            .search(
                query,
                &SearchOptions {
                    max_results,
                    ..Default::default()
                },
            )
            .map_err(|e| {
                DesignError::new(
                    "DESIGN_ASSET_SEARCH",
                    format!("{}: {e}", self.provider.name()),
                )
            })?;
        Ok(results
            .into_iter()
            .map(|r| Found {
                title: r.title,
                url: r.url,
                snippet: r.snippet,
            })
            .collect())
    }

    fn fetch(&self, url: &str, max_bytes: u64) -> Result<Fetched, DesignError> {
        let (content_type, bytes) = websearch::fetch_bytes(url, max_bytes).map_err(|e| {
            DesignError::new("DESIGN_ASSET_FETCH", format!("{url}: {e}"))
                .with_remediation("check the address: only a reachable image file can be kept")
        })?;
        Ok(Fetched {
            content_type,
            bytes,
        })
    }
}

/// What a host resolved from its own config, so both hosts build the
/// source the same way and give the same reason when it cannot be built.
pub struct SourcingConfig<'a> {
    /// `[websearch] enabled`: the feature's own master switch.
    pub enabled: bool,
    /// a `pantheon-web` registry id.
    pub provider: &'a str,
    /// the secret name the host resolved the key from, when it resolved
    /// nothing: the reason then names the name the operator can set.
    pub secret: Option<&'a str>,
    /// the provider's key, already resolved by the host and never logged.
    pub key: Option<String>,
    /// `[websearch.base_urls.<provider>]`, for this provider alone.
    pub base_url: Option<&'a str>,
}

/// Build the studio's source, or say exactly what is missing.
///
/// The reason is the tool's own: a studio with no source must never
/// search nothing and call it "no results". A keyed provider with no key
/// names the variable; a switched-off section names its switch.
pub fn sourcing(config: SourcingConfig<'_>) -> Result<Arc<dyn Sourcing>, String> {
    if !config.enabled {
        return Err(
            "web search is off: set [websearch] enabled = true to let the studio source assets"
                .to_string(),
        );
    }
    let provider = config.provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return Err("no [websearch] provider is configured".to_string());
    }
    let key = config
        .key
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let keyed = websearch::default_key_env(&provider).is_some();
    if keyed && key.is_none() {
        let name = config
            .secret
            .or_else(|| websearch::default_key_env(&provider))
            .unwrap_or("the provider's key variable");
        return Err(format!(
            "[websearch] provider {provider} needs a key: set {name} or store it in the OS keychain"
        ));
    }
    let built = websearch::build_provider(&provider, key, config.base_url)
        .map_err(|e| format!("[websearch] provider {provider}: {e}"))?;
    Ok(Arc::new(WebSourcing::new(built)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websearch::{SearchError, SearchOptions, SearchResult};

    struct Stub {
        hits: Vec<SearchResult>,
        seen: std::sync::Mutex<Vec<u8>>,
    }

    impl SearchProvider for Stub {
        fn name(&self) -> &str {
            "stub"
        }

        fn search(
            &self,
            _query: &str,
            opts: &SearchOptions,
        ) -> Result<Vec<SearchResult>, SearchError> {
            self.seen.lock().unwrap().push(opts.max_results);
            Ok(self.hits.clone())
        }
    }

    fn stub(hits: Vec<SearchResult>) -> Arc<Stub> {
        Arc::new(Stub {
            hits,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    #[test]
    fn a_hit_is_a_page_a_candidate_records_nothing_and_is_capped() {
        let provider = stub(vec![SearchResult {
            title: "A page".to_string(),
            url: "https://example.com/article".to_string(),
            snippet: "with pictures".to_string(),
            published: None,
            score: None,
        }]);
        let source = WebSourcing::new(provider.clone());
        let found = source.search("rooftop solar", 99).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, "https://example.com/article");
        // The cap is the design crate's, not the caller's: a request for
        // 99 hits asks the provider for the ceiling.
        assert_eq!(*provider.seen.lock().unwrap(), vec![MAX_RESULTS as u8]);
    }
}
