//! Steam Workshop lookups: turn links, IDs and collections into the list of
//! files to download, including each item's "Required items" and the other
//! parts of multi-part uploads. Ported from references/l4d2-download.py.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::net::download::{human_size, read_capped};
use crate::net::fetch::Fetcher;

/// Base URL for Steam's remote storage API.
const API: &str = "https://api.steampowered.com/ISteamRemoteStorage";
/// How deep collections inside collections are followed.
const MAX_DEPTH: usize = 5;
/// Steam's file type for a collection.
const COLLECTION: i64 = 2;
/// Most items one run installs; links beyond it are reported as skipped.
pub const MAX_ITEMS: usize = 50;
/// The reason shown for an item left out by [`MAX_ITEMS`].
const TOO_MANY: &str = "too many items in one run";
/// A run may download this many times the per-file limit in total.
const RUN_SIZE_FACTOR: u64 = 4;
/// Most items collections may expand to before the lookup is refused. Items
/// past [`MAX_ITEMS`] are only looked up, then reported as skipped.
const MAX_EXPANDED: usize = 500;
/// Largest Steam page or API answer that is read (4 MiB).
const MAX_BODY: usize = 4 * 1024 * 1024;

/// Metadata returned by Steam for a workshop item.
#[derive(Clone, Debug)]
pub struct Item {
    /// Published file identifier.
    pub id: String,
    /// Steam's result code; 1 means OK.
    pub result: i64,
    /// Display title supplied by Steam.
    pub title: String,
    /// Download URL, when available.
    pub file_url: Option<String>,
    /// Download size in bytes.
    pub file_size: u64,
    /// When Steam last changed the item (Unix seconds), if it says.
    pub time_updated: Option<u64>,
    /// Why this item is left out of the run, when it is.
    pub skip: Option<String>,
    /// Combined short and full descriptions.
    description: String,
}

impl Item {
    /// A stand-in for an item that was found but is not looked up or
    /// downloaded, so that it shows up as skipped.
    fn skipped(id: String, reason: &str) -> Self {
        Self {
            title: format!("Workshop item {id}"),
            id,
            result: 1,
            file_url: None,
            file_size: 0,
            time_updated: None,
            skip: Some(reason.to_string()),
            description: String::new(),
        }
    }

    /// An item with the given download, for tests elsewhere.
    #[cfg(test)]
    pub fn for_test(id: &str, file_url: &str, file_size: u64) -> Self {
        Self {
            id: id.to_string(),
            result: 1,
            title: format!("Test item {id}"),
            file_url: Some(file_url.to_string()),
            file_size,
            time_updated: None,
            skip: None,
            description: String::new(),
        }
    }
}

/// Whether `id` is safe to use in a file name: 1 to 20 ASCII digits.
pub fn valid_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Mark every installable item past [`MAX_ITEMS`] as skipped.
fn mark_excess(items: &mut [Item]) {
    let mut kept: usize = 0;
    for item in items
        .iter_mut()
        .filter(|i| i.skip.is_none() && i.result == 1)
    {
        if kept >= MAX_ITEMS {
            item.skip = Some(TOO_MANY.to_string());
        } else {
            kept = kept.saturating_add(1);
        }
    }
}

/// Apply the caps on one run, in order: at most [`MAX_ITEMS`] items, and a
/// total declared size of at most 4 times `max_bytes`. Items over either cap
/// are marked as skipped with a plain reason; the rest are untouched.
pub fn limit_run(items: &mut [Item], max_bytes: u64) {
    mark_excess(items);
    let budget = max_bytes.saturating_mul(RUN_SIZE_FACTOR);
    let mut total: u64 = 0;
    for item in items
        .iter_mut()
        .filter(|i| i.skip.is_none() && i.result == 1)
    {
        let next = total.saturating_add(item.file_size);
        if next > budget {
            item.skip = Some(format!(
                "together the items are too big for one run (the limit is {})",
                human_size(budget)
            ));
        } else {
            total = next;
        }
    }
}

/// Workshop IDs in `input` (links, bare IDs, or several of them), in order,
/// without repeats. An ID is a standalone run of 8 to 12 digits.
pub fn extract_ids(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in input.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if (8..=12).contains(&token.len())
            && token.bytes().all(|b| b.is_ascii_digit())
            && !out.iter().any(|t| t == token)
        {
            out.push(token.to_string());
        }
    }
    out
}

/// Workshop IDs linked from `text` (steamcommunity.com item URLs).
fn linked_ids(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for rest in text.split("steamcommunity.com/").skip(1) {
        let Some(rest) = ["sharedfiles/filedetails/?id=", "workshop/filedetails/?id="]
            .iter()
            .find_map(|p| rest.strip_prefix(p))
        else {
            continue;
        };
        let digits: String = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .take(12)
            .collect();
        if digits.len() >= 8 && !out.contains(&digits) {
            out.push(digits);
        }
    }
    out
}

/// The inside of `<div id="RequiredItems">` on an item's community page.
fn required_section(html: &str) -> Option<&str> {
    let id_at = html.find("id=\"RequiredItems\"")?;
    let tag_start = html.get(..id_at)?.rfind('<')?;
    if !html.get(tag_start..)?.starts_with("<div") {
        return None;
    }
    let after_id = html.get(id_at..)?;
    let body_start = id_at.checked_add(after_id.find('>')?)?.checked_add(1)?;
    let mut depth = 1usize;
    let mut pos = body_start;
    loop {
        let rest = html.get(pos..)?;
        let open = rest.find("<div");
        let close = rest.find("</div");
        match (open, close) {
            (Some(o), Some(c)) if o < c => {
                depth = depth.checked_add(1)?;
                pos = pos.checked_add(o)?.checked_add(4)?;
            }
            (_, Some(c)) => {
                depth = depth.checked_sub(1)?;
                let end = pos.checked_add(c)?;
                if depth == 0 {
                    return html.get(body_start..end);
                }
                pos = end.checked_add(5)?;
            }
            _ => return html.get(body_start..),
        }
    }
}

/// Titles like "Campaign (Part 2/3)".
fn is_multipart(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower.split("part").skip(1).any(|rest| {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        rest.get(digits..)
            .map(|s| s.trim_start_matches(|c: char| c.is_ascii_whitespace()))
            .and_then(|s| s.strip_prefix('/'))
            .map(|s| s.trim_start_matches(|c: char| c.is_ascii_whitespace()))
            .is_some_and(|s| s.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    })
}

/// Steam's file URL for a collection is only its preview image.
pub fn is_preview_url(url: &str) -> bool {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?']).next())
        .is_some_and(|host| host.contains("images.steamusercontent.com"))
}

/// Read a JSON string or number as text, defaulting to an empty string.
fn text(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Read a JSON number or numeric string, defaulting to zero.
fn number(v: &Value, key: &str) -> i64 {
    match &v[key] {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Submit a form to the Steam API at `api` and decode its JSON response.
async fn post(
    fetcher: &Fetcher,
    api: &str,
    method: &str,
    form: Vec<(String, String)>,
) -> Result<Value> {
    let url = format!("{api}/{method}/v1/");
    let resp = fetcher
        .send(&|c: &reqwest::Client| c.post(&url).form(&form))
        .await
        .with_context(|| format!("Steam API {method} failed"))?;
    let body = read_capped(resp, MAX_BODY)
        .await
        .with_context(|| format!("Steam API {method} failed"))?;
    serde_json::from_slice(&body)
        .with_context(|| format!("Steam API {method} sent an answer that is not JSON"))
}

/// Children of a collection as (id, file type). `Ok` with nothing in it means
/// `id` is not a collection; a failed lookup is an error.
async fn collection_children(fetcher: &Fetcher, api: &str, id: &str) -> Result<Vec<(String, i64)>> {
    let form = vec![
        ("collectioncount".to_string(), "1".to_string()),
        ("publishedfileids[0]".to_string(), id.to_string()),
    ];
    let payload = post(fetcher, api, "GetCollectionDetails", form).await?;
    Ok(payload
        .pointer("/response/collectiondetails/0/children")
        .and_then(Value::as_array)
        .map_or_default(|children| {
            children
                .iter()
                .filter_map(|c| {
                    let id = text(c, "publishedfileid");
                    (!id.is_empty()).then(|| (id, number(c, "filetype")))
                })
                .collect()
        }))
}

/// Replace collections with their items, following nested collections.
///
/// # Errors
/// Returns an error if Steam cannot be asked about a collection (a network or
/// status error, which is different from "not a collection"), or if the
/// collections hold more than 500 items.
pub async fn expand(fetcher: &Fetcher, ids: &[String]) -> Result<Vec<String>> {
    expand_at(fetcher, API, ids).await
}

/// [`expand`] against the API at `api`.
async fn expand_at(fetcher: &Fetcher, api: &str, ids: &[String]) -> Result<Vec<String>> {
    let mut seen: HashSet<String> = ids.iter().cloned().collect();
    expand_inner(fetcher, api, ids.to_vec(), 0, &mut seen).await
}

/// Recursively expand collections while avoiding already-seen identifiers.
fn expand_inner<'a>(
    fetcher: &'a Fetcher,
    api: &'a str,
    ids: Vec<String>,
    depth: usize,
    seen: &'a mut HashSet<String>,
) -> Pin<Box<dyn Future<Output = Result<Vec<String>>> + Send + 'a>> {
    Box::pin(async move {
        let mut out = Vec::new();
        for id in ids {
            let children = collection_children(fetcher, api, &id).await?;
            if children.is_empty() {
                out.push(id);
                continue;
            }
            for (child, kind) in children {
                if !seen.insert(child.clone()) {
                    continue;
                }
                if kind == COLLECTION && depth < MAX_DEPTH {
                    out.extend(
                        expand_inner(fetcher, api, vec![child], depth.saturating_add(1), seen)
                            .await?,
                    );
                } else {
                    out.push(child);
                }
                if out.len() > MAX_EXPANDED {
                    bail!("the collections hold more than {MAX_EXPANDED} items");
                }
            }
        }
        Ok(out)
    })
}

/// Metadata for workshop items.
///
/// # Errors
/// Returns an error if the request fails, Steam omits item details, or an item
/// has an id that is not a plain number.
pub async fn details(fetcher: &Fetcher, ids: &[String]) -> Result<Vec<Item>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut form = vec![("itemcount".to_string(), ids.len().to_string())];
    for (i, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{i}]"), id.clone()));
    }
    let payload = post(fetcher, API, "GetPublishedFileDetails", form).await?;
    let items = payload
        .pointer("/response/publishedfiledetails")
        .and_then(Value::as_array)
        .context("Steam returned no item details")?;
    items.iter().map(item_from).collect()
}

/// Build an [`Item`] from one entry of Steam's answer. The id ends up in a
/// file name, so anything that is not a plain number is refused.
fn item_from(d: &Value) -> Result<Item> {
    let id = text(d, "publishedfileid");
    if !valid_id(&id) {
        bail!("Steam returned an item with an id that is not a plain number");
    }
    let title = text(d, "title");
    Ok(Item {
        title: if title.is_empty() {
            format!("Workshop item {id}")
        } else {
            title
        },
        id,
        result: number(d, "result"),
        file_url: Some(text(d, "file_url")).filter(|u| !u.is_empty()),
        file_size: u64::try_from(number(d, "file_size")).unwrap_or(0),
        time_updated: u64::try_from(number(d, "time_updated"))
            .ok()
            .filter(|&t| t > 0),
        skip: None,
        description: format!(
            "{}\n{}",
            text(d, "short_description"),
            text(d, "description")
        ),
    })
}

/// Add every item's required items (from its community page) and, for
/// "Part N/M" uploads, the other parts linked from its description. At most
/// [`MAX_ITEMS`] items are followed; links beyond that come back marked as
/// skipped ("too many items in one run") instead of being looked up.
///
/// # Errors
/// Returns an error if a workshop page or item lookup fails, or if Steam omits
/// details for a required item.
pub async fn with_required(
    fetcher: &Fetcher,
    mut items: Vec<Item>,
    mut note: impl FnMut(String),
) -> Result<Vec<Item>> {
    let mut seen: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
    let mut index: usize = 0;
    while let Some(item) = items.get(index).cloned() {
        index = index.saturating_add(1);
        if index > MAX_ITEMS {
            // Items this far down are skipped anyway; do not read their pages.
            break;
        }
        if item.skip.is_some() {
            continue;
        }
        if item.result != 1 {
            // Removed or private: there is no page to read, and the item is
            // reported as skipped later.
            continue;
        }
        note(format!("Checking required items of {}...", item.title));
        let page_url = format!(
            "https://steamcommunity.com/sharedfiles/filedetails/?id={}",
            item.id
        );
        let resp = fetcher
            .send(&|c: &reqwest::Client| c.get(&page_url))
            .await
            .with_context(|| format!("could not open the Workshop page of {}", item.id))?;
        let page = String::from_utf8_lossy(
            &read_capped(resp, MAX_BODY)
                .await
                .with_context(|| format!("could not read the Workshop page of {}", item.id))?,
        )
        .into_owned();
        let mut linked = required_section(&page).map_or_default(linked_ids);
        if is_multipart(&item.title) {
            for id in linked_ids(&item.description) {
                if !linked.contains(&id) {
                    linked.push(id);
                }
            }
        }
        linked.truncate(MAX_ITEMS);
        let new_ids: Vec<String> = expand(fetcher, &linked)
            .await?
            .into_iter()
            .filter(|id| valid_id(id) && !seen.contains(id))
            .collect();
        if new_ids.is_empty() {
            continue;
        }
        // Only as many as fit in this run are looked up; the rest are listed
        // as skipped so the admin sees them.
        let room = MAX_ITEMS.saturating_sub(items.len());
        let leftover: Vec<String> = new_ids.iter().skip(room).take(MAX_ITEMS).cloned().collect();
        let new_ids: Vec<String> = new_ids.into_iter().take(room).collect();
        if !new_ids.is_empty() {
            let extra = details(fetcher, &new_ids).await?;
            let got: HashSet<&str> = extra.iter().map(|i| i.id.as_str()).collect();
            if got != new_ids.iter().map(String::as_str).collect() {
                bail!("Steam did not return details for all required items");
            }
            seen.extend(new_ids);
            items.extend(extra);
        }
        for id in leftover {
            seen.insert(id.clone());
            items.push(Item::skipped(id, TOO_MANY));
        }
    }
    mark_excess(&mut items);
    Ok(items)
}

/// Unit tests for parsing workshop metadata.
#[cfg(test)]
mod tests {
    use super::*;

    /// Extract IDs without duplicates or partial numeric tokens.
    #[test]
    fn ids_from_links_and_lists() {
        assert_eq!(
            extract_ids("https://steamcommunity.com/sharedfiles/filedetails/?id=3079158071&x=1"),
            vec!["3079158071"]
        );
        assert_eq!(
            extract_ids("123456789, 123456789 2345678901 1234567 1234567890123 abc12345678"),
            vec!["123456789", "2345678901"]
        );
    }

    /// Limit linked required items to the corresponding HTML panel.
    #[test]
    fn required_items_panel_only() {
        let html = r#"<a href="https://steamcommunity.com/sharedfiles/filedetails/?id=11111111">x</a>
            <div class="x" id="RequiredItems"><div><a href="https://steamcommunity.com/workshop/filedetails/?id=22222222">a</a></div>
            <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=33333333">b</a></div>
            <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=44444444">after</a>"#;
        let section = required_section(html).unwrap_or_default();
        assert_eq!(linked_ids(section), vec!["22222222", "33333333"]);
        assert!(required_section("<p>none</p>").is_none());
    }

    /// Recognize multipart campaign titles.
    #[test]
    fn multipart_titles() {
        assert!(is_multipart("Big Campaign (Part 2/3)"));
        assert!(is_multipart("big campaign part1 / 2"));
        assert!(!is_multipart("Part of the story"));
        assert!(!is_multipart("Department 2"));
    }

    /// A plain item for the cap tests.
    fn item(n: usize, size: u64) -> Item {
        Item::for_test(
            &format!("{}", n.saturating_add(10_000_000)),
            "http://x/",
            size,
        )
    }

    /// Only plain numbers may become file names.
    #[test]
    fn ids_must_be_digits() {
        assert!(valid_id("3079158071"));
        assert!(valid_id(&"9".repeat(20)));
        assert!(!valid_id(&"9".repeat(21)));
        assert!(!valid_id(""));
        assert!(!valid_id("../../etc/x"));
        assert!(!valid_id("123 456"));
        assert!(!valid_id("12a"));
        assert!(!valid_id("\u{663}\u{664}"));
    }

    /// An item with a bad id is refused when built from Steam's answer; the
    /// update time is read when present.
    #[test]
    fn items_from_steam_answers() {
        let bad = serde_json::json!({"publishedfileid": "../evil", "result": 1});
        assert!(item_from(&bad).is_err());
        let good = serde_json::json!({
            "publishedfileid": "12345678", "result": 1, "title": "T",
            "file_size": "10", "time_updated": 1_700_000_000
        });
        let got = item_from(&good).unwrap();
        assert_eq!(got.time_updated, Some(1_700_000_000));
        assert_eq!(got.file_size, 10);
        let none = serde_json::json!({"publishedfileid": "12345678", "result": 1});
        assert_eq!(item_from(&none).unwrap().time_updated, None);
    }

    /// No more than 50 items per run; the rest say why they were skipped.
    #[test]
    fn item_count_is_capped() {
        let mut items: Vec<Item> = (0..60).map(|n| item(n, 1)).collect();
        // An item Steam has no file for does not use up a place.
        items[0].result = 9;
        limit_run(&mut items, 1 << 20);
        let skipped: Vec<_> = items.iter().filter(|i| i.skip.is_some()).collect();
        assert_eq!(skipped.len(), 60 - MAX_ITEMS - 1);
        assert!(
            skipped
                .iter()
                .all(|i| i.skip.as_deref() == Some("too many items in one run"))
        );
        assert!(items[..=MAX_ITEMS].iter().all(|i| i.skip.is_none()));
    }

    /// The declared sizes of a run add up to at most 4 times the file limit.
    #[test]
    fn total_size_is_capped() {
        let mut items: Vec<Item> = (0..4).map(|n| item(n, 150)).collect();
        items.push(item(4, 100));
        limit_run(&mut items, 100);
        // 150 + 150 = 300 fits in 400; a third 150 would make 450; the 100 fits.
        let skipped: Vec<bool> = items.iter().map(|i| i.skip.is_some()).collect();
        assert_eq!(skipped, vec![false, false, true, true, false]);
        assert!(
            items[2]
                .skip
                .as_deref()
                .is_some_and(|why| why.contains("too big for one run"))
        );
    }

    /// A failed lookup is an error; "not a collection" is only a good answer
    /// with no children.
    #[tokio::test]
    async fn lookup_errors_are_not_collections() {
        use std::io::Write;
        use std::net::TcpStream;

        use crate::net::testing::{read_request, serve};

        let reply = |status: &'static str, body: &'static str| {
            serve(move |mut s: TcpStream| {
                read_request(&mut s);
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            })
            .0
        };
        let f = Fetcher::new().unwrap();
        let id = "12345678";

        let missing = reply("404 Not Found", "");
        let api = missing.trim_end_matches('/');
        let err = collection_children(&f, api, id).await.unwrap_err();
        assert!(format!("{err:#}").contains("failed"), "{err:#}");
        assert!(expand_at(&f, api, &[id.to_string()]).await.is_err());

        let plain = reply(
            "200 OK",
            r#"{"response":{"collectiondetails":[{"publishedfileid":"12345678","result":9}]}}"#,
        );
        let api = plain.trim_end_matches('/');
        assert_eq!(collection_children(&f, api, id).await.unwrap().len(), 0);
        assert_eq!(
            expand_at(&f, api, &[id.to_string()]).await.unwrap(),
            vec![id]
        );

        let coll = reply(
            "200 OK",
            r#"{"response":{"collectiondetails":[{"children":[{"publishedfileid":"87654321","filetype":0}]}]}}"#,
        );
        let api = coll.trim_end_matches('/');
        let kids = collection_children(&f, api, id).await.unwrap();
        assert_eq!(kids, vec![("87654321".to_string(), 0)]);
    }

    /// Distinguish preview image URLs from downloadable files.
    #[test]
    fn preview_hosts() {
        assert!(is_preview_url(
            "https://images.steamusercontent.com/ugc/123/ABC/"
        ));
        assert!(!is_preview_url(
            "https://steamusercontent-a.akamaihd.net/ugc/123/ABC/"
        ));
    }
}

/// Against the real Steam: `WORKSHOP=<id> cargo test live_ -- --ignored --nocapture`.
#[cfg(test)]
mod live {
    use super::*;

    /// Look up a workshop item using the real Steam service.
    #[tokio::test]
    #[ignore = "talks to the real Steam; set WORKSHOP"]
    async fn live_workshop_lookup() -> Result<()> {
        let f = Fetcher::new()?;
        let input = std::env::var("WORKSHOP").context("set WORKSHOP to a Workshop link or ID")?;
        let ids = expand(&f, &extract_ids(&input)).await?;
        let items = details(&f, &ids).await?;
        for i in &items {
            println!(
                "before required: {} result {} title {:?}",
                i.id, i.result, i.title
            );
        }
        let items = with_required(&f, items, |n| println!("{n}")).await?;
        for i in &items {
            println!(
                "{} | {} | result {} | {} bytes | url: {}",
                i.id,
                i.title,
                i.result,
                i.file_size,
                i.file_url.is_some()
            );
        }
        anyhow::ensure!(!items.is_empty(), "workshop lookup returned no items");
        Ok(())
    }

    /// Downloads for real into a temp dir (or `KEEP_DIR`, which is left in place): `WORKSHOP=<id> cargo test live_install -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads from the real Steam; set WORKSHOP"]
    async fn live_install() -> Result<()> {
        let f = Fetcher::new()?;
        let input = std::env::var("WORKSHOP").context("set WORKSHOP")?;
        let ids = expand(&f, &extract_ids(&input)).await?;
        let items = with_required(&f, details(&f, &ids).await?, |n| println!("{n}")).await?;
        let keep = std::env::var("KEEP_DIR").ok();
        let dir = keep.as_ref().map_or_else(
            || std::env::temp_dir().join(format!("l4d2d-live-{}", std::process::id())),
            std::path::PathBuf::from,
        );
        std::fs::create_dir_all(&dir)?;
        let mut last = String::new();
        let outcomes =
            crate::maps::install::add_workshop(&dir, &f, items, 1 << 30, |s| last = s).await;
        println!("last progress: {last}");
        for o in &outcomes {
            println!(
                "{}: {:?}",
                o.label,
                o.result.as_ref().map(|d| match d {
                    crate::maps::install::Done::Installed(m)
                    | crate::maps::install::Done::Updated(m) => format!(
                        "{} {} bytes, title {:?}, mission {:?}, maps {:?}",
                        m.file, m.size, m.title, m.mission, m.maps
                    ),
                    crate::maps::install::Done::Current => "current".into(),
                })
            );
        }
        let listed = crate::maps::installed::list(&dir)?;
        let ids = crate::maps::installed::workshop_ids(&listed);
        for c in crate::maps::installed::group(listed, &std::collections::HashMap::new()) {
            println!(
                "campaign {:?}: {} file(s), maps {:?}",
                c.title,
                c.files.len(),
                c.maps
            );
        }
        println!("workshop ids on disk: {ids:?}");
        if keep.is_none() {
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// Verify that a Steam API request succeeds through the DPI proxy.
    #[tokio::test]
    #[ignore = "talks to the real Steam through dpi-proxy"]
    async fn live_request_through_dpi_proxy() -> Result<()> {
        let f = Fetcher::new()?;
        let client = f.proxied_for_test().await?;
        let resp = client
            .get("https://api.steampowered.com/ISteamWebAPIUtil/GetServerInfo/v1/")
            .send()
            .await?;
        println!("through dpi-proxy: HTTP {}", resp.status());
        anyhow::ensure!(
            resp.status().is_success(),
            "request failed: {}",
            resp.status()
        );
        Ok(())
    }
}
