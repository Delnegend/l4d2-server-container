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

use crate::net::download::{self, TooLarge, TooSlow};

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
    /// A non-2xx status counts as a failure; a 404 or 410 answer is final
    /// (the server replied, so nothing is being blocked) and is not retried.
    pub async fn send(&self, build: Build<'_>) -> Result<reqwest::Response> {
        let direct = match build(&self.direct).send().await {
            Ok(resp) => match resp.error_for_status() {
                Ok(resp) => return Ok(resp),
                Err(e) => e,
            },
            Err(e) => e,
        };
        if is_not_found(&direct) {
            return Err(direct.into());
        }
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
    /// over). Size-limit, too-slow and 404/410 failures are not retried.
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
                Err(e) if is_final(&e) => return Err(e),
                Err(e) => e,
            };
        info!("Direct download failed ({direct:#}); retrying through dpi-proxy.");
        let client = self.proxied().await?;
        download::to_file(build(client), dest, max_bytes, &mut progress)
            .await
            .with_context(|| format!("direct attempt failed too: {direct:#}"))
    }
}

/// The server answered "not found" or "gone": a real answer, not a block.
fn is_not_found(e: &reqwest::Error) -> bool {
    matches!(
        e.status(),
        Some(reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE)
    )
}

/// Failures that another route cannot fix: too large, too slow, or a plain
/// 404/410 answer from the server.
fn is_final(e: &anyhow::Error) -> bool {
    e.is::<TooLarge>()
        || e.is::<TooSlow>()
        || e.chain()
            .filter_map(|c| c.downcast_ref::<reqwest::Error>())
            .any(is_not_found)
}

#[cfg(test)]
impl Fetcher {
    /// The proxied client, for tests that must exercise the fallback path.
    pub async fn proxied_for_test(&self) -> Result<&reqwest::Client> {
        self.proxied().await
    }
}

/// Tests for the retry policy, against a local server.
#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpStream;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::net::testing::{read_request, serve};

    /// Answer every request with `status_line` and an empty body.
    fn answer(
        status_line: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        serve(move |mut s: TcpStream| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            );
        })
    }

    /// A 404 is reported at once: one request, and the proxy never starts.
    #[tokio::test]
    async fn not_found_is_not_retried_through_the_proxy() {
        for status in ["404 Not Found", "410 Gone"] {
            let (url, hits) = answer(status);
            let fetcher = Fetcher::new().unwrap();
            let err = fetcher
                .send(&|c: &reqwest::Client| c.get(&url))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains(status.split(' ').next().unwrap()),
                "{err:#}"
            );
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{status}");
            assert!(fetcher.proxied.get().is_none(), "{status}");

            let dest = std::env::temp_dir().join(format!("l4d2d-404-{}", std::process::id()));
            let err = fetcher
                .download(
                    &|c: &reqwest::Client| c.get(&url),
                    &dest,
                    Some(100),
                    |_, _| {},
                )
                .await
                .unwrap_err();
            let _ = std::fs::remove_file(&dest);
            assert!(is_final(&err), "{err:#}");
            assert_eq!(hits.load(Ordering::SeqCst), 2, "{status}");
            assert!(fetcher.proxied.get().is_none(), "{status}");
        }
    }

    /// Other statuses still take the proxy route (blocking ISPs cause those).
    #[test]
    fn only_not_found_and_gone_are_final() {
        let slow: anyhow::Error = TooSlow("the download is too slow".to_string()).into();
        let large: anyhow::Error = TooLarge("big".to_string()).into();
        assert!(is_final(&slow));
        assert!(is_final(&large));
        assert!(!is_final(&anyhow::anyhow!("connection reset")));
    }
}
