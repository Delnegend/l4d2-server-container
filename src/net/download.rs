//! HTTP downloads to disk, streamed, with a size cap and a progress callback.

use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

/// Build an HTTP client with the shared settings.
pub fn client() -> Result<reqwest::Client> {
    Ok(builder().build()?)
}

/// Shared client settings: a stalled connection fails instead of hanging.
pub(super) fn builder() -> reqwest::ClientBuilder {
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

/// The server is sending too slowly. Retrying elsewhere would only hold up
/// the queue again.
#[derive(Debug)]
pub(super) struct TooSlow(pub String);

impl fmt::Display for TooSlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooSlow {}

/// Time after the start during which no speed is required (connecting and
/// the first bytes can be slow).
const GRACE: Duration = Duration::from_secs(30);
/// Slowest acceptable average speed after the grace period, in bytes per
/// second (32 KiB/s).
const MIN_RATE: u64 = 32 * 1024;
/// A transfer may always take this long, whatever the size limit.
const CEILING_FLOOR: Duration = Duration::from_mins(10);
/// Speed assumed when turning the size limit into a hard time ceiling, in
/// bytes per second (64 KiB/s).
const CEILING_RATE: u64 = 64 * 1024;
/// Whatever the size limit, no download may take longer than this.
const CEILING_MAX: Duration = Duration::from_hours(1);

/// The time and speed rules for one download.
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// No speed is required before this much time has passed.
    grace: Duration,
    /// Slowest acceptable average speed after the grace period, bytes/s.
    min_rate: u64,
    /// The overall time limit never goes below this.
    ceiling_floor: Duration,
    /// The overall time limit is at least the size limit at this speed.
    ceiling_rate: u64,
}

impl Pace {
    /// The rules used for real downloads.
    const STANDARD: Self = Self {
        grace: GRACE,
        min_rate: MIN_RATE,
        ceiling_floor: CEILING_FLOOR,
        ceiling_rate: CEILING_RATE,
    };

    /// Hard limit on the whole transfer: the larger of the floor and the
    /// time the size limit would take at the ceiling speed, but never more
    /// than [`CEILING_MAX`].
    fn ceiling(&self, max_bytes: Option<u64>) -> Duration {
        let proportional = max_bytes
            .and_then(|max| max.checked_div(self.ceiling_rate))
            .map_or(Duration::ZERO, Duration::from_secs);
        self.ceiling_floor.max(proportional).min(CEILING_MAX)
    }

    /// Whether a transfer that has received `done` bytes in `elapsed` must be
    /// stopped, and why. Pure, so the thresholds can be tested.
    fn verdict(&self, done: u64, elapsed: Duration, max_bytes: Option<u64>) -> Option<TooSlow> {
        if elapsed > self.ceiling(max_bytes) {
            return Some(over_ceiling());
        }
        if elapsed < self.grace {
            return None;
        }
        // done / elapsed < min_rate, with both sides in bytes * milliseconds.
        let have = u128::from(done).saturating_mul(1000);
        let need = u128::from(self.min_rate).saturating_mul(elapsed.as_millis());
        (have < need).then(|| {
            TooSlow(format!(
                "the download is too slow (under {}/s on average)",
                human_size(self.min_rate)
            ))
        })
    }
}

/// The error for a transfer that ran past its overall time limit.
fn over_ceiling() -> TooSlow {
    TooSlow("the download is too slow (it ran past the overall time limit)".to_string())
}

/// Send `request` and stream the body into `dest`. `progress(done, total)` is
/// called per chunk. Fails (leaving a partial file) past `max_bytes`, or when
/// the transfer is too slow ([`TooSlow`]).
pub async fn to_file(
    request: reqwest::RequestBuilder,
    dest: &Path,
    max_bytes: Option<u64>,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    to_file_paced(request, dest, max_bytes, Pace::STANDARD, progress).await
}

/// [`to_file`] with explicit time and speed rules.
async fn to_file_paced(
    request: reqwest::RequestBuilder,
    dest: &Path,
    max_bytes: Option<u64>,
    pace: Pace,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    let started = Instant::now();
    // The speed check only runs when data arrives; this also covers a server
    // that stalls before the headers or between bytes.
    tokio::time::timeout(
        pace.ceiling(max_bytes),
        transfer(request, dest, max_bytes, pace, started, progress),
    )
    .await
    .unwrap_or_else(|_| Err(over_ceiling().into()))
}

/// The transfer itself, checking size and speed on every chunk.
async fn transfer(
    request: reqwest::RequestBuilder,
    dest: &Path,
    max_bytes: Option<u64>,
    pace: Pace,
    started: Instant,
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
        if let Some(slow) = pace.verdict(done, started.elapsed(), max_bytes) {
            return Err(slow.into());
        }
        file.write_all(&chunk).await?;
        progress(done, total);
    }
    file.flush().await?;
    Ok(done)
}

/// How long reading one small answer (a Steam page or API reply) may take.
const BODY_TIMEOUT: Duration = Duration::from_secs(120);

/// Read a response body of at most `max` bytes. Fails instead of buffering
/// more, or when the server takes too long to send it.
pub async fn read_capped(resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let read = async {
        let mut out: Vec<u8> = Vec::new();
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.context("the answer was interrupted")?;
            if out.len().saturating_add(chunk.len()) > max {
                bail!(
                    "the answer is larger than {}",
                    human_size(u64::try_from(max)?)
                );
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    };
    tokio::time::timeout(BODY_TIMEOUT, read)
        .await
        .map_err(|_| anyhow::anyhow!("the answer took too long to arrive"))?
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

/// Tests for the speed rules and the capped body reader.
#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, reason = "small constants in tests")]
mod tests {
    use std::io::Write;
    use std::net::TcpStream;

    use super::*;
    use crate::net::testing::{read_request, serve};

    /// Fast rules for tests that run a real (local) transfer.
    const QUICK: Pace = Pace {
        grace: Duration::from_millis(300),
        min_rate: 1000,
        ceiling_floor: Duration::from_secs(30),
        ceiling_rate: 1 << 20,
    };

    /// Nothing is required during the grace period, then the average counts.
    #[test]
    fn verdict_follows_the_thresholds() {
        let p = Pace::STANDARD;
        let max = Some(1 << 30);
        // Inside the grace period even zero bytes is fine.
        assert!(p.verdict(0, Duration::from_secs(29), max).is_none());
        // After it, 32 KiB/s on average is the line.
        assert!(p.verdict(0, Duration::from_secs(30), max).is_some());
        assert!(
            p.verdict(MIN_RATE * 100 - 1, Duration::from_secs(100), max)
                .is_some()
        );
        assert!(
            p.verdict(MIN_RATE * 100, Duration::from_secs(100), max)
                .is_none()
        );
        // One byte every 50 seconds is far under it.
        assert!(p.verdict(5, Duration::from_secs(250), max).is_some());
        let msg = p
            .verdict(0, Duration::from_secs(60), max)
            .map(|e| e.to_string());
        assert!(msg.is_some_and(|m| m.starts_with("the download is too slow")));
    }

    /// The overall ceiling is the larger of 10 minutes and the size limit at
    /// 64 KiB/s, and never more than an hour.
    #[test]
    fn ceiling_scales_with_the_limit() {
        let p = Pace::STANDARD;
        assert_eq!(p.ceiling(None), Duration::from_secs(600));
        assert_eq!(p.ceiling(Some(1 << 20)), Duration::from_secs(600));
        assert_eq!(p.ceiling(Some(100 << 20)), Duration::from_secs(1_600));
        assert_eq!(p.ceiling(Some(4096 << 20)), Duration::from_hours(1));
        // A fast, steady transfer is still stopped past the ceiling.
        assert!(
            p.verdict(u64::MAX, Duration::from_secs(601), Some(1 << 20))
                .is_some()
        );
        assert!(
            p.verdict(u64::MAX, Duration::from_secs(599), Some(1 << 20))
                .is_none()
        );
    }

    /// A server that drips one byte at a time is cut off with `TooSlow`.
    #[tokio::test]
    async fn trickling_server_is_cut_off() {
        let (url, _) = serve(|mut s: TcpStream| {
            read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            for _ in 0..100 {
                if s.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let dest = std::env::temp_dir().join(format!("l4d2d-slow-{}", std::process::id()));
        let client = client().unwrap();
        let err = to_file_paced(client.get(&url), &dest, Some(1 << 20), QUICK, |_, _| {})
            .await
            .unwrap_err();
        let _ = std::fs::remove_file(&dest);
        assert!(err.is::<TooSlow>(), "{err:#}");
        assert!(err.to_string().contains("the download is too slow"));
    }

    /// A server that never sends anything hits the overall ceiling.
    #[tokio::test]
    async fn silent_server_hits_the_ceiling() {
        let (url, _) = serve(|mut s: TcpStream| {
            read_request(&mut s);
            std::thread::sleep(Duration::from_secs(3));
        });
        let dest = std::env::temp_dir().join(format!("l4d2d-silent-{}", std::process::id()));
        let pace = Pace {
            ceiling_floor: Duration::from_millis(300),
            ..QUICK
        };
        let client = client().unwrap();
        let err = to_file_paced(client.get(&url), &dest, None, pace, |_, _| {})
            .await
            .unwrap_err();
        assert!(err.is::<TooSlow>(), "{err:#}");
    }

    /// A normal fast download completes and reports its size.
    #[tokio::test]
    async fn fast_download_completes() {
        let (url, _) = serve(|mut s: TcpStream| {
            read_request(&mut s);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
            );
        });
        let dest = std::env::temp_dir().join(format!("l4d2d-fast-{}", std::process::id()));
        let client = client().unwrap();
        let n = to_file(client.get(&url), &dest, Some(100), |_, _| {})
            .await
            .unwrap();
        assert_eq!(n, 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        let _ = std::fs::remove_file(&dest);
    }

    /// Bodies over the cap are refused instead of buffered.
    #[tokio::test]
    async fn capped_reader_stops_at_the_limit() {
        let (url, _) = serve(|mut s: TcpStream| {
            read_request(&mut s);
            let body = vec![b'a'; 10_000];
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 10000\r\nConnection: close\r\n\r\n",
            );
            let _ = s.write_all(&body);
        });
        let client = client().unwrap();
        let err = read_capped(client.get(&url).send().await.unwrap(), 1024)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("larger than"), "{err:#}");
        let ok = read_capped(client.get(&url).send().await.unwrap(), 20_000)
            .await
            .unwrap();
        assert_eq!(ok.len(), 10_000);
    }
}
