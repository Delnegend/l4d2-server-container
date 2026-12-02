//! Just enough of Valve's VPK format to say what an addon contains: the map
//! names (`maps/*.bsp`) and the title from `addoninfo.txt`.
//!
//! Layout: a header (12 bytes in v1, 28 in v2), then a directory tree of
//! extension > path > file name, each level ending in an empty string. Every
//! file entry is followed by its "preload" bytes; the rest of its data lives
//! after the tree when the archive index is 0x7FFF (single-file VPK, which is
//! what addons are).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};

/// Magic identifying a VPK archive.
const SIGNATURE: u32 = 0x55AA_1234;
/// Archive index identifying data in the directory file itself.
const IN_THIS_FILE: u16 = 0x7FFF;
/// Refuse to read absurd directory trees into memory.
const MAX_TREE: u32 = 64 * 1024 * 1024;
/// Most files an addon may list; real addons have a few thousand at most.
const MAX_ENTRIES: usize = 200_000;
/// Most distinct map names an addon may list.
const MAX_MAPS: usize = 5_000;

/// Metadata extracted from an addon archive.
#[derive(Debug, Default)]
pub struct Summary {
    /// `addontitle` from addoninfo.txt.
    pub(super) title: Option<String>,
    /// Map names from `maps/*.bsp`, in natural order (m2 before m10).
    pub(super) maps: Vec<String>,
    /// The campaign definition from `missions/*.txt`, if the addon has one.
    pub(super) mission: Option<Mission>,
}

/// A campaign definition (`missions/<key>.txt`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Mission {
    /// The file's name without `.txt`, lowercased; identifies the campaign
    /// across multi-part addons.
    pub(super) key: String,
    /// `DisplayTitle`, or `Name` when there is none.
    pub(super) title: Option<String>,
    /// Chapters in play order, as (map name, display name or "").
    pub maps: Vec<(String, String)>,
}

/// Location and preload bytes for one archive entry.
struct Entry {
    /// Bytes stored directly in the directory tree.
    preload: Vec<u8>,
    /// Archive containing the remaining bytes.
    archive_index: u16,
    /// Offset in the archive's data section.
    offset: u32,
    /// Number of bytes in the data section.
    length: u32,
}

impl Entry {
    /// For an entry stored in the archive's own data section, check that
    /// `offset + length` lies inside it. Entries that point at other archive
    /// files (a game's `_dir.vpk` set) cannot be checked here and pass.
    fn check_within(&self, data_len: u64, name: &str) -> Result<()> {
        if self.archive_index != IN_THIS_FILE {
            return Ok(());
        }
        let end = u64::from(self.offset).saturating_add(u64::from(self.length));
        if end > data_len {
            bail!("VPK entry `{name}` points past the end of the file");
        }
        Ok(())
    }
}

/// True when the first bytes look like a VPK.
pub(super) fn has_signature(head: &[u8]) -> bool {
    head.get(..4)
        .is_some_and(|bytes| bytes == SIGNATURE.to_le_bytes())
}

/// Inspect an addon archive for its maps, title, and campaign definition.
///
/// # Errors
/// Fails when the header or directory is damaged: text that is not UTF-8, an
/// entry whose data lies outside the file, or an implausible number of files
/// or maps.
pub(super) fn inspect(path: &Path) -> Result<Summary> {
    let mut file = File::open(path)?;
    let (tree, data_start, file_len) = read_tree(&mut file)?;
    let data_len = file_len.saturating_sub(data_start);

    let mut summary = Summary::default();
    let mut seen_maps: HashSet<String> = HashSet::new();
    let mut entries: usize = 0;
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
                entries = entries.saturating_add(1);
                if entries > MAX_ENTRIES {
                    bail!("VPK lists implausibly many files (over {MAX_ENTRIES})");
                }
                entry.check_within(data_len, name)?;
                let dir = dir.trim();
                if ext.eq_ignore_ascii_case("bsp") && dir.eq_ignore_ascii_case("maps") {
                    if seen_maps.insert(name.to_string()) {
                        if seen_maps.len() > MAX_MAPS {
                            bail!("VPK lists implausibly many maps (over {MAX_MAPS})");
                        }
                        summary.maps.push(name.to_string());
                    }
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

/// Read a VPK's header and directory tree. Also returns where the archive's
/// own data section starts and the file's total length.
fn read_tree(file: &mut File) -> Result<(Vec<u8>, u64, u64)> {
    let file_len = file.metadata()?.len();
    let mut head = [0u8; 12];
    file.read_exact(&mut head)
        .context("file too short for a VPK header")?;
    if !has_signature(&head) {
        bail!("not a VPK file");
    }
    let version = u32::from_le_bytes(head.get(4..8).context("missing version")?.try_into()?);
    let tree_size = u32::from_le_bytes(head.get(8..12).context("missing tree size")?.try_into()?);
    let header_len: u64 = match version {
        1 => 12,
        2 => 28,
        v => bail!("unsupported VPK version {v}"),
    };
    if tree_size > MAX_TREE {
        bail!("VPK directory is implausibly large");
    }
    file.seek(SeekFrom::Start(header_len))?;
    let mut tree = vec![0u8; usize::try_from(tree_size)?];
    file.read_exact(&mut tree)
        .context("VPK directory is truncated")?;
    Ok((
        tree,
        header_len.saturating_add(u64::from(tree_size)),
        file_len,
    ))
}

/// Largest single file [`read_from_set`] will load.
const MAX_SET_FILE: u32 = 16 * 1024 * 1024;

/// Read one file out of a game's archive set: `pak01_dir.vpk` holds the
/// directory and `pak01_000.vpk`, `pak01_001.vpk`, ... hold the data.
/// `wanted` is a path inside the archive such as `resource/x.txt`; the match
/// ignores case. `Ok(None)` means the archive has no such file.
pub(super) fn read_from_set(dir_vpk: &Path, wanted: &str) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(dir_vpk)?;
    let (tree, data_start, _) = read_tree(&mut file)?;
    let wanted = wanted.to_lowercase();
    let mut cur = Cursor { buf: &tree, pos: 0 };
    let mut found: Option<Entry> = None;
    'walk: loop {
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
                let path = if dir.is_empty() {
                    format!("{name}.{ext}")
                } else {
                    format!("{dir}/{name}.{ext}")
                };
                if path.to_lowercase() == wanted {
                    found = Some(entry);
                    break 'walk;
                }
            }
        }
    }
    let Some(entry) = found else {
        return Ok(None);
    };
    let mut bytes = entry.preload;
    if entry.length > 0 {
        if entry.length > MAX_SET_FILE {
            bail!("{wanted} is implausibly large");
        }
        let mut data = vec![0u8; usize::try_from(entry.length)?];
        if entry.archive_index == IN_THIS_FILE {
            file.seek(SeekFrom::Start(
                data_start.saturating_add(u64::from(entry.offset)),
            ))?;
            file.read_exact(&mut data)?;
        } else {
            let stem = dir_vpk
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix("_dir.vpk"))
                .context("not a *_dir.vpk archive")?;
            let sibling = dir_vpk.with_file_name(format!("{stem}_{:03}.vpk", entry.archive_index));
            let mut archive = File::open(&sibling)
                .with_context(|| format!("missing archive {}", sibling.display()))?;
            archive.seek(SeekFrom::Start(u64::from(entry.offset)))?;
            archive.read_exact(&mut data)?;
        }
        bytes.extend_from_slice(&data);
    }
    Ok(Some(bytes))
}

/// Every `"key" "value"` pair in a Valve `KeyValues` file (nesting ignored),
/// keyed by the lowercased key. Used for the game's localization files.
pub(super) fn kv_pairs(text: &str) -> std::collections::HashMap<String, String> {
    let tokens = kv_tokens(text);
    let mut pairs = std::collections::HashMap::new();
    let mut i = 0usize;
    while let Some(token) = tokens.get(i) {
        match (token, tokens.get(i.saturating_add(1))) {
            (Some(key), Some(Some(value))) => {
                pairs.insert(key.to_lowercase(), value.clone());
                i = i.saturating_add(2);
            }
            _ => i = i.saturating_add(1),
        }
    }
    pairs
}

/// An entry's full contents (preload bytes plus the data section), as text.
fn read_entry(file: &mut File, data_start: u64, entry: Entry) -> String {
    let mut bytes = entry.preload;
    if entry.length > 0 && entry.archive_index == IN_THIS_FILE && entry.length < 4 * 1024 * 1024 {
        let Ok(length) = usize::try_from(entry.length) else {
            return String::from_utf8_lossy(&bytes).into_owned();
        };
        let mut rest = vec![0u8; length];
        if file
            .seek(SeekFrom::Start(
                data_start.saturating_add(u64::from(entry.offset)),
            ))
            .and_then(|_| file.read_exact(&mut rest))
            .is_ok()
        {
            bytes.extend_from_slice(&rest);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Tokens of a Valve `KeyValues` file: quoted strings, bare words, and the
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
    tokens.windows(2).find_map(|w| match w {
        [Some(k), Some(v)] if k.eq_ignore_ascii_case(key) && !v.trim().is_empty() => {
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
        let (Some(key), Some(Some(map))) = (token, tokens.get(i.saturating_add(1))) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("Map") || map.trim().is_empty() {
            continue;
        }
        let display = match (
            tokens.get(i.saturating_add(2)),
            tokens.get(i.saturating_add(3)),
        ) {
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

/// Compare with digit runs as numbers, so "m2" sorts before "m10". Letters
/// compare without regard to case. Allocates nothing.
pub(super) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    // True while both sides are inside the same run of non-digits.
    let mut in_text = false;
    loop {
        let (x, y) = match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => (x, y),
        };
        match (x.is_ascii_digit(), y.is_ascii_digit()) {
            (true, true) => {
                let ord = digit_runs_cmp(&mut a, &mut b);
                if ord.is_ne() {
                    return ord;
                }
                in_text = false;
            }
            // One run of letters ended while the other goes on: it is shorter.
            (true, false) | (false, true) if in_text => {
                return if x.is_ascii_digit() {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            _ => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord.is_ne() {
                    return ord;
                }
                a.next();
                b.next();
                in_text = !x.is_ascii_digit();
            }
        }
    }
}

/// Consume one run of digits from each side and compare them as numbers
/// (leading zeros ignored).
fn digit_runs_cmp(
    a: &mut std::iter::Peekable<std::str::Chars<'_>>,
    b: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Ordering {
    while a.next_if_eq(&'0').is_some() {}
    while b.next_if_eq(&'0').is_some() {}
    // The longer number is larger; with equal lengths the first differing digit decides.
    let mut first_diff = Ordering::Equal;
    loop {
        match (
            a.next_if(char::is_ascii_digit),
            b.next_if(char::is_ascii_digit),
        ) {
            (Some(x), Some(y)) => {
                if first_diff.is_eq() {
                    first_diff = x.cmp(&y);
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return first_diff,
        }
    }
}

/// Reader over the VPK directory tree.
struct Cursor<'a> {
    /// Directory bytes.
    buf: &'a [u8],
    /// Current byte offset.
    pos: usize,
}

impl<'a> Cursor<'a> {
    /// Consume a fixed number of directory bytes.
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let out = self
            .buf
            .get(self.pos..self.pos.saturating_add(n))
            .context("VPK directory is truncated")?;
        self.pos = self.pos.saturating_add(n);
        Ok(out)
    }

    /// Consume a null-terminated directory string.
    fn cstr(&mut self) -> Result<&'a str> {
        let rest = self
            .buf
            .get(self.pos..)
            .context("VPK directory is truncated")?;
        let len = rest
            .iter()
            .position(|&b| b == 0)
            .context("VPK directory is truncated")?;
        self.pos = self.pos.saturating_add(len).saturating_add(1);
        std::str::from_utf8(rest.get(..len).context("VPK directory is truncated")?)
            .context("VPK directory has a name that is not valid text")
    }

    /// Consume an entry header and its preload data.
    fn entry(&mut self) -> Result<Entry> {
        let b = self.take(18)?;
        let preload_len = usize::from(u16::from_le_bytes(
            b.get(4..6).context("missing preload length")?.try_into()?,
        ));
        let entry = Entry {
            archive_index: u16::from_le_bytes(
                b.get(6..8).context("missing archive index")?.try_into()?,
            ),
            offset: u32::from_le_bytes(b.get(8..12).context("missing entry offset")?.try_into()?),
            length: u32::from_le_bytes(b.get(12..16).context("missing entry length")?.try_into()?),
            preload: Vec::new(),
        };
        let preload = self.take(preload_len)?.to_vec();
        Ok(Entry { preload, ..entry })
    }
}

/// VPK parsing tests and shared fixture.
#[cfg(test)]
pub mod tests {
    use super::*;

    /// Encode a minimal directory entry for a fixture.
    fn entry_bytes(preload: &[u8], length: u32) -> Vec<u8> {
        entry_at(preload, IN_THIS_FILE, 0, length)
    }

    /// Encode a directory entry with an explicit archive index and data range.
    fn entry_at(preload: &[u8], archive: u16, offset: u32, length: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes()); // crc
        b.extend_from_slice(
            &u16::try_from(preload.len())
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        b.extend_from_slice(&archive.to_le_bytes());
        b.extend_from_slice(&offset.to_le_bytes());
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

        wrap(&tree, b"BSP!BSP!")
    }

    /// A v1 VPK file around a directory tree and a data section.
    fn wrap(tree: &[u8], data: &[u8]) -> Vec<u8> {
        let mut vpk = Vec::new();
        vpk.extend_from_slice(&SIGNATURE.to_le_bytes());
        vpk.extend_from_slice(&1u32.to_le_bytes());
        vpk.extend_from_slice(&u32::try_from(tree.len()).unwrap_or(u32::MAX).to_le_bytes());
        vpk.extend_from_slice(tree);
        vpk.extend_from_slice(data);
        vpk
    }

    /// Inspect `bytes` as a VPK file in a scratch location.
    fn inspect_bytes(tag: &str, bytes: &[u8]) -> Result<Summary> {
        let path = std::env::temp_dir().join(format!("l4d2d-vpk-{tag}-{}", std::process::id()));
        std::fs::write(&path, bytes)?;
        let out = inspect(&path);
        let _ = std::fs::remove_file(&path);
        out
    }

    /// A name that is not UTF-8 is an error, not the end of the listing.
    #[test]
    fn invalid_utf8_name_is_an_error() {
        let mut tree = b"bsp\0maps\0".to_vec();
        tree.extend_from_slice(&[0xff, 0xfe, 0]);
        tree.extend(entry_bytes(&[], 4));
        tree.extend_from_slice(b"\0\0\0");
        let err = inspect_bytes("utf8", &wrap(&tree, b"BSP!")).unwrap_err();
        assert!(err.to_string().contains("not valid text"), "{err:#}");
    }

    /// Data that lies outside the file is an error; other archives are exempt.
    #[test]
    fn entry_ranges_must_fit_the_file() {
        let tree_with = |entry: Vec<u8>| {
            let mut tree = b"bsp\0maps\0m1\0".to_vec();
            tree.extend(entry);
            tree.extend_from_slice(b"\0\0\0");
            tree
        };
        // Fits exactly.
        let ok = tree_with(entry_at(&[], IN_THIS_FILE, 4, 4));
        assert!(inspect_bytes("fit", &wrap(&ok, b"BSP!BSP!")).is_ok());
        // One byte too long.
        let long = tree_with(entry_at(&[], IN_THIS_FILE, 4, 5));
        let err = inspect_bytes("long", &wrap(&long, b"BSP!BSP!")).unwrap_err();
        assert!(err.to_string().contains("past the end"), "{err:#}");
        // The sum would overflow a 32-bit number.
        let wrap32 = tree_with(entry_at(&[], IN_THIS_FILE, u32::MAX, u32::MAX));
        assert!(inspect_bytes("wrap32", &wrap(&wrap32, b"BSP!")).is_err());
        // Data in another archive file cannot be checked here.
        let other = tree_with(entry_at(&[], 3, u32::MAX, u32::MAX));
        assert!(inspect_bytes("other", &wrap(&other, b"")).is_ok());
    }

    /// Too many files, or too many distinct maps, is refused.
    #[test]
    fn counts_are_capped() {
        let mut tree = b"bsp\0maps\0".to_vec();
        for n in 0..=MAX_MAPS {
            tree.extend_from_slice(format!("m{n}\0").as_bytes());
            tree.extend(entry_at(&[], 1, 0, 0));
        }
        tree.extend_from_slice(b"\0\0\0");
        let err = inspect_bytes("maps", &wrap(&tree, b"")).unwrap_err();
        assert!(err.to_string().contains("many maps"), "{err:#}");
        // Exactly the cap is fine, and the same name twice counts once.
        let mut tree = b"bsp\0maps\0".to_vec();
        for n in 0..MAX_MAPS {
            tree.extend_from_slice(format!("m{n}\0").as_bytes());
            tree.extend(entry_at(&[], 1, 0, 0));
        }
        tree.extend_from_slice(b"m0\0");
        tree.extend(entry_at(&[], 1, 0, 0));
        tree.extend_from_slice(b"\0\0\0");
        assert_eq!(
            inspect_bytes("maps-ok", &wrap(&tree, b""))
                .unwrap()
                .maps
                .len(),
            MAX_MAPS
        );

        let mut tree = b"dat\0stuff\0".to_vec();
        for n in 0..=MAX_ENTRIES {
            tree.extend_from_slice(format!("f{n}\0").as_bytes());
            tree.extend(entry_at(&[], 1, 0, 0));
        }
        tree.extend_from_slice(b"\0\0\0");
        let err = inspect_bytes("files", &wrap(&tree, b"")).unwrap_err();
        assert!(err.to_string().contains("many files"), "{err:#}");
    }

    /// The old allocating comparison, kept to check the new one against.
    fn natural_cmp_reference(a: &str, b: &str) -> Ordering {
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

    /// The allocation-free comparison orders exactly like the old one.
    #[test]
    fn natural_cmp_matches_the_reference() {
        let names = [
            "", "m", "M", "m1", "m01", "m2", "m10", "m1a", "m1b", "ab1", "ab!", "ab", "abc",
            "ab1c", "1", "01", "001", "0", "00", "9", "10", "a9", "a10", "A10", "1a", "a1b2",
            "a1b10", "x_m1", "x_m1_b", "x-m1", "dbd_m2", "DBD_M2", "m007x", "m7x", "m7", "m 7",
        ];
        for a in names {
            for b in names {
                assert_eq!(
                    natural_cmp(a, b),
                    natural_cmp_reference(a, b),
                    "{a:?} vs {b:?}"
                );
            }
        }
    }

    /// Reads map names and the addon title from a fixture.
    #[test]
    fn reads_maps_and_title() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("l4d2d-vpk-test-{}", std::process::id()));
        std::fs::write(&dir, sample())?;
        let summary = inspect(&dir)?;
        std::fs::remove_file(&dir)?;
        anyhow::ensure!(
            summary.maps == vec!["dbd_m1", "dbd_m2"],
            "unexpected maps: {:?}",
            summary.maps
        );
        anyhow::ensure!(
            summary.title.as_deref() == Some("Dead Before Dawn"),
            "unexpected title: {:?}",
            summary.title
        );
        Ok(())
    }

    /// Extracts campaign titles and unique chapter maps.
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

    /// Sorts numeric map suffixes naturally.
    #[test]
    fn natural_order() {
        let mut v = vec!["m10", "m2", "M1", "m02b"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["M1", "m2", "m02b", "m10"]);
    }

    /// Rejects an unrelated file signature.
    #[test]
    fn rejects_non_vpk() {
        assert!(!has_signature(b"PK\x03\x04"));
    }
}
