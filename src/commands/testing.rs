//! Fixtures shared by the tests of the map commands.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::installed::{Campaign, CampaignFile};
use super::loaded::{Live, Loaded};
use super::screen::Screen;
use crate::names::{self, CampaignInfo, Catalog};

pub(super) fn campaign(n: usize, long: bool) -> Campaign {
    let title = if long {
        format!("Đêm Trắng {n} {}", "Dài ".repeat(120))
    } else {
        format!("Campaign {n}")
    };
    let file_name = if long {
        format!("{}.vpk", "x".repeat(90))
    } else {
        format!(
            "{}.vpk",
            3_000_000_000u64
                .checked_add(u64::try_from(n).unwrap())
                .unwrap()
        )
    };
    Campaign {
        title,
        files: (0..if long { 30 } else { 2 })
            .map(|k| CampaignFile {
                file: format!("{k}_{file_name}"),
                size: 900 * 1024 * 1024,
                modified: None,
            })
            .collect(),
        maps: (0..if long { 60 } else { 5 })
            .map(|k| (format!("map_{k}_{}", "m".repeat(60)), "Chương ".repeat(40)))
            .collect(),
    }
}

/// Official-looking campaigns with recognisable internal map names.
pub(super) fn stock(count: usize, long: bool) -> Vec<CampaignInfo> {
    (0..count)
        .map(|n| CampaignInfo {
            title: if long {
                format!("Official {n} {}", "Dài ".repeat(100))
            } else {
                format!("Official {n}")
            },
            chapters: (0..if long { 30 } else { 4 })
                .map(|k| names::Chapter {
                    map: format!("c{n}m{k}_secretmap"),
                    name: if long {
                        "Chương ".repeat(40)
                    } else {
                        format!("{k}: Chapter")
                    },
                })
                .collect(),
            custom: false,
            newest_file: None,
        })
        .collect()
}

/// Installed campaigns, plus 13 official ones, as the commands load them.
pub(super) fn loaded(installed: usize, long: bool) -> Loaded {
    let campaigns: Vec<Campaign> = (0..installed).map(|n| campaign(n, long)).collect();
    let catalog = Catalog::new(stock(13, long))
        .with_custom(campaigns.iter().map(names::custom_info).collect());
    Loaded {
        campaigns,
        catalog: Arc::new(catalog),
    }
}

/// A running server whose start time is unknown.
pub(super) fn running() -> Live {
    Live {
        status: "Server: **Running** on Dead Center - 1: Hotel, 0/8 players".to_string(),
        started: None,
    }
}

pub(super) fn chars(v: &Value) -> usize {
    v.as_str().map_or(0, |s| s.chars().count())
}

/// Discord's published limits for embeds and components.
pub(super) fn assert_within_limits(screen: &Screen, what: &str) {
    let e = serde_json::to_value(&screen.embed).unwrap();
    let mut total = chars(&e["title"])
        .checked_add(chars(&e["description"]))
        .unwrap();
    assert!(chars(&e["title"]) <= 256, "{what}: title");
    assert!(chars(&e["description"]) <= 4096, "{what}: description");
    let fields = e["fields"].as_array().cloned().unwrap_or_default();
    assert!(fields.len() <= 25, "{what}: fields");
    for f in &fields {
        assert!(chars(&f["name"]) <= 256, "{what}: field name");
        assert!(chars(&f["value"]) <= 1024, "{what}: field value");
        total = total
            .checked_add(chars(&f["name"]))
            .unwrap()
            .checked_add(chars(&f["value"]))
            .unwrap();
    }
    let footer = chars(&e["footer"]["text"]);
    assert!(footer <= 2048, "{what}: footer");
    total = total.checked_add(footer).unwrap();
    assert!(total <= 6000, "{what}: embed is {total} chars");

    let rows = serde_json::to_value(&screen.rows).unwrap();
    let rows = rows.as_array().unwrap();
    assert!(rows.len() <= 5, "{what}: rows");
    for row in rows {
        let comps = row["components"].as_array().unwrap();
        match comps[0]["type"].as_u64().unwrap() {
            2 => {
                assert!(comps.len() <= 5, "{what}: buttons per row");
                for b in comps {
                    assert!(chars(&b["custom_id"]) <= 100, "{what}: button id");
                    assert!(chars(&b["label"]) <= 80, "{what}: button label");
                }
            }
            3 => {
                assert_eq!(comps.len(), 1, "{what}: a menu fills its row");
                let menu = &comps[0];
                assert!(chars(&menu["custom_id"]) <= 100);
                assert!(chars(&menu["placeholder"]) <= 150);
                let options = menu["options"].as_array().unwrap();
                assert!((1..=25).contains(&options.len()), "{what}: options");
                for o in options {
                    assert!(chars(&o["label"]) <= 100, "{what}: option label");
                    assert!(chars(&o["value"]) <= 100, "{what}: option value");
                    assert!(chars(&o["description"]) <= 100, "{what}: option desc");
                }
            }
            other => panic!("{what}: unexpected component type {other}"),
        }
    }
}

/// A scratch `addons/` tree that is removed when dropped.
pub(super) struct Scratch(PathBuf);
impl Scratch {
    pub(super) fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("l4d2d-maps-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("addons/.incoming")).unwrap();
        Self(dir)
    }
    pub(super) fn addons(&self) -> PathBuf {
        self.0.join("addons")
    }
    pub(super) fn incoming(&self) -> PathBuf {
        self.0.join("addons/.incoming")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// The values of the options in a screen's first dropdown.
pub(super) fn option_values(screen: &Screen) -> Vec<String> {
    let rows = serde_json::to_value(&screen.rows).unwrap();
    rows[0]["components"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap().to_string())
        .collect()
}

/// Whether a screen has a dropdown.
pub(super) fn has_dropdown(screen: &Screen) -> bool {
    let rows = serde_json::to_value(&screen.rows).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .any(|r| r["components"][0]["type"] == 3)
}

/// The label and whether it is switched off, for every button on a screen.
pub(super) fn buttons(screen: &Screen) -> Vec<(String, bool)> {
    let rows = serde_json::to_value(&screen.rows).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["components"].as_array().unwrap().clone())
        .filter(|c| c["type"] == 2)
        .map(|c| {
            (
                c["label"].as_str().unwrap().to_string(),
                c["disabled"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

/// A screen shows no file name, Workshop ID or internal map name of `l`.
pub(super) fn assert_hides_internal_names(l: &Loaded, screen: &Screen, what: &str) {
    let mut secrets: Vec<String> = vec![".vpk".into(), "secretmap".into(), "map_0_".into()];
    secrets.extend(
        l.campaigns
            .iter()
            .flat_map(|c| c.files.iter().map(|f| f.file.clone())),
    );
    secrets.extend(
        l.campaigns
            .iter()
            .flat_map(|c| c.maps.iter().map(|(m, _)| m.clone())),
    );
    let shown = format!(
        "{}{}",
        serde_json::to_string(&screen.embed).unwrap(),
        serde_json::to_string(&screen.rows).unwrap()
    );
    for secret in &secrets {
        assert!(!shown.contains(secret.as_str()), "{what} shows `{secret}`");
    }
}
