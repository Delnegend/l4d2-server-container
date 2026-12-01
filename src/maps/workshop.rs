//! Steam Workshop lookups: turn links, IDs and collections into the list of
//! files to download, including each item's "Required items" and the other
//! parts of multi-part uploads. Ported from references/l4d2-download.py.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::net::fetch::Fetcher;

/// Base URL for Steam's remote storage API.
const API: &str = "https://api.steampowered.com/ISteamRemoteStorage";
/// How deep collections inside collections are followed.
const MAX_DEPTH: usize = 5;
/// Steam's file type for a collection.
const COLLECTION: i64 = 2;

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
    /// Combined short and full descriptions.
    description: String,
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

/// Submit a form to the Steam API and decode its JSON response.
async fn post(fetcher: &Fetcher, method: &str, form: Vec<(String, String)>) -> Result<Value> {
    let url = format!("{API}/{method}/v1/");
    let resp = fetcher
        .send(&|c: &reqwest::Client| c.post(&url).form(&form))
        .await
        .with_context(|| format!("Steam API {method} failed"))?;
    Ok(resp.json().await?)
}

/// Children of a collection as (id, file type); empty when `id` is not one.
async fn collection_children(fetcher: &Fetcher, id: &str) -> Vec<(String, i64)> {
    let form = vec![
        ("collectioncount".to_string(), "1".to_string()),
        ("publishedfileids[0]".to_string(), id.to_string()),
    ];
    let Ok(payload) = post(fetcher, "GetCollectionDetails", form).await else {
        return Vec::new();
    };
    payload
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
        })
}

/// Replace collections with their items, following nested collections.
pub async fn expand(fetcher: &Fetcher, ids: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = ids.iter().cloned().collect();
    expand_inner(fetcher, ids.to_vec(), 0, &mut seen).await
}

/// Recursively expand collections while avoiding already-seen identifiers.
fn expand_inner<'a>(
    fetcher: &'a Fetcher,
    ids: Vec<String>,
    depth: usize,
    seen: &'a mut HashSet<String>,
) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
    Box::pin(async move {
        let mut out = Vec::new();
        for id in ids {
            let children = collection_children(fetcher, &id).await;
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
                        expand_inner(fetcher, vec![child], depth.saturating_add(1), seen).await,
                    );
                } else {
                    out.push(child);
                }
            }
        }
        out
    })
}

/// Metadata for workshop items.
///
/// # Errors
/// Returns an error if the request fails or Steam omits item details.
pub async fn details(fetcher: &Fetcher, ids: &[String]) -> Result<Vec<Item>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut form = vec![("itemcount".to_string(), ids.len().to_string())];
    for (i, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{i}]"), id.clone()));
    }
    let payload = post(fetcher, "GetPublishedFileDetails", form).await?;
    let items = payload
        .pointer("/response/publishedfiledetails")
        .and_then(Value::as_array)
        .context("Steam returned no item details")?;
    Ok(items
        .iter()
        .map(|d| {
            let id = text(d, "publishedfileid");
            let title = text(d, "title");
            Item {
                title: if title.is_empty() {
                    format!("Workshop item {id}")
                } else {
                    title
                },
                id,
                result: number(d, "result"),
                file_url: Some(text(d, "file_url")).filter(|u| !u.is_empty()),
                file_size: u64::try_from(number(d, "file_size")).unwrap_or(0),
                description: format!(
                    "{}\n{}",
                    text(d, "short_description"),
                    text(d, "description")
                ),
            }
        })
        .collect())
}

/// Add every item's required items (from its community page) and, for
/// "Part N/M" uploads, the other parts linked from its description.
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
        let page = fetcher
            .send(&|c: &reqwest::Client| c.get(&page_url))
            .await
            .with_context(|| format!("could not open the Workshop page of {}", item.id))?
            .text()
            .await?;
        let mut linked = required_section(&page).map_or_default(linked_ids);
        if is_multipart(&item.title) {
            for id in linked_ids(&item.description) {
                if !linked.contains(&id) {
                    linked.push(id);
                }
            }
        }
        let new_ids: Vec<String> = expand(fetcher, &linked)
            .await
            .into_iter()
            .filter(|id| !seen.contains(id))
            .collect();
        if new_ids.is_empty() {
            continue;
        }
        let extra = details(fetcher, &new_ids).await?;
        let got: HashSet<&str> = extra.iter().map(|i| i.id.as_str()).collect();
        if got != new_ids.iter().map(String::as_str).collect() {
            bail!("Steam did not return details for all required items");
        }
        seen.extend(new_ids);
        items.extend(extra);
    }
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
        let ids = expand(&f, &extract_ids(&input)).await;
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
        let ids = expand(&f, &extract_ids(&input)).await;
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
