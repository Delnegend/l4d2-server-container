//! Carrying out a plan: the Workshop batch, then each direct link, with
//! progress text for the form's reply while it runs.

use std::path::Path;
use std::time::Duration;

use tokio::sync::watch;
use tracing::info;

use super::parse::Plan;
use super::report::{changed_any, render_outcomes};
use super::{DOWNLOAD_TITLE, Progress};
use crate::discord::clip;
use crate::discord::commands::screen::busy;
use crate::maps::install::{Done, Outcome, add, add_workshop, sanitize};
use crate::maps::installed::installed_bytes;
use crate::maps::workshop;
use crate::net::download::human_size;
use crate::net::fetch::Fetcher;

/// Progress prefix like "(2/3) " when a plan has several steps.
fn step_prefix(step: usize, steps: usize) -> String {
    if steps > 1 {
        format!("({step}/{steps}) ")
    } else {
        String::new()
    }
}

/// Download one direct link, reporting progress text on `tx`.
async fn run_direct(
    (url, hint): &(String, String),
    prefix: &str,
    fetcher: &Fetcher,
    addons: &Path,
    limit: u64,
    tx: &watch::Sender<String>,
) -> Vec<Outcome> {
    let name = sanitize(hint);
    let installed = add(addons, fetcher, url, hint, limit, |done, total| {
        tx.send_replace(match total {
            Some(t) if t > 0 => format!(
                "{prefix}Downloading `{name}`: {} of {} ({}%)",
                human_size(done),
                human_size(t),
                u128::from(done)
                    .saturating_mul(100)
                    .checked_div(u128::from(t))
                    .unwrap_or_default()
            ),
            _ => format!("{prefix}Downloading `{name}`: {}", human_size(done)),
        });
    })
    .await;
    match installed {
        Ok(files) => files
            .into_iter()
            .map(|m| Outcome {
                label: m.file.clone(),
                result: Ok(Done::Installed(m)),
            })
            .collect(),
        Err(e) => vec![Outcome {
            label: format!("`{name}`"),
            result: Err(format!("{e:#}")),
        }],
    }
}

/// Look up Workshop items (collections expanded, required items added), then
/// download them. `Err` means the lookup itself failed.
async fn run_workshop(
    ids: &[String],
    prefix: &str,
    fetcher: &Fetcher,
    addons: &Path,
    limit: u64,
    tx: &watch::Sender<String>,
) -> Result<Vec<Outcome>, String> {
    tx.send_replace(format!(
        "{prefix}Looking up {} Workshop item(s)...",
        ids.len()
    ));
    let ids = workshop::expand(fetcher, ids)
        .await
        .map_err(|e| format!("Steam lookup failed: {e:#}"))?;
    let items = workshop::details(fetcher, &ids)
        .await
        .map_err(|e| format!("Steam lookup failed: {e:#}"))?;
    if items.is_empty() {
        return Err("Steam returned no items for those links or IDs.".to_string());
    }
    let items = workshop::with_required(fetcher, items, |note| {
        tx.send_replace(format!("{prefix}{note}"));
    })
    .await
    .map_err(|e| format!("checking required items failed: {e:#}"))?;
    Ok(add_workshop(addons, fetcher, items, limit, |note| {
        tx.send_replace(format!("{prefix}{note}"));
    })
    .await)
}

/// Carry out a plan: the Workshop batch first, then each direct link, then
/// report the rejected lines. One failure does not stop the rest.
pub(super) async fn run_plan(
    plan: Plan,
    fetcher: &Fetcher,
    addons: &Path,
    limit: u64,
    tx: &watch::Sender<String>,
) -> Vec<Outcome> {
    let steps = plan
        .direct
        .len()
        .saturating_add(usize::from(!plan.workshop.is_empty()));
    let mut step = 0usize;
    let mut outcomes = Vec::new();
    if !plan.workshop.is_empty() {
        step = step.saturating_add(1);
        let prefix = step_prefix(step, steps);
        match run_workshop(&plan.workshop, &prefix, fetcher, addons, limit, tx).await {
            Ok(found) => outcomes.extend(found),
            Err(why) => outcomes.push(Outcome {
                label: "Steam Workshop".to_string(),
                result: Err(why),
            }),
        }
    }
    for direct in &plan.direct {
        step = step.saturating_add(1);
        let prefix = step_prefix(step, steps);
        outcomes.extend(run_direct(direct, &prefix, fetcher, addons, limit, tx).await);
    }
    for (line, why) in plan.rejected {
        outcomes.push(Outcome {
            label: format!("`{}`", clip(&line, 60)),
            result: Err(why.to_string()),
        });
    }
    outcomes
}

/// Run an install while keeping the panel's progress text fresh. Returns the
/// notice to show afterwards and whether any file changed.
pub(super) async fn install(
    progress: &Progress<'_>,
    fetcher: &Fetcher,
    plan: Plan,
) -> (String, bool) {
    let data = progress.ctx.data();
    let Ok(_guard) = data.maps_lock.try_lock() else {
        return (
            "Another map download or delete is running. Try again when it finishes.".into(),
            false,
        );
    };
    let (tx, rx) = watch::channel(String::from("Working..."));
    let addons = data.app_state.settings.addons_dir();
    let limit = data.app_state.settings.maps_limit_bytes;
    let job = run_plan(plan, fetcher, &addons, limit, &tx);
    tokio::pin!(job);
    let mut tick = tokio::time::interval(Duration::from_secs(4));
    let outcomes = loop {
        tokio::select! {
            done = &mut job => break done,
            _ = tick.tick() => {
                // Progress is best-effort; a failed edit must not stop the download.
                let text = rx.borrow().clone();
                let _ = progress.edit(busy(DOWNLOAD_TITLE, &text)).await;
            }
        }
    };
    for o in &outcomes {
        match &o.result {
            Ok(Done::Installed(m) | Done::Updated(m)) => {
                info!("Installed {} ({})", m.file, o.label);
            }
            Ok(Done::Current) => {}
            Err(why) => info!("Skipped {}: {why}", o.label),
        }
    }
    let used = installed_bytes(&addons);
    let notice = format!(
        "{}\nMaps folder: {} of {} used.",
        render_outcomes(&outcomes),
        human_size(used),
        human_size(limit)
    );
    (notice, changed_any(&outcomes))
}

/// Tests that need the real Steam.
#[cfg(test)]
mod tests {
    use super::super::parse::parse_sources;
    use super::*;

    /// Several sources in one batch, against the real Steam and a local server:
    /// `cargo test live_plan -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads a 63 MB Workshop item from the real Steam"]
    async fn live_plan() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // A tiny web server that answers every request with a sample VPK.
        let body = crate::maps::vpk::tests::sample();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = server.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut request = [0u8; 2048];
                    let _ = conn.read(&mut request).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = conn.write_all(head.as_bytes()).await;
                    let _ = conn.write_all(&body).await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("l4d2d-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = parse_sources(&format!(
            "3845250632\nhttp://127.0.0.1:{port}/local_test.vpk\nnonsense\n3845250632\n"
        ));
        let (tx, rx) = watch::channel(String::new());
        let outcomes = run_plan(plan, &Fetcher::new().unwrap(), &dir, 1 << 30, &tx).await;
        println!("last progress: {}", rx.borrow().as_str());
        println!("{}", render_outcomes(&outcomes));

        assert_eq!(
            outcomes.len(),
            3,
            "one Workshop item, one direct link, one rejected line"
        );
        assert!(
            matches!(outcomes[0].result, Ok(Done::Installed(_))),
            "Workshop item"
        );
        assert!(
            matches!(outcomes[1].result, Ok(Done::Installed(_))),
            "direct link"
        );
        assert!(outcomes[2].result.is_err(), "the nonsense line");
        assert!(dir.join("3845250632.vpk").is_file());
        assert!(dir.join("local_test.vpk").is_file());
        assert!(changed_any(&outcomes));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
