//! Readable names for maps. The server reports and switches maps by internal
//! name (`c1m1_hotel`, `jh6`), which is not something to show people. This
//! module builds a catalog of every campaign and chapter with a display name:
//!
//! - **The game's own campaigns** are found from the `.bsp` files in its
//!   folders. Names come from the game's English text where it has them
//!   (Dead Center to The Parish); the others (The Passing to The Last Stand)
//!   use a small table of campaign titles and a tidied-up chapter name.
//! - **Installed addons** use the display names from their mission files, or
//!   "Chapter N" when they have none.
//!
//! Internal names stay in the catalog because switching needs them, and are
//! only ever used as a last resort when a map is not in the catalog at all.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use tracing::{info, warn};

use crate::maps::{self, Campaign};
use crate::state::AppState;
use crate::vpk;

/// Titles of the official campaigns the game's English text has no names for.
const STOCK_TITLES: &[(u32, &str)] = &[
    (6, "The Passing"),
    (7, "The Sacrifice"),
    (8, "No Mercy"),
    (9, "Crash Course"),
    (10, "Death Toll"),
    (11, "Dead Air"),
    (12, "Blood Harvest"),
    (13, "Cold Stream"),
    (14, "The Last Stand"),
];

/// One chapter of a campaign.
#[derive(Clone, Debug)]
pub struct Chapter {
    /// Internal map name, as `changelevel` wants it. Never shown to users.
    pub map: String,
    /// Display name.
    pub name: String,
}

/// A campaign and its chapters in play order.
#[derive(Clone, Debug)]
pub struct CampaignInfo {
    /// Display title.
    pub title: String,
    /// Chapters in play order.
    pub chapters: Vec<Chapter>,
    /// True for installed addons, false for the game's own campaigns.
    pub custom: bool,
    /// When the newest of an addon's files was written. A campaign newer than
    /// the running server has not been loaded by it yet.
    pub newest_file: Option<SystemTime>,
}

/// Every campaign the server could switch to, and a lookup from internal map
/// name to a readable label.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    /// The game's campaigns first, then the installed addons.
    campaigns: Vec<CampaignInfo>,
    /// How many of `campaigns` are the game's own.
    stock: usize,
    /// Lowercased internal map name to label.
    labels: HashMap<String, String>,
}

impl Catalog {
    /// A catalog of the game's own campaigns.
    pub fn new(stock: Vec<CampaignInfo>) -> Self {
        let mut catalog = Self {
            stock: stock.len(),
            campaigns: stock,
            labels: HashMap::new(),
        };
        catalog.index();
        catalog
    }

    /// The same catalog with the installed addons replaced by `custom`.
    pub fn with_custom(&self, custom: Vec<CampaignInfo>) -> Self {
        let mut campaigns: Vec<CampaignInfo> =
            self.campaigns.iter().take(self.stock).cloned().collect();
        campaigns.extend(custom);
        let mut catalog = Self {
            stock: self.stock,
            campaigns,
            labels: HashMap::new(),
        };
        catalog.index();
        catalog
    }

    /// Rebuild the label lookup. The game's own names win over an addon that
    /// reuses one of its map names.
    fn index(&mut self) {
        self.labels.clear();
        for campaign in &self.campaigns {
            for chapter in &campaign.chapters {
                self.labels
                    .entry(chapter.map.to_lowercase())
                    .or_insert_with(|| join_label(&campaign.title, &chapter.name));
            }
        }
    }

    /// All campaigns: the game's own, then installed addons.
    pub fn campaigns(&self) -> &[CampaignInfo] {
        &self.campaigns
    }

    /// How many of [`Catalog::campaigns`] are the game's own.
    pub const fn stock_count(&self) -> usize {
        self.stock
    }

    /// A readable label for an internal map name, like `Dead Center - 1: Hotel`.
    /// A map the catalog does not know is shown by its internal name, since
    /// that is all there is.
    pub fn label(&self, map: &str) -> String {
        self.labels
            .get(&map.to_lowercase())
            .cloned()
            .unwrap_or_else(|| map.to_string())
    }
}

/// A campaign and chapter as one label, like `Dead Center - 1: Hotel`. A
/// chapter that just repeats the campaign's name is not said twice.
pub fn join_label(campaign: &str, chapter: &str) -> String {
    if chapter.eq_ignore_ascii_case(campaign) {
        campaign.to_string()
    } else {
        format!("{campaign} - {chapter}")
    }
}

/// An installed campaign as catalog entry.
pub fn custom_info(campaign: &Campaign) -> CampaignInfo {
    let chapters = campaign
        .maps
        .iter()
        .enumerate()
        .map(|(i, (map, display))| {
            let display = display.trim();
            // A display name that is empty, a localization token, or just the
            // internal name says nothing.
            let name = if display.is_empty()
                || display.starts_with('#')
                || display.eq_ignore_ascii_case(map)
            {
                format!("Chapter {}", i.saturating_add(1))
            } else {
                display.to_string()
            };
            Chapter {
                map: map.clone(),
                name,
            }
        })
        .collect();
    CampaignInfo {
        title: campaign.title.clone(),
        chapters,
        custom: true,
        newest_file: campaign.files.iter().filter_map(|f| f.modified).max(),
    }
}

/// Split a leading run of digits off `s`.
fn split_number(s: &str) -> Option<(u32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    Some((s.get(..end)?.parse().ok()?, s.get(end..)?))
}

/// The campaign and chapter number of an official map name like
/// `c8m4_interior`.
fn stock_position(map: &str) -> Option<(u32, u32)> {
    let rest = map.strip_prefix('c')?;
    let (campaign, rest) = split_number(rest)?;
    let rest = rest.strip_prefix('m')?;
    let (chapter, rest) = split_number(rest)?;
    (rest.is_empty() || rest.starts_with('_')).then_some((campaign, chapter))
}

/// A chapter name made from its internal name, in the game's own style:
/// `c8m4_interior` becomes `4: Interior`.
fn derived_chapter_name(map: &str, chapter: u32) -> String {
    let rest = map.split_once('_').map_or("", |(_, rest)| rest);
    let words: Vec<String> = rest
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect();
    if words.is_empty() {
        format!("{chapter}: Chapter")
    } else {
        format!("{chapter}: {}", words.join(" "))
    }
}

/// Build the game's own campaigns from its map names and its localization
/// (lowercased token to text).
pub fn build_stock(tokens: &HashMap<String, String>, maps: &[String]) -> Vec<CampaignInfo> {
    let mut sorted: Vec<&String> = maps.iter().collect();
    sorted.sort();
    let mut grouped: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
    for map in sorted {
        // The sound-scape variant of a chapter is not a chapter of its own.
        if map.contains("sndscape") {
            continue;
        }
        if let Some((campaign, chapter)) = stock_position(map) {
            grouped
                .entry(campaign)
                .or_default()
                .entry(chapter)
                .or_insert_with(|| map.clone());
        }
    }
    grouped
        .into_iter()
        .map(|(campaign, chapters)| {
            let title = tokens
                .get(&format!("l4d360ui_campaignname_c{campaign}"))
                .cloned()
                .or_else(|| {
                    STOCK_TITLES
                        .iter()
                        .find(|(n, _)| *n == campaign)
                        .map(|(_, title)| (*title).to_string())
                })
                .unwrap_or_else(|| format!("Campaign {campaign}"));
            let chapters = chapters
                .into_iter()
                .map(|(chapter, map)| {
                    let name = tokens
                        .get(&format!("l4d360ui_levelname_coop_c{campaign}m{chapter}"))
                        .cloned()
                        .unwrap_or_else(|| derived_chapter_name(&map, chapter));
                    Chapter { map, name }
                })
                .collect();
            CampaignInfo {
                title,
                chapters,
                custom: false,
                newest_file: None,
            }
        })
        .collect()
}

/// Decode a Valve text file, which may be UTF-16 with a byte order mark.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], big_endian: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes(*pair)
                } else {
                    u16::from_le_bytes(*pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The game's English interface text, as lowercased token to text.
fn load_tokens(data_dir: &Path) -> anyhow::Result<HashMap<String, String>> {
    let pak = data_dir.join("left4dead2").join("pak01_dir.vpk");
    let raw = vpk::read_from_set(&pak, "resource/l4d360ui_english.txt")?
        .ok_or_else(|| anyhow::anyhow!("the game archive has no English text"))?;
    Ok(vpk::kv_pairs(&decode_text(&raw)))
}

/// Find the game's own campaigns on disk.
pub fn load_stock(data_dir: &Path) -> Vec<CampaignInfo> {
    let tokens = load_tokens(data_dir).unwrap_or_else(|e| {
        warn!("Could not read the game's map names ({e:#}); using tidied-up internal names.");
        HashMap::new()
    });
    let mut maps = Vec::new();
    // The base game and each of its downloadable-content folders keep their
    // maps as loose files.
    if let Ok(dirs) = fs::read_dir(data_dir) {
        for dir in dirs.flatten() {
            if !dir.file_name().to_string_lossy().starts_with("left4dead2") {
                continue;
            }
            let Ok(files) = fs::read_dir(dir.path().join("maps")) else {
                continue;
            };
            maps.extend(files.flatten().filter_map(|f| {
                let path = f.path();
                (path.extension()? == "bsp")
                    .then(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                    .flatten()
            }));
        }
    }
    build_stock(&tokens, &maps)
}

/// Load the game's own campaigns and the installed addons into the shared
/// catalog. Called once the server files are in place.
pub async fn init(app_state: &AppState) {
    let data_dir = app_state.settings.data_dir.clone();
    let addons = app_state.settings.addons_dir();
    let loaded = tokio::task::spawn_blocking(move || {
        let stock = load_stock(&data_dir);
        let custom =
            maps::list(&addons).map_or_default(|files| maps::group(files, &HashMap::new()));
        (stock, custom)
    })
    .await;
    match loaded {
        Ok((stock, custom)) => {
            info!(
                "Map names ready: {} official and {} installed campaign(s).",
                stock.len(),
                custom.len()
            );
            let catalog = Catalog::new(stock).with_custom(custom.iter().map(custom_info).collect());
            app_state.set_catalog(catalog);
        }
        Err(e) => warn!("Could not load map names: {e}"),
    }
}

/// Tests for map naming.
#[cfg(test)]
mod tests {
    use super::*;

    /// A few lines of the game's text, as the real file lays them out.
    fn tokens() -> HashMap<String, String> {
        vpk::kv_pairs(
            "\"lang\" { \"Language\" \"English\" \"Tokens\" {\n\
             \"L4D360UI_CampaignName_C1\" \"Dead Center\"\n\
             \"L4D360UI_LevelName_COOP_C1M1\" \"1: Hotel\"\n\
             \"L4D360UI_LevelName_COOP_C1M2\" \"2: Streets\"\n } }",
        )
    }

    /// Internal names in the game's style: `c<campaign>m<chapter>_<name>`.
    #[test]
    fn official_map_names_are_recognised() {
        assert_eq!(stock_position("c8m4_interior"), Some((8, 4)));
        assert_eq!(stock_position("c10m1_caves"), Some((10, 1)));
        assert_eq!(stock_position("c1m1"), Some((1, 1)));
        assert_eq!(stock_position("credits"), None);
        assert_eq!(stock_position("c1m1hotel"), None);
        assert_eq!(stock_position("zoo_urban_foliage_01"), None);
        assert_eq!(derived_chapter_name("c8m4_interior", 4), "4: Interior");
        assert_eq!(derived_chapter_name("c4m1_milltown_a", 1), "1: Milltown A");
        assert_eq!(derived_chapter_name("c9m1", 1), "1: Chapter");
    }

    /// The game's own text wins; the rest is tidied up; test maps are skipped.
    #[test]
    fn stock_campaigns_get_readable_names() {
        let maps: Vec<String> = [
            "c1m2_streets",
            "c1m1_hotel",
            "c5m1_waterfront",
            "c5m1_waterfront_sndscape",
            "c8m2_subway",
            "c8m1_apartment",
            "c20m1_new",
            "credits",
            "zoo_swamp_foliage_01",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let stock = build_stock(&tokens(), &maps);
        let titles: Vec<&str> = stock.iter().map(|c| c.title.as_str()).collect();
        // Campaign 5 has no entry in this test's text and is not in the title table.
        assert_eq!(
            titles,
            ["Dead Center", "Campaign 5", "No Mercy", "Campaign 20"]
        );
        let center: Vec<&str> = stock[0].chapters.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(center, ["1: Hotel", "2: Streets"]);
        let mercy: Vec<&str> = stock[2].chapters.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(mercy, ["1: Apartment", "2: Subway"]);
        // The sound-scape copy of a chapter is not a second chapter.
        assert_eq!(stock[1].chapters.len(), 1);
        assert_eq!(stock[1].chapters[0].map, "c5m1_waterfront");
        assert!(stock.iter().all(|c| !c.custom));
    }

    /// Labels read well, are case-insensitive, and fall back to the raw name.
    #[test]
    fn labels_cover_stock_and_custom_maps() {
        let maps = vec!["c1m1_hotel".to_string()];
        let catalog = Catalog::new(build_stock(&tokens(), &maps));
        assert_eq!(catalog.label("C1M1_Hotel"), "Dead Center - 1: Hotel");
        assert_eq!(catalog.label("mystery_map"), "mystery_map");
        assert_eq!(join_label("FNAF 1", "fnaf 1"), "FNAF 1");
        assert_eq!(
            join_label("Dead Center", "1: Hotel"),
            "Dead Center - 1: Hotel"
        );
        assert_eq!(catalog.stock_count(), 1);

        let custom = CampaignInfo {
            title: "Jade Helm".into(),
            chapters: vec![Chapter {
                map: "jh6".into(),
                name: "Facility".into(),
            }],
            custom: true,
            newest_file: None,
        };
        let both = catalog.with_custom(vec![custom]);
        assert_eq!(both.campaigns().len(), 2);
        assert_eq!(both.label("jh6"), "Jade Helm - Facility");
        assert_eq!(both.label("c1m1_hotel"), "Dead Center - 1: Hotel");
        // Replacing the addons does not touch the game's own campaigns.
        let none = both.with_custom(Vec::new());
        assert_eq!(none.campaigns().len(), 1);
        assert_eq!(none.label("jh6"), "jh6");
    }

    /// An addon's chapters use its display names, or "Chapter N" when those say nothing.
    #[test]
    fn addon_chapters_fall_back_to_numbers() {
        let campaign = Campaign {
            title: "Camp".into(),
            files: Vec::new(),
            maps: vec![
                ("a_m1".into(), "The Start".into()),
                ("a_m2".into(), "#Some_Token".into()),
                ("a_m3".into(), "A_M3".into()),
                ("a_m4".into(), String::new()),
            ],
        };
        let info = custom_info(&campaign);
        let names: Vec<&str> = info.chapters.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["The Start", "Chapter 2", "Chapter 3", "Chapter 4"]);
        assert!(info.custom);
    }

    /// The game's text is UTF-16 with a byte order mark.
    #[test]
    fn decodes_utf16_text() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "\"a\" \"é\"".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&bytes), "\"a\" \"é\"");
        assert_eq!(decode_text(b"plain"), "plain");
    }

    /// Against a real install: `DATA_DIR=./data cargo test live_stock -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a game install; set DATA_DIR"]
    fn live_stock_catalog() {
        let dir = std::env::var("DATA_DIR").expect("set DATA_DIR");
        let stock = load_stock(Path::new(&dir));
        for c in &stock {
            let names: Vec<&str> = c.chapters.iter().map(|ch| ch.name.as_str()).collect();
            println!("{}: {names:?}", c.title);
        }
        assert!(stock.len() >= 5);

        // And the installed addons on top of them.
        let addons = Path::new(&dir).join("left4dead2").join("addons");
        let custom = maps::group(maps::list(&addons).unwrap(), &HashMap::new());
        let catalog = Catalog::new(stock).with_custom(custom.iter().map(custom_info).collect());
        for c in &catalog.campaigns()[catalog.stock_count()..] {
            let names: Vec<&str> = c.chapters.iter().map(|ch| ch.name.as_str()).collect();
            println!("installed: {} {names:?}", c.title);
            for ch in &c.chapters {
                println!("  label for the status line: {}", catalog.label(&ch.map));
            }
        }
        println!("official: {}", catalog.label("c8m1_apartment"));
        println!("unknown:  {}", catalog.label("not_a_real_map"));
    }
}
