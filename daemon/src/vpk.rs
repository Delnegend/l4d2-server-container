//! Just enough of Valve's VPK format to say what an addon contains: the map
//! names (`maps/*.bsp`) and the title from `addoninfo.txt`.
//!
//! Layout: a header (12 bytes in v1, 28 in v2), then a directory tree of
//! extension > path > file name, each level ending in an empty string. Every
//! file entry is followed by its "preload" bytes; the rest of its data lives
//! after the tree when the archive index is 0x7FFF (single-file VPK, which is
//! what addons are).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};

const SIGNATURE: u32 = 0x55AA_1234;
const IN_THIS_FILE: u16 = 0x7FFF;
/// Refuse to read absurd directory trees into memory.
const MAX_TREE: u32 = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Summary {
    /// `addontitle` from addoninfo.txt.
    pub title: Option<String>,
    /// Map names from `maps/*.bsp`, in natural order (m2 before m10).
    pub maps: Vec<String>,
    /// The campaign definition from `missions/*.txt`, if the addon has one.
    pub mission: Option<Mission>,
}

/// A campaign definition (`missions/<key>.txt`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Mission {
    /// The file's name without `.txt`, lowercased; identifies the campaign
    /// across multi-part addons.
    pub key: String,
    /// `DisplayTitle`, or `Name` when there is none.
    pub title: Option<String>,
    /// Chapters in play order, as (map name, display name or "").
    pub maps: Vec<(String, String)>,
}

struct Entry {
    preload: Vec<u8>,
    archive_index: u16,
    offset: u32,
    length: u32,
}

/// True when the first bytes look like a VPK.
pub fn has_signature(head: &[u8]) -> bool {
    head.len() >= 4 && u32::from_le_bytes([head[0], head[1], head[2], head[3]]) == SIGNATURE
}

pub fn inspect(path: &Path) -> Result<Summary> {
    let mut file = File::open(path)?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head)
        .context("file too short for a VPK header")?;
    if !has_signature(&head) {
        bail!("not a VPK file");
    }
    let version = u32::from_le_bytes(head[4..8].try_into()?);
    let tree_size = u32::from_le_bytes(head[8..12].try_into()?);
    let header_len: u64 = match version {
        1 => 12,
        2 => 28,
        v => bail!("unsupported VPK version {v}"),
    };
    if tree_size > MAX_TREE {
        bail!("VPK directory is implausibly large");
    }
    file.seek(SeekFrom::Start(header_len))?;
    let mut tree = vec![0u8; tree_size as usize];
    file.read_exact(&mut tree)
        .context("VPK directory is truncated")?;
    let data_start = header_len + tree_size as u64;

    let mut summary = Summary::default();
    let mut addoninfo: Option<Entry> = None;
    let mut mission: Option<(String, Entry)> = None;
    let mut cur = Cursor { buf: &tree, pos: 0 };
    loop {
        let ext = cur.cstr()?;
        if ext.is_empty() {
            break;
        }
        loop {
            let dir = cur.cstr()?;
            if dir.is_empty() {
                break;
            }
            loop {
                let name = cur.cstr()?;
                if name.is_empty() {
                    break;
                }
                let entry = cur.entry()?;
                let dir = dir.trim();
                if ext.eq_ignore_ascii_case("bsp") && dir.eq_ignore_ascii_case("maps") {
                    summary.maps.push(name.to_string());
                } else if ext.eq_ignore_ascii_case("txt") {
                    if dir.is_empty() && name.eq_ignore_ascii_case("addoninfo") {
                        addoninfo = Some(entry);
                    } else if dir.eq_ignore_ascii_case("missions") && mission.is_none() {
                        mission = Some((name.to_lowercase(), entry));
                    }
                }
            }
        }
    }
    summary.maps.sort_by(|a, b| natural_cmp(a, b));

    if let Some(entry) = addoninfo {
        let text = read_entry(&mut file, data_start, entry);
        summary.title = addon_title(&text);
    }
    if let Some((key, entry)) = mission {
        let text = read_entry(&mut file, data_start, entry);
        let (title, maps) = parse_mission(&text);
        summary.mission = Some(Mission { key, title, maps });
    }
    Ok(summary)
}

/// An entry's full contents (preload bytes plus the data section), as text.
fn read_entry(file: &mut File, data_start: u64, entry: Entry) -> String {
    let mut bytes = entry.preload;
    if entry.length > 0 && entry.archive_index == IN_THIS_FILE && entry.length < 4 * 1024 * 1024 {
        let mut rest = vec![0u8; entry.length as usize];
        if file
            .seek(SeekFrom::Start(data_start + entry.offset as u64))
            .and_then(|_| file.read_exact(&mut rest))
            .is_ok()
        {
            bytes.extend_from_slice(&rest);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Tokens of a Valve KeyValues file: quoted strings, bare words, and the
/// braces `{` `}` (returned as `None`). `//` comments are skipped.
fn kv_tokens(text: &str) -> Vec<Option<String>> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '/' {
            chars.next();
            if chars.peek() == Some(&'/') {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
        } else if c == '{' || c == '}' {
            chars.next();
            out.push(None);
        } else if c == '"' {
            chars.next();
            let s: String = chars.by_ref().take_while(|&c| c != '"').collect();
            out.push(Some(s));
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || matches!(c, '{' | '}' | '"') {
                    break;
                }
                s.push(c);
                chars.next();
            }
            out.push(Some(s));
        }
    }
    out
}

/// The value following the first `key` (case-insensitive).
fn kv_value(tokens: &[Option<String>], key: &str) -> Option<String> {
    tokens.windows(2).find_map(|w| match (&w[0], &w[1]) {
        (Some(k), Some(v)) if k.eq_ignore_ascii_case(key) && !v.trim().is_empty() => {
            Some(v.trim().to_string())
        }
        _ => None,
    })
}

/// Pull `addontitle` out of an addoninfo.txt.
fn addon_title(text: &str) -> Option<String> {
    kv_value(&kv_tokens(text), "addontitle")
}

/// Campaign title and chapters from a mission file. Each game mode repeats
/// the chapters, so a map is only taken the first time it appears.
fn parse_mission(text: &str) -> (Option<String>, Vec<(String, String)>) {
    let tokens = kv_tokens(text);
    let title = kv_value(&tokens, "DisplayTitle").or_else(|| kv_value(&tokens, "Name"));
    let mut maps: Vec<(String, String)> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let (Some(key), Some(Some(map))) = (token, tokens.get(i + 1)) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("Map") || map.trim().is_empty() {
            continue;
        }
        let display = match (tokens.get(i + 2), tokens.get(i + 3)) {
            (Some(Some(k)), Some(Some(v))) if k.eq_ignore_ascii_case("DisplayName") => {
                v.trim().to_string()
            }
            _ => String::new(),
        };
        let map = map.trim().to_string();
        if !maps.iter().any(|(m, _)| *m == map) {
            maps.push((map, display));
        }
    }
    (title, maps)
}

/// Compare with digit runs as numbers, so "m2" sorts before "m10".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, run)) if *d == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for (x, y) in ca.iter().zip(&cb) {
        let ord = match (x.0, y.0) {
            (true, true) => {
                let (nx, ny) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
                nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny))
            }
            _ => x.1.to_lowercase().cmp(&y.1.to_lowercase()),
        };
        if ord.is_ne() {
            return ord;
        }
    }
    ca.len().cmp(&cb.len())
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let out = self
            .buf
            .get(self.pos..self.pos + n)
            .context("VPK directory is truncated")?;
        self.pos += n;
        Ok(out)
    }

    fn cstr(&mut self) -> Result<&'a str> {
        let rest = &self.buf[self.pos..];
        let len = rest
            .iter()
            .position(|&b| b == 0)
            .context("VPK directory is truncated")?;
        self.pos += len + 1;
        Ok(std::str::from_utf8(&rest[..len]).unwrap_or(""))
    }

    fn entry(&mut self) -> Result<Entry> {
        let b = self.take(18)?;
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        // crc(4) preload(2) archive(2) offset(4) length(4) terminator(2)
        let preload_len = u16_at(4) as usize;
        let entry = Entry {
            archive_index: u16_at(6),
            offset: u32_at(8),
            length: u32_at(12),
            preload: Vec::new(),
        };
        let preload = self.take(preload_len)?.to_vec();
        Ok(Entry { preload, ..entry })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn entry_bytes(preload: &[u8], length: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes()); // crc
        b.extend_from_slice(&(preload.len() as u16).to_le_bytes());
        b.extend_from_slice(&IN_THIS_FILE.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // offset
        b.extend_from_slice(&length.to_le_bytes());
        b.extend_from_slice(&0xFFFFu16.to_le_bytes());
        b.extend_from_slice(preload);
        b
    }

    /// A minimal single-file v1 VPK with two maps and an addoninfo title.
    pub fn sample() -> Vec<u8> {
        let info = b"\"AddonInfo\"\n{\n  addonTitle \"Dead Before Dawn\"\n}\n";
        let mut tree = Vec::new();
        tree.extend_from_slice(b"bsp\0maps\0dbd_m2\0");
        tree.extend(entry_bytes(&[], 4));
        tree.extend_from_slice(b"dbd_m1\0");
        tree.extend(entry_bytes(&[], 4));
        tree.extend_from_slice(b"\0\0txt\0 \0addoninfo\0");
        tree.extend(entry_bytes(info, 0));
        tree.extend_from_slice(b"\0\0\0");

        let mut vpk = Vec::new();
        vpk.extend_from_slice(&SIGNATURE.to_le_bytes());
        vpk.extend_from_slice(&1u32.to_le_bytes());
        vpk.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        vpk.extend(tree);
        vpk.extend_from_slice(b"BSP!BSP!");
        vpk
    }

    #[test]
    fn reads_maps_and_title() {
        let dir = std::env::temp_dir().join(format!("l4d2d-vpk-test-{}", std::process::id()));
        std::fs::write(&dir, sample()).unwrap();
        let summary = inspect(&dir).unwrap();
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(summary.maps, vec!["dbd_m1", "dbd_m2"]);
        assert_eq!(summary.title.as_deref(), Some("Dead Before Dawn"));
    }

    #[test]
    fn mission_titles_and_chapters() {
        let text = r#"
            // comment "Map" "nope"
            "mission"
            {
                "Name"          "dbd"
                "DisplayTitle"  "Dead Before Dawn"
                "modes" {
                    "coop" {
                        "1" { "Map" "dbd_m1" "DisplayName" "The Mall" }
                        "2" { "Map" dbd_m2 }
                    }
                    "versus" { "1" { "Map" "dbd_m1" "DisplayName" "Mall (VS)" } }
                }
            }"#;
        let (title, maps) = parse_mission(text);
        assert_eq!(title.as_deref(), Some("Dead Before Dawn"));
        assert_eq!(
            maps,
            vec![
                ("dbd_m1".to_string(), "The Mall".to_string()),
                ("dbd_m2".to_string(), String::new())
            ]
        );
        assert_eq!(
            parse_mission(r#""mission" { "Name" "only" }"#).0.as_deref(),
            Some("only")
        );
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["m10", "m2", "M1", "m02b"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["M1", "m2", "m02b", "m10"]);
    }

    #[test]
    fn rejects_non_vpk() {
        assert!(!has_signature(b"PK\x03\x04"));
    }
}
