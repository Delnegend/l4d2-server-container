//! `/restart`: stop the game server and start it again, and the two steps
//! other commands reuse to restart it themselves.

use std::time::Duration;

use anyhow::Result;
use poise::CreateReply;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::screen::{busy, done_screen};
use crate::discord::Context;
use crate::server::a2s;
use crate::state::{AppState, Control, Phase};

/// A refusal or failure under `title`, as an embed like the other commands'.
pub(super) fn refused(title: &str, text: impl AsRef<str>) -> CreateReply {
    done_screen(title, text.as_ref(), false).reply()
}

/// A progress message under `title`.
pub(super) fn progress(title: &str, text: &str) -> CreateReply {
    busy(title, text).reply()
}

/// Why a restart should not go ahead right now, if it should not: someone is
/// on (or may be), unless `force`. `command` is how to repeat it with `force`.
pub(super) fn crowd_objection(app_state: &AppState, force: bool, command: &str) -> Option<String> {
    if force {
        return None;
    }
    match app_state.players_online() {
        Some(0) => None,
        Some(humans) => Some(format!(
            "{humans} player(s) are connected. Run `{command} force:True` to do it anyway."
        )),
        None => Some(format!(
            "The number of players is unknown right now (the server is not answering queries), so someone may be connected. Run `{command} force:True` to do it anyway."
        )),
    }
}

/// Restart the game server (asks for force if players are connected)
#[poise::command(slash_command)]
pub(super) async fn restart(
    ctx: Context<'_>,
    #[description = "Restart even if players are connected"] force: Option<bool>,
) -> Result<()> {
    let shared = ctx.data().app_state.clone();
    // Taken before anything is awaited, so two requests cannot both pass.
    let Some(_restart) = shared.try_begin_restart() else {
        ctx.send(refused(TITLE, ALREADY_RESTARTING)).await?;
        return Ok(());
    };
    let phase = shared.phase.borrow().clone();
    if !phase.accepts_restart() {
        ctx.send(refused(
            TITLE,
            format!(
                "Can't restart right now: the server is {}.",
                phase.label().to_lowercase()
            ),
        ))
        .await?;
        return Ok(());
    }
    if let Some(why) = crowd_objection(&shared, force.unwrap_or(false), "/restart") {
        ctx.send(refused(TITLE, why)).await?;
        return Ok(());
    }
    restart_and_report(ctx, &shared, TITLE, phase == Phase::Sleeping).await
}

/// Title of every `/restart` message.
const TITLE: &str = "Restart server";

/// Stop the server (or just start it, when it `waking` from sleep), wait until
/// it answers, and tell the admin how it went, in embeds titled `title`. The
/// caller holds the restart claim and has checked it may go ahead.
pub(super) async fn restart_and_report(
    ctx: Context<'_>,
    shared: &AppState,
    title: &str,
    waking: bool,
) -> Result<()> {
    let reply = ctx
        .send(progress(
            title,
            if waking {
                "Waking the server..."
            } else {
                "Stopping the server..."
            },
        ))
        .await?;
    if !stop_for_restart(shared).await? {
        reply
            .edit(
                ctx,
                refused(
                    title,
                    "The server did not stop within 60s. Check the container log.",
                ),
            )
            .await?;
        return Ok(());
    }
    if !waking {
        reply
            .edit(ctx, progress(title, "Server stopped; starting it again..."))
            .await?;
    }
    let (text, ok) = wait_until_back_result(shared).await;
    reply
        .edit(ctx, done_screen(title, &text, ok).reply())
        .await?;
    Ok(())
}

/// What a second restart request is told while one is under way.
pub(super) const ALREADY_RESTARTING: &str = "A restart is already in progress.";

/// Ask the supervisor to restart the server and wait for the old process to
/// stop. `false` means it did not stop within 60 seconds, or the supervisor
/// dropped the request without confirming the stop.
///
/// # Errors
/// Returns an error if the supervisor's control channel is closed.
pub(super) async fn stop_for_restart(app_state: &AppState) -> Result<bool> {
    let (done, stopped) = oneshot::channel();
    app_state.control.send(Control::Restart { done }).await?;
    Ok(confirmed(&timeout(Duration::from_secs(60), stopped).await))
}

/// Whether the supervisor confirmed the stop: a dropped sender or a timeout is not.
const fn confirmed(
    waited: &Result<Result<(), oneshot::error::RecvError>, tokio::time::error::Elapsed>,
) -> bool {
    matches!(waited, Ok(Ok(())))
}

/// Wait up to 3 minutes for the server to answer queries: its answer, or `None`.
async fn wait_for_answer(app_state: &AppState) -> Option<a2s::Info> {
    let mut info_rx = app_state.info.subscribe();
    timeout(
        Duration::from_secs(180),
        info_rx.wait_for(std::option::Option::is_some),
    )
    .await
    .ok()
    .and_then(|r| r.ok().and_then(|i| i.clone()))
}

/// Start a sleeping server and wait until it answers queries, so a command that
/// needs a running server can go on. The text of `Err` is for the user.
pub(super) async fn wake(app_state: &AppState) -> Result<(), String> {
    let Some(_restart) = app_state.try_begin_restart() else {
        return Err(ALREADY_RESTARTING.to_string());
    };
    match stop_for_restart(app_state).await {
        Ok(true) => {}
        Ok(false) => {
            return Err("the server did not start waking up. Check the container log".into());
        }
        Err(e) => return Err(format!("{e:#}")),
    }
    wait_for_answer(app_state).await.map(|_| ()).ok_or_else(|| {
        "it was started but is not answering queries yet. Try again in a minute".into()
    })
}

/// Wait up to 3 minutes for the restarted server to answer queries; the
/// result is a sentence for the user, and whether the server did answer.
async fn wait_until_back_result(app_state: &AppState) -> (String, bool) {
    match wait_for_answer(app_state).await {
        Some(i) => (
            format!(
                "Back up on {} ({}/{} players).",
                app_state.catalog().label(&i.map),
                i.players,
                i.max_players
            ),
            true,
        ),
        None => (
            "Restarted, but the server is not answering queries yet. Check `/status` in a minute."
                .into(),
            false,
        ),
    }
}

/// [`wait_until_back_result`] without the flag.
pub(super) async fn wait_until_back(app_state: &AppState) -> String {
    wait_until_back_result(app_state).await.0
}

/// Tests for the restart steps.
#[cfg(test)]
mod tests {
    use super::*;

    /// Only a real confirmation counts as stopped.
    #[tokio::test]
    async fn a_dropped_confirmation_is_not_a_stop() {
        let (done, stopped) = oneshot::channel();
        done.send(()).unwrap();
        assert!(confirmed(&timeout(Duration::from_secs(1), stopped).await));

        let (done, stopped) = oneshot::channel::<()>();
        drop(done);
        assert!(!confirmed(&timeout(Duration::from_secs(1), stopped).await));

        let (_done, stopped) = oneshot::channel::<()>();
        assert!(!confirmed(
            &timeout(Duration::from_millis(10), stopped).await
        ));
    }

    /// An app state with default settings and the sending end of a control
    /// channel whose receiving end the test plays the supervisor on.
    fn app_state() -> (
        std::sync::Arc<AppState>,
        tokio::sync::mpsc::Receiver<Control>,
    ) {
        let (control, requests) = crate::state::control_channel();
        let settings = crate::config::Settings::from_lookup(&|_| None).unwrap();
        (
            std::sync::Arc::new(AppState::new(settings, control)),
            requests,
        )
    }

    /// Waking confirms the stop at once, then waits for the server to answer.
    #[tokio::test]
    async fn waking_waits_until_the_server_answers() {
        let (app, mut requests) = app_state();
        app.set_phase(Phase::Sleeping);
        let stand_in = app.clone();
        let supervisor = tokio::spawn(async move {
            let Some(Control::Restart { done }) = requests.recv().await else {
                panic!("a restart was expected");
            };
            done.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            stand_in.info.send_replace(Some(a2s::Info {
                name: "x".into(),
                map: "c1m1_hotel".into(),
                players: 0,
                max_players: 8,
                bots: 0,
            }));
        });
        assert_eq!(wake(&app).await, Ok(()));
        supervisor.await.unwrap();
    }

    /// Two wake-ups at once: the second is told a restart is already going.
    #[tokio::test]
    async fn a_second_wake_is_refused_while_one_runs() {
        let (app, _requests) = app_state();
        let _first = app.try_begin_restart().unwrap();
        assert_eq!(wake(&app).await, Err(ALREADY_RESTARTING.to_string()));
    }

    /// Nobody on, someone on, and an unknown count, with and without force.
    #[tokio::test]
    async fn a_crowd_stops_a_restart_unless_forced() {
        let (app, _requests) = app_state();
        // Not running: nobody to ask, so nobody is on.
        assert_eq!(crowd_objection(&app, false, "/mode"), None);
        // Running but not answering: unknown, which is not empty.
        app.set_phase(Phase::Running);
        let unknown = crowd_objection(&app, false, "/mode").unwrap();
        assert!(unknown.contains("unknown") && unknown.contains("/mode force:True"));
        assert_eq!(crowd_objection(&app, true, "/mode"), None);
        // Answering with players on.
        app.info.send_replace(Some(a2s::Info {
            name: "x".into(),
            map: "c1m1_hotel".into(),
            players: 3,
            max_players: 8,
            bots: 0,
        }));
        let busy = crowd_objection(&app, false, "/restart").unwrap();
        assert!(busy.contains("3 player(s)") && busy.contains("/restart force:True"));
        assert_eq!(crowd_objection(&app, true, "/restart"), None);
    }
}
