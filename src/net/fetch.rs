//! HTTP with a fallback for blocked hosts. Every request goes out directly
//! first; if that fails, it is retried through an embedded dpi-proxy, which
//! splits the TLS handshake so ISP deep packet inspection does not recognise
//! the host (Steam's are commonly blocked). The proxy only listens on
//! 127.0.0.1, starts on the first fallback, and stops when the `Fetcher` is
//! dropped.

use std::path::Path;

use anyhow::{Context, Result};
use dpi_proxy::{BypassConfig, Proxy};
use tokio::sync::OnceCell;
use tracing::info;

use crate::net::download::{self, TooLarge};

/// Builds the same request for either HTTP client.
type Build<'a> = &'a (dyn Fn(&reqwest::Client) -> reqwest::RequestBuilder + Send + Sync);

/// HTTP client with an on-demand local proxy fallback.
pub struct Fetcher {
    /// Client used for the first attempt.
    direct: reqwest::Client,
    /// Lazily initialized proxy and its client.
    proxied: OnceCell<(Proxy, reqwest::Client)>,
}

impl Fetcher {
    /// Create a fetcher with the shared HTTP settings.
    pub fn new() -> Result<Self> {
        Ok(Self {
            direct: download::client()?,
            proxied: OnceCell::new(),
        })
    }

    /// Start the proxy if necessary and return its HTTP client.
    async fn proxied(&self) -> Result<&reqwest::Client> {
        let (_, client) = self
            .proxied
            .get_or_try_init(|| async {
                let proxy = Proxy::bind("127.0.0.1:0", BypassConfig::default()).await?;
                let client = download::builder()
                    .proxy(reqwest::Proxy::all(proxy.url())?)
                    .build()?;
                info!("Started dpi-proxy on {}.", proxy.local_addr());
                anyhow::Ok((proxy, client))
            })
            .await
            .context("could not start the embedded dpi-proxy")?;
        Ok(client)
    }

    /// Send the request `build` makes, direct first, then through dpi-proxy.
    /// A non-2xx status counts as a failure.
    pub async fn send(&self, build: Build<'_>) -> Result<reqwest::Response> {
        let direct = match build(&self.direct).send().await {
            Ok(resp) => match resp.error_for_status() {
                Ok(resp) => return Ok(resp),
                Err(e) => e,
            },
            Err(e) => e,
        };
        info!("Direct request failed ({direct}); retrying through dpi-proxy.");
        let client = self.proxied().await?;
        let resp = build(client)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("direct attempt failed too: {direct}"))?;
        Ok(resp)
    }

    /// Download into `dest`, direct first, then through dpi-proxy (starting
    /// over). Size-limit failures are not retried.
    pub async fn download(
        &self,
        build: Build<'_>,
        dest: &Path,
        max_bytes: Option<u64>,
        mut progress: impl FnMut(u64, Option<u64>),
    ) -> Result<u64> {
        let direct =
            match download::to_file(build(&self.direct), dest, max_bytes, &mut progress).await {
                Ok(n) => return Ok(n),
                Err(e) if e.is::<TooLarge>() => return Err(e),
                Err(e) => e,
            };
        info!("Direct download failed ({direct:#}); retrying through dpi-proxy.");
        let client = self.proxied().await?;
        download::to_file(build(client), dest, max_bytes, &mut progress)
            .await
            .with_context(|| format!("direct attempt failed too: {direct:#}"))
    }
}

#[cfg(test)]
impl Fetcher {
    /// The proxied client, for tests that must exercise the fallback path.
    pub async fn proxied_for_test(&self) -> Result<&reqwest::Client> {
        self.proxied().await
    }
}
