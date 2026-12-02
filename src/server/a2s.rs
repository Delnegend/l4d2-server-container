//! Valve's A2S server queries (the same packets the server browser sends),
//! used for the visibility self-check, `/status` and the bot's presence.
//!
//! The engine binds the host's address rather than 0.0.0.0, so the query
//! target is discovered from the kernel's socket table instead of assuming
//! 127.0.0.1.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::net::UdpSocket;
use tokio::time::timeout;

/// Header identifying a single-packet Source query response.
const HEADER: [u8; 4] = [0xFF; 4];

/// Server information returned by an `A2S_INFO` query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    /// Server name.
    pub name: String,
    /// Current map name.
    pub map: String,
    /// Human players: the reported count minus bots.
    pub players: u8,
    /// Maximum number of players.
    pub max_players: u8,
    /// Number of bots included in the reported player count.
    pub bots: u8,
}

/// A player returned by an `A2S_PLAYER` query.
#[derive(Clone, Debug)]
pub struct Player {
    /// Player name.
    pub name: String,
    /// Player score.
    pub score: i32,
    /// Time connected, in seconds.
    pub seconds: f32,
}

/// Cursor over a query response payload.
struct Reader<'a> {
    /// Response bytes.
    buf: &'a [u8],
    /// Offset of the next byte to read.
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Start reading at the beginning of a payload.
    const fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    /// Read exactly `n` bytes or report a truncated response.
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).context("overflow")?;
        let out = self.buf.get(self.pos..end).context("truncated reply")?;
        self.pos = end;
        Ok(out)
    }

    /// Read one byte.
    fn u8(&mut self) -> Result<u8> {
        self.take(1)?.first().copied().context("truncated reply")
    }

    /// Read a little-endian signed integer.
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }

    /// Read a little-endian floating-point value.
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
    }

    /// Read a null-terminated, lossily decoded UTF-8 string.
    fn cstr(&mut self) -> Result<String> {
        let rest = self.buf.get(self.pos..).context("truncated reply")?;
        let len = rest
            .iter()
            .position(|&b| b == 0)
            .context("unterminated string")?;
        let s = String::from_utf8_lossy(rest.get(..len).context("truncated reply")?).into_owned();
        self.pos = self
            .pos
            .checked_add(len)
            .and_then(|pos| pos.checked_add(1))
            .context("overflow")?;
        Ok(s)
    }
}

/// Send `request`; if the server answers with a challenge (`A`), resend with
/// the challenge appended (or substituted, see `challenge_at`). Returns the
/// payload after the 4-byte header.
async fn exchange(
    addr: SocketAddr,
    request: &[u8],
    challenge_at: Option<usize>,
) -> Result<Vec<u8>> {
    let sock = UdpSocket::bind(("0.0.0.0", 0)).await?;
    sock.connect(addr).await?;
    let mut req = request.to_vec();
    let mut buf = vec![0u8; 4096];
    for _ in 0..3 {
        sock.send(&req).await?;
        let n = timeout(Duration::from_secs(3), sock.recv(&mut buf))
            .await
            .context("no reply")??;
        let reply = buf.get(..n).context("truncated reply")?;
        if !reply.starts_with(&HEADER) || reply.len() < 5 {
            bail!("not a single-packet A2S reply");
        }
        if reply.get(4) == Some(&b'A') && reply.len() >= 9 {
            let challenge = reply.get(5..9).context("truncated challenge")?;
            if let Some(at) = challenge_at {
                let end = at.checked_add(4).context("challenge offset overflow")?;
                req.get_mut(at..end)
                    .context("invalid challenge offset")?
                    .copy_from_slice(challenge);
            } else {
                req.truncate(request.len());
                req.extend_from_slice(challenge);
            }
            continue;
        }
        return Ok(reply.get(4..).context("truncated reply")?.to_vec());
    }
    bail!("server kept answering with a challenge")
}

/// Query the server's name, map and player counts.
///
/// # Errors
/// Returns an error if the query fails or the response is malformed.
pub(super) async fn query_info(addr: SocketAddr) -> Result<Info> {
    let mut req = HEADER.to_vec();
    req.extend_from_slice(b"TSource Engine Query\0");
    let reply = exchange(addr, &req, None).await?;
    let mut r = Reader::new(&reply);
    if r.u8()? != b'I' {
        bail!("unexpected A2S_INFO reply type");
    }
    let _protocol = r.u8()?;
    let name = r.cstr()?;
    let map = r.cstr()?;
    let _folder = r.cstr()?;
    let _game = r.cstr()?;
    r.take(2)?; // app id
    let players = r.u8()?;
    let max_players = r.u8()?;
    let bots = r.u8()?;
    Ok(Info {
        name,
        map,
        players: players.saturating_sub(bots),
        max_players,
        bots,
    })
}

/// Query the server's connected players.
///
/// # Errors
/// Returns an error if the query fails or the response is malformed.
pub async fn query_players(addr: SocketAddr) -> Result<Vec<Player>> {
    let mut req = HEADER.to_vec();
    req.push(b'U');
    req.extend_from_slice(&[0xFF; 4]);
    let reply = exchange(addr, &req, Some(5)).await?;
    let mut r = Reader::new(&reply);
    if r.u8()? != b'D' {
        bail!("unexpected A2S_PLAYER reply type");
    }
    let count = r.u8()?;
    let mut players = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let _index = r.u8()?;
        let name = r.cstr()?;
        let score = r.i32()?;
        let seconds = r.f32()?;
        // Connecting clients show up with an empty name.
        if !name.is_empty() {
            players.push(Player {
                name,
                score,
                seconds,
            });
        }
    }
    Ok(players)
}

/// Addresses the engine could be listening on.
fn candidate_ips(port: u16) -> BTreeSet<Ipv4Addr> {
    let mut out = BTreeSet::new();
    let usable = |ip: &Ipv4Addr| !ip.is_loopback() && !ip.is_unspecified();

    // 1. The address used to reach the outside world (no packet is sent).
    if let Ok(sock) = StdUdpSocket::bind("0.0.0.0:0")
        && sock.connect("1.1.1.1:53").is_ok()
        && let Ok(SocketAddr::V4(local)) = sock.local_addr()
        && usable(local.ip())
    {
        out.insert(*local.ip());
    }

    // 2. Addresses /etc/hosts gives this host's name.
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let hostname = hostname.trim();
    if !hostname.is_empty()
        && let Ok(hosts) = std::fs::read_to_string("/etc/hosts")
    {
        for line in hosts.lines() {
            let line = line.split('#').next().unwrap_or("");
            let mut tokens = line.split_whitespace();
            if let Some(ip) = tokens.next().and_then(|t| t.parse::<Ipv4Addr>().ok())
                && usable(&ip)
                && tokens.any(|t| t == hostname)
            {
                out.insert(ip);
            }
        }
    }

    // 3. Whatever is actually bound to the UDP port.
    if let Ok(table) = std::fs::read_to_string("/proc/net/udp") {
        for line in table.lines().skip(1) {
            let Some(local) = line.split_whitespace().nth(1) else {
                continue;
            };
            let Some((hex_ip, hex_port)) = local.split_once(':') else {
                continue;
            };
            if u16::from_str_radix(hex_port, 16) != Ok(port) {
                continue;
            }
            if let Ok(raw) = u32::from_str_radix(hex_ip, 16) {
                let ip = Ipv4Addr::from(raw.swap_bytes());
                if usable(&ip) {
                    out.insert(ip);
                }
            }
        }
    }
    out
}

/// Find an address the engine answers `A2S_INFO` on.
pub(super) async fn locate(port: u16) -> Option<(SocketAddr, Info)> {
    let mut targets: Vec<IpAddr> = candidate_ips(port).into_iter().map(IpAddr::V4).collect();
    targets.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    for ip in targets {
        let addr = SocketAddr::new(ip, port);
        if let Ok(info) = query_info(addr).await {
            return Some((addr, info));
        }
    }
    None
}

/// Tests for parsing and querying Source server responses.
#[cfg(test)]
mod tests {
    use super::*;

    /// Parse null-terminated strings and little-endian numeric values.
    #[test]
    fn parses_strings_and_numbers() -> Result<()> {
        let mut buf = b"abc\0".to_vec();
        buf.extend_from_slice(&7i32.to_le_bytes());
        buf.extend_from_slice(&1.5f32.to_le_bytes());
        let mut r = Reader::new(&buf);
        let string = r.cstr()?;
        anyhow::ensure!(string == "abc", "unexpected string: {string:?}");
        let number = r.i32()?;
        anyhow::ensure!(number == 7, "unexpected integer: {number}");
        let number = r.f32()?;
        anyhow::ensure!(
            (number - 1.5).abs() < f32::EPSILON,
            "unexpected float: {number}"
        );
        anyhow::ensure!(r.u8().is_err(), "expected an error at end of buffer");
        Ok(())
    }

    /// Against a running server: `L4D2_PORT=27015 cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs a running L4D2 server; set L4D2_PORT"]
    async fn live_server() -> Result<()> {
        let port: u16 = std::env::var("L4D2_PORT").map_or(Ok(27015), |p| p.parse())?;
        let (addr, info) = locate(port).await.context("no server answered")?;
        println!("{addr}: {info:?}");
        let players = query_players(addr).await.context("A2S_PLAYER failed")?;
        println!("players: {players:?}");
        Ok(())
    }
}
