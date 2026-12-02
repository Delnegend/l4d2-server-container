//! A minimal client for the Source engine's remote console (RCON), enough to
//! send one command to the running game server.
//!
//! The protocol is a stream of packets over TCP on the game port. Each packet
//! is `size` (4 bytes) then `id` (4), `type` (4), a null-terminated body, and
//! one more null byte, all little-endian; `size` counts everything after
//! itself. A session is: send the password (type 3), wait for the answer
//! (type 2, with id -1 when the password is wrong), then send commands
//! (type 2) and read their replies (type 0).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Packet type: the password.
const AUTH: i32 = 3;
/// Packet type: the server's answer to the password.
const AUTH_RESPONSE: i32 = 2;
/// Packet type: a command to run.
const EXEC: i32 = 2;
/// Packet type: a command's output.
const RESPONSE: i32 = 0;
/// How long to wait for the connection and for each expected packet.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for a command's output. Some commands print nothing.
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest packet accepted from the server.
const MAX_PACKET: usize = 64 * 1024;

/// One RCON packet.
struct Packet {
    /// The id the sender chose; answers echo it (or -1 for a refused password).
    id: i32,
    /// What kind of packet this is.
    kind: i32,
    /// Text of the packet.
    body: String,
}

/// Serialize a packet.
fn encode(id: i32, kind: i32, body: &str) -> Result<Vec<u8>> {
    // id, type, the body, and two null bytes.
    let size = i32::try_from(body.len().saturating_add(10)).context("command is too long")?;
    let mut out = Vec::with_capacity(body.len().saturating_add(14));
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(body.as_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// Read one packet, waiting at most `limit`.
async fn read_packet(stream: &mut TcpStream, limit: Duration) -> Result<Packet> {
    let mut size = [0u8; 4];
    timeout(limit, stream.read_exact(&mut size))
        .await
        .context("timed out waiting for the server")?
        .context("the server closed the connection")?;
    let size = usize::try_from(i32::from_le_bytes(size)).context("bad packet size")?;
    if !(10..=MAX_PACKET).contains(&size) {
        bail!("the server sent a packet of {size} bytes");
    }
    let mut buf = vec![0u8; size];
    timeout(limit, stream.read_exact(&mut buf))
        .await
        .context("timed out waiting for the server")?
        .context("the server closed the connection")?;
    let int = |at: usize| -> Result<i32> {
        let bytes = buf.get(at..at.saturating_add(4)).context("short packet")?;
        Ok(i32::from_le_bytes(bytes.try_into()?))
    };
    let body = buf
        .get(8..size.saturating_sub(2))
        .map_or_default(|b| String::from_utf8_lossy(b).into_owned());
    Ok(Packet {
        id: int(0)?,
        kind: int(4)?,
        body,
    })
}

/// The address of the TCP listener on `port` in the text of `/proc/net/tcp`.
/// The engine answers game queries (UDP) on every address but only listens
/// for the remote console (TCP) on one, so asking the kernel which one is
/// more reliable than guessing. A listener on all addresses means loopback.
fn listening_ip(table: &str, port: u16) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let mut columns = line.split_whitespace();
        let local = columns.nth(1)?;
        // Skip the remote address to reach the state; `0A` is "listening".
        if columns.nth(1)? != "0A" {
            return None;
        }
        let (hex_ip, hex_port) = local.split_once(':')?;
        if u16::from_str_radix(hex_port, 16).ok()? != port {
            return None;
        }
        let ip = Ipv4Addr::from(u32::from_str_radix(hex_ip, 16).ok()?.swap_bytes());
        Some(if ip.is_unspecified() {
            Ipv4Addr::LOCALHOST
        } else {
            ip
        })
    })
}

/// Where to reach the server's remote console: the address its TCP listener
/// is on, or `fallback` when none is found.
pub(super) fn server_addr(port: u16, fallback: SocketAddr) -> SocketAddr {
    std::fs::read_to_string("/proc/net/tcp")
        .ok()
        .and_then(|table| listening_ip(&table, port))
        .map_or(fallback, |ip| SocketAddr::new(IpAddr::V4(ip), port))
}

/// Connect to the server at `addr`, log in, run `command`, and return what it
/// printed (often nothing).
///
/// # Errors
/// Fails when the server cannot be reached, closes the connection, or refuses
/// the password.
pub(super) async fn exec(addr: SocketAddr, password: &str, command: &str) -> Result<String> {
    let mut stream = timeout(STEP_TIMEOUT, TcpStream::connect(addr))
        .await
        .context("timed out connecting to the server's remote console")?
        .context("could not connect to the server's remote console")?;
    stream.write_all(&encode(1, AUTH, password)?).await?;
    // The server may send an empty output packet before it answers the login.
    loop {
        let packet = read_packet(&mut stream, STEP_TIMEOUT).await?;
        if packet.kind == AUTH_RESPONSE {
            if packet.id == -1 {
                bail!("the server refused the RCON password");
            }
            break;
        }
    }
    stream.write_all(&encode(2, EXEC, command)?).await?;
    // A map change can end the connection before any output arrives, so a
    // missing reply is not an error.
    let output = match read_packet(&mut stream, REPLY_TIMEOUT).await {
        Ok(packet) if packet.kind == RESPONSE => packet.body,
        _ => String::new(),
    };
    Ok(output)
}

/// Tests for the remote console client, against a stand-in server.
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// What the stand-in server does after reading the login.
    enum Login {
        /// Accept it, after an empty output packet like the real server sends.
        Accept,
        /// Refuse it.
        Refuse,
    }

    /// Run a stand-in server for one connection; it records the command it received.
    async fn serve_once(
        login: Login,
        reply: &'static str,
    ) -> (SocketAddr, tokio::task::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let auth = read_packet(&mut conn, STEP_TIMEOUT).await.unwrap();
            assert_eq!(auth.kind, AUTH);
            match login {
                Login::Accept => {
                    conn.write_all(&encode(auth.id, RESPONSE, "").unwrap())
                        .await
                        .unwrap();
                    conn.write_all(&encode(auth.id, AUTH_RESPONSE, "").unwrap())
                        .await
                        .unwrap();
                }
                Login::Refuse => {
                    conn.write_all(&encode(auth.id, RESPONSE, "").unwrap())
                        .await
                        .unwrap();
                    conn.write_all(&encode(-1, AUTH_RESPONSE, "").unwrap())
                        .await
                        .unwrap();
                    return (auth.body, String::new());
                }
            }
            let command = read_packet(&mut conn, STEP_TIMEOUT).await.unwrap();
            assert_eq!(command.kind, EXEC);
            if !reply.is_empty() {
                conn.write_all(&encode(command.id, RESPONSE, reply).unwrap())
                    .await
                    .unwrap();
            }
            (auth.body, command.body)
        });
        (addr, task)
    }

    /// A correct password runs the command and returns its output.
    #[tokio::test]
    async fn runs_a_command_and_returns_the_output() {
        let (addr, server) = serve_once(Login::Accept, "hello from the server").await;
        let output = exec(addr, "secret", "status").await.unwrap();
        assert_eq!(output, "hello from the server");
        assert_eq!(
            server.await.unwrap(),
            ("secret".to_string(), "status".to_string())
        );
    }

    /// A command that prints nothing is not an error.
    #[tokio::test]
    async fn silence_is_not_an_error() {
        let (addr, server) = serve_once(Login::Accept, "").await;
        assert_eq!(
            exec(addr, "pw", "changelevel c2m1_highway").await.unwrap(),
            ""
        );
        assert_eq!(server.await.unwrap().1, "changelevel c2m1_highway");
    }

    /// A refused password says so, and no command is sent.
    #[tokio::test]
    async fn a_wrong_password_is_reported() {
        let (addr, server) = serve_once(Login::Refuse, "").await;
        let error = exec(addr, "wrong", "status").await.unwrap_err();
        assert!(
            error.to_string().contains("refused the RCON password"),
            "{error}"
        );
        server.await.unwrap();
    }

    /// The listener's address comes from the kernel's table, ignoring other
    /// ports, other states and connections.
    #[test]
    fn finds_the_tcp_listener_for_a_port() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 1 1 0 100 0 0 10 0\n\
             1: E6E64C64:6BA5 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 2 1 0 100 0 0 10 0\n\
             2: E6E64C64:6BA5 0100007F:C000 01 00000000:00000000 00:00000000 00000000  1000 0 3 1 0 100 0 0 10 0\n\
             3: 00000000:7E9B 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 4 1 0 100 0 0 10 0\n";
        // 0x6BA5 is port 27557; E6E64C64 is 100.76.230.230 in the kernel's byte order.
        assert_eq!(
            listening_ip(table, 27557),
            Some(Ipv4Addr::new(100, 76, 230, 230))
        );
        // Only a listening socket counts, not an established connection.
        assert_eq!(listening_ip(table, 49152), None);
        // A listener on all addresses is reached over loopback.
        assert_eq!(listening_ip(table, 0x7E9B), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(listening_ip(table, 1), None);
        assert_eq!(listening_ip("", 27015), None);
    }

    /// Packets are laid out the way the protocol says.
    #[test]
    fn packets_have_the_documented_layout() {
        let bytes = encode(7, AUTH, "abc").unwrap();
        // size = 4 (id) + 4 (type) + 3 (body) + 2 (nulls)
        assert_eq!(
            bytes,
            [13, 0, 0, 0, 7, 0, 0, 0, 3, 0, 0, 0, b'a', b'b', b'c', 0, 0]
        );
    }

    /// Against a running server: `L4D2_PORT=27015 RCON_PASSWORD=... [CMD=status] cargo test live_rcon -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs a running L4D2 server; set L4D2_PORT and RCON_PASSWORD"]
    async fn live_rcon() {
        let port: u16 = std::env::var("L4D2_PORT").map_or(27015, |p| p.parse().unwrap());
        let password = std::env::var("RCON_PASSWORD").expect("set RCON_PASSWORD");
        let (queried, _) = crate::server::a2s::locate(port)
            .await
            .expect("no server answered");
        let addr = server_addr(port, queried);
        let command = std::env::var("CMD").unwrap_or_else(|_| "status".to_string());
        let output = exec(addr, &password, &command).await.unwrap();
        println!("{output}");
        assert_ne!(output.len(), 0);
    }
}
