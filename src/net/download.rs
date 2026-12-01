//! HTTP downloads to disk, streamed, with a size cap and a progress callback.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

/// Build an HTTP client with the shared settings.
pub fn client() -> Result<reqwest::Client> {
    Ok(builder().build()?)
}

/// Shared client settings: a stalled connection fails instead of hanging.
pub fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent("l4d2-server-container")
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
}

/// The file is over the size limit. Retrying elsewhere cannot help.
#[derive(Debug)]
pub struct TooLarge(pub String);

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooLarge {}

/// Send `request` and stream the body into `dest`. `progress(done, total)` is
/// called per chunk. Fails (leaving a partial file) past `max_bytes`.
pub async fn to_file(
    request: reqwest::RequestBuilder,
    dest: &Path,
    max_bytes: Option<u64>,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    let resp = request.send().await?.error_for_status()?;
    let total = resp.content_length();
    if let (Some(total), Some(max)) = (total, max_bytes)
        && total > max
    {
        return Err(TooLarge(format!(
            "file is {} but the limit is {}",
            human_size(total),
            human_size(max)
        ))
        .into());
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut done: u64 = 0;
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.context("download interrupted")?;
        done = done.saturating_add(u64::try_from(chunk.len())?);
        if let Some(max) = max_bytes
            && done > max
        {
            return Err(TooLarge(format!(
                "file is larger than the limit of {}",
                human_size(max)
            ))
            .into());
        }
        file.write_all(&chunk).await?;
        progress(done, total);
    }
    file.flush().await?;
    Ok(done)
}

/// Format a byte count in human-readable binary units.
pub fn human_size(bytes: u64) -> String {
    let high = u32::try_from(bytes >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(bytes & u64::from(u32::MAX)).unwrap_or(u32::MAX);
    let kb = (f64::from(high).mul_add(4_294_967_296.0, f64::from(low))) / 1024.0;
    let mb = kb / 1024.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else if kb >= 1.0 {
        format!("{kb:.0} KB")
    } else {
        format!("{bytes} B")
    }
}
