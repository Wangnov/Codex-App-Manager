//! In-process theme keeper. The studio ran a detached Node watcher polling a
//! state file; inside the manager the same loop is a tokio task fed by a
//! `watch` channel, reconciling *desired* state (the directive) against
//! *actual* state (the stamp each renderer carries):
//!
//! - every ~900 ms, list `app://` targets, connect/probe new ones, drop dead
//!   ones — quick-chat windows and prewarm shells get themed as they appear;
//! - per session, read `window.__CODEX_THEME_STUDIO__?.stamp` and re-inject /
//!   remove only on mismatch (the payload is itself idempotent, this just
//!   avoids pointless 30 MB evaluates). A page reload resets the stamp to
//!   null, so recovery is at most one tick behind — replacing the studio's
//!   `Page.loadEventFired` + 300 ms dance with something stateless.
//!
//! Dropping the directive sender stops the daemon **without** un-theming: the
//! manager quitting must not strip a running Codex (the injected runtime
//! keeps the theme alive until reload; only an explicit `None` directive
//! removes it).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;

use crate::cdp::{is_theme_excluded_target, list_app_targets, probe_session, CdpSession};
use crate::locale::{
    build_zh_cn_payload, validate_runtime_installation, LocalePayload, LocaleRuntimeReport,
    CURRENT_LOCALE_REPORT_EXPRESSION, REMOVE_LOCALE_EXPRESSION,
};
use crate::native_hot::{read_locale_override, wait_for_locale_catalog};
use crate::payload::{build_payload, BuiltPayload, CURRENT_STAMP_EXPRESSION, REMOVE_EXPRESSION};

const TICK: Duration = Duration::from_millis(900);

/// Evidence belongs to one renderer document. A visible translation proves
/// this tick only; a loaded official catalog survives until the page reloads.
#[derive(Default)]
struct LocaleEvidence {
    official: bool,
    retry_after: Option<tokio::time::Instant>,
    read_retry_after: Option<tokio::time::Instant>,
}

impl LocaleEvidence {
    // A catalog can outlive the user's choice. Only Codex's current picker
    // authorizes keeping an observer or installing it again after a reload.
    async fn allows_supplement(
        &mut self,
        read: impl std::future::Future<Output = crate::Result<serde_json::Value>>,
    ) -> bool {
        if self
            .read_retry_after
            .is_some_and(|time| time > tokio::time::Instant::now())
        {
            return false;
        }
        self.read_retry_after = None;
        match read.await {
            Ok(value) if value == "zh-CN" => return true,
            Ok(_) => {}
            Err(error) => {
                log::debug!("locale supplement suspended: {error}");
                self.read_retry_after = Some(tokio::time::Instant::now() + Duration::from_secs(3));
            }
        }
        self.official = false;
        self.retry_after = None;
        false
    }

    async fn verified(
        &mut self,
        translated_nodes: usize,
        probe: impl std::future::Future<Output = crate::Result<()>>,
    ) -> bool {
        if translated_nodes > 0 || self.official {
            return true;
        }
        if self
            .retry_after
            .is_some_and(|time| time > tokio::time::Instant::now())
        {
            return false;
        }
        // An idle fallback may translate a menu later. Keep the observer alive
        // and avoid transferring resource timings on every reconciliation.
        self.official = probe.await.is_ok();
        self.retry_after = Some(tokio::time::Instant::now() + Duration::from_secs(3));
        self.official
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub running: bool,
    pub port: u16,
    pub theme_id: Option<String>,
    pub stamp: Option<String>,
    pub locale_stamp: Option<String>,
    pub translated_nodes: usize,
    pub verified_locale_targets: usize,
    pub connected_targets: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocaleDirective {
    ZhCn,
}

/// Theme and locale are independent desired states. Updating either field
/// must preserve the other so theme removal cannot disable localization.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directive {
    pub theme_dir: Option<PathBuf>,
    pub locale: Option<LocaleDirective>,
}

impl Directive {
    pub fn with_theme(&self, theme_dir: Option<PathBuf>) -> Self {
        Self {
            theme_dir,
            locale: self.locale,
        }
    }

    pub fn with_locale(&self, locale: Option<LocaleDirective>) -> Self {
        Self {
            theme_dir: self.theme_dir.clone(),
            locale,
        }
    }
}

async fn reconcile_independently<T, L>(
    theme: impl std::future::Future<Output = T>,
    locale: impl std::future::Future<Output = L>,
) -> (T, L) {
    let theme_result = theme.await;
    let locale_result = locale.await;
    (theme_result, locale_result)
}

pub async fn run_daemon(
    port: u16,
    directive_rx: watch::Receiver<Directive>,
    status_tx: watch::Sender<DaemonStatus>,
) {
    run_daemon_guarded(port, directive_rx, status_tx, || async { true }).await;
}

/// Bind each new socket to the expected app before probing its renderer.
/// Established sockets stay bound to the same process across polling ticks.
pub async fn run_daemon_guarded<F, Fut>(
    port: u16,
    mut directive_rx: watch::Receiver<Directive>,
    status_tx: watch::Sender<DaemonStatus>,
    owner_matches: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut sessions: HashMap<String, (CdpSession, LocaleEvidence)> = HashMap::new();
    // Keep excluded pet renderers connected after cleaning them once. Closing
    // them would make the census reconnect and repeat cleanup every 900 ms.
    let mut excluded_sessions: HashMap<String, CdpSession> = HashMap::new();
    let mut built: Option<BuiltPayload>;
    let mut last_error: Option<String> = None;

    // Build the initial payload for whatever directive we started with.
    let mut rebuild_for = directive_rx.borrow().clone();
    let stop_error = 'daemon: loop {
        if let Some(dir) = &rebuild_for.theme_dir {
            match build_payload(dir) {
                Ok(payload) => {
                    log::info!(
                        "theme payload built id={} bytes={} assets={}",
                        payload.theme.id,
                        payload.payload_bytes,
                        payload.asset_count
                    );
                    built = Some(payload);
                }
                Err(error) => {
                    log::warn!("theme payload build failed: {error}");
                    last_error = Some(error.to_string());
                    built = None;
                }
            }
        } else {
            built = None;
        }
        let locale_built: Option<LocalePayload> = match rebuild_for.locale {
            Some(LocaleDirective::ZhCn) => match build_zh_cn_payload() {
                Ok(payload) => Some(payload),
                Err(error) => {
                    log::warn!("locale payload build failed: {error}");
                    last_error = Some(error.to_string());
                    None
                }
            },
            None => None,
        };

        // Reconcile until the directive changes (or the sender goes away).
        loop {
            // 1. Target census.
            match list_app_targets(port).await {
                Ok(targets) => {
                    let active: std::collections::HashSet<&str> =
                        targets.iter().map(|t| t.id.as_str()).collect();
                    sessions.retain(|id, (session, _)| {
                        let keep = active.contains(id.as_str()) && !session.closed();
                        if !keep {
                            session.close();
                        }
                        keep
                    });
                    excluded_sessions.retain(|id, session| {
                        let keep = active.contains(id.as_str()) && !session.closed();
                        if !keep {
                            session.close();
                        }
                        keep
                    });
                    for target in targets {
                        if sessions.contains_key(&target.id)
                            || excluded_sessions.contains_key(&target.id)
                        {
                            continue;
                        }
                        let id = target.id.clone();
                        match CdpSession::connect(target, port).await {
                            Ok(session) if !owner_matches().await => {
                                session.close();
                                break 'daemon Some("Codex listener owner changed".to_owned());
                            }
                            Ok(session) => match probe_session(&session).await {
                                Ok(probe) if probe.codex => {
                                    if is_theme_excluded_target(&session.target) {
                                        let cleanup = async {
                                            session.evaluate(REMOVE_EXPRESSION).await?;
                                            session.evaluate(REMOVE_LOCALE_EXPRESSION).await?;
                                            Ok::<(), crate::ThemeEngineError>(())
                                        }
                                        .await;
                                        match cleanup {
                                            Ok(_) => {
                                                log::info!(
                                                    "renderer daemon excluded pet target {id}"
                                                );
                                                excluded_sessions.insert(id, session);
                                            }
                                            Err(error) => {
                                                session.close();
                                                last_error = Some(error.to_string());
                                            }
                                        }
                                    } else {
                                        log::info!("theme daemon connected target {id}");
                                        sessions.insert(id, (session, LocaleEvidence::default()));
                                    }
                                }
                                Ok(_) => session.close(),
                                Err(error) => {
                                    session.close();
                                    last_error = Some(error.to_string());
                                }
                            },
                            Err(error) => last_error = Some(error.to_string()),
                        }
                    }
                }
                Err(error) => {
                    // Codex not running (or CDP gone): drop every session and
                    // report quietly — this is a normal resting state.
                    for (session, _) in sessions.values() {
                        session.close();
                    }
                    sessions.clear();
                    for session in excluded_sessions.values() {
                        session.close();
                    }
                    excluded_sessions.clear();
                    last_error = Some(error.to_string());
                }
            }

            // 2. Stamp reconciliation per session.
            let expected = built.as_ref().map(|b| b.stamp.clone());
            let expected_locale = locale_built.as_ref().map(|payload| payload.stamp.clone());
            let mut dead = Vec::new();
            let mut translated_nodes = 0usize;
            let mut verified_locale_targets = 0usize;
            for (id, (session, evidence)) in &mut sessions {
                let theme_work = async {
                    let current = session
                        .evaluate(CURRENT_STAMP_EXPRESSION)
                        .await
                        .map_err(|error| format!("theme stamp probe failed: {error}"))?
                        .as_str()
                        .map(str::to_owned);
                    match (&expected, &current) {
                        (Some(stamp), Some(applied)) if stamp == applied => Ok(()),
                        (Some(_), _) => session
                            .evaluate(&built.as_ref().expect("built payload").payload)
                            .await
                            .map(|_| ())
                            .map_err(|error| format!("theme apply failed: {error}")),
                        (None, Some(_)) => session
                            .evaluate(REMOVE_EXPRESSION)
                            .await
                            .map(|_| ())
                            .map_err(|error| format!("theme removal failed: {error}")),
                        (None, None) => Ok(()),
                    }
                };
                let locale_work = async {
                    let enabled = locale_built.is_some()
                        && evidence
                            .allows_supplement(read_locale_override(session, None))
                            .await;
                    let report = session
                        .evaluate(CURRENT_LOCALE_REPORT_EXPRESSION)
                        .await
                        .map_err(|error| format!("locale probe failed: {error}"))?;
                    if let Some(payload) = locale_built.as_ref().filter(|_| enabled) {
                        let verified = |value| -> Result<usize, String> {
                            let report: LocaleRuntimeReport = serde_json::from_value(value)
                                .map_err(|error| format!("locale report invalid: {error}"))?;
                            validate_runtime_installation(payload, &report)
                                .map_err(|error| error.to_string())?;
                            Ok(report.translated_nodes)
                        };
                        if let Ok(count) = verified(report) {
                            return Ok(Some(count));
                        }
                        // A reload can retain the CDP target but loses the runtime.
                        *evidence = LocaleEvidence::default();
                        let applied = session
                            .evaluate(&payload.payload)
                            .await
                            .map_err(|error| format!("locale apply failed: {error}"))?;
                        return verified(applied).map(Some);
                    }
                    if locale_built.is_none() {
                        *evidence = LocaleEvidence::default();
                    }
                    if !report.is_null() {
                        session
                            .evaluate(REMOVE_LOCALE_EXPRESSION)
                            .await
                            .map_err(|error| format!("locale removal failed: {error}"))?;
                    }
                    Ok(None)
                };
                let (theme_result, locale_result) =
                    reconcile_independently(theme_work, locale_work).await;
                let mut session_failed = false;
                if let Err(error) = theme_result {
                    log::warn!("theme reconciliation failed for {id}: {error}");
                    last_error = Some(error);
                    session_failed = true;
                }
                match locale_result {
                    Ok(None) => {}
                    Ok(Some(count)) => {
                        translated_nodes += count;
                        if evidence
                            .verified(
                                count,
                                wait_for_locale_catalog(session, "zh-CN", Duration::ZERO),
                            )
                            .await
                        {
                            verified_locale_targets += 1;
                        }
                    }
                    Err(error) => {
                        log::warn!("locale reconciliation failed for {id}: {error}");
                        last_error = Some(error);
                        session_failed = true;
                    }
                }
                if session_failed {
                    dead.push(id.clone());
                }
            }
            for id in dead {
                if let Some((session, _)) = sessions.remove(&id) {
                    session.close();
                }
            }

            let _ = status_tx.send(DaemonStatus {
                running: true,
                port,
                theme_id: built.as_ref().map(|b| b.theme.id.clone()),
                stamp: expected,
                locale_stamp: expected_locale,
                translated_nodes,
                verified_locale_targets,
                connected_targets: sessions.len(),
                last_error: last_error.clone(),
            });

            // 3. Wait one tick, reacting immediately to directive changes.
            tokio::select! {
                changed = directive_rx.changed() => {
                    if changed.is_err() {
                        break 'daemon None;
                    }
                    rebuild_for = directive_rx.borrow().clone();
                    last_error = None;
                    break; // outer loop rebuilds the payload
                }
                _ = tokio::time::sleep(TICK) => {}
            }
        }
    };
    // Shutdown or owner mismatch: disconnect without touching any renderer.
    for (session, _) in sessions.values() {
        session.close();
    }
    for session in excluded_sessions.values() {
        session.close();
    }
    let _ = status_tx.send(DaemonStatus {
        running: false,
        port,
        last_error: stop_error,
        ..DaemonStatus::default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn missing_catalog() -> crate::Result<()> {
        Err(crate::ThemeEngineError::Cdp("no catalog".into()))
    }

    #[tokio::test]
    async fn changed_owner_closes_both_sessions_before_probing_the_second_renderer() {
        use futures_util::{SinkExt, StreamExt};
        use serde_json::{json, Value};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = async {
            let mut http = BufReader::new(listener.accept().await.unwrap().0);
            let mut line = String::new();
            while http.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let targets = ["first", "second"].map(|id| {
                json!({
                    "id": id, "type": "page", "url": "app://codex/",
                    "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/{id}")
                })
            });
            let body = serde_json::to_string(&targets).unwrap();
            http.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let mut sockets = Vec::new();
            for first in [true, false] {
                let mut ws = accept_async(listener.accept().await.unwrap().0)
                    .await
                    .unwrap();
                let mut methods = vec!["Runtime.enable", "Page.enable"];
                if first {
                    methods.push("Runtime.evaluate");
                }
                for method in methods {
                    let frame = ws.next().await.unwrap().unwrap();
                    let command: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                    assert_eq!(command["method"], method);
                    let reply = json!({"id": command["id"], "result": {"result": {"value": {"codex": true}}}});
                    ws.send(Message::text(reply.to_string())).await.unwrap();
                }
                sockets.push(ws);
            }
            for mut ws in sockets {
                assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
            }
        };
        let (directive_tx, directive_rx) = watch::channel(Directive::default());
        let (status_tx, status_rx) = watch::channel(DaemonStatus::default());
        let first = AtomicBool::new(true);
        let daemon = run_daemon_guarded(port, directive_rx, status_tx, || {
            std::future::ready(first.swap(false, Ordering::SeqCst))
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(daemon, server)
        })
        .await
        .unwrap();
        assert!(directive_tx.is_closed());
        let status = status_rx.borrow();
        assert!(!status.running);
        assert_eq!(status.connected_targets, 0);
        assert!(status.last_error.is_some());
    }

    #[tokio::test]
    async fn native_picker_and_read_failures_override_cached_catalog_evidence() {
        let mut evidence = LocaleEvidence::default();
        for selected in [serde_json::json!("en-US"), serde_json::Value::Null] {
            assert!(evidence.verified(0, async { Ok(()) }).await);
            assert!(!evidence.allows_supplement(async { Ok(selected) }).await);
            assert!(!evidence.official);
            assert!(
                evidence
                    .allows_supplement(async { Ok(serde_json::json!("zh-CN")) })
                    .await
            );
        }
        assert!(evidence.verified(0, async { Ok(()) }).await);
        assert!(
            !evidence
                .allows_supplement(async {
                    Err(crate::ThemeEngineError::Cdp("page reload".into()))
                })
                .await
        );
        assert!(!evidence.official);
        assert!(
            !evidence
                .allows_supplement(async { panic!("too soon") })
                .await
        );
        evidence.read_retry_after = Some(tokio::time::Instant::now());
        assert!(
            evidence
                .allows_supplement(async { Ok(serde_json::json!("zh-CN")) })
                .await
        );
        assert!(!evidence.verified(0, missing_catalog()).await);
    }

    #[tokio::test]
    async fn idle_fallback_waits_for_visible_translations_or_a_late_catalog() {
        let mut evidence = LocaleEvidence::default();
        assert!(!evidence.verified(0, missing_catalog()).await);
        assert!(
            evidence
                .verified(1, async { panic!("no probe needed") })
                .await
        );
        // The last translated node disappeared. Do not certify an empty UI or
        // poll the entire resource list again during the retry interval.
        assert!(!evidence.verified(0, async { panic!("too soon") }).await);
        evidence.retry_after = Some(tokio::time::Instant::now());
        assert!(evidence.verified(0, async { Ok(()) }).await);
    }

    #[tokio::test]
    async fn official_evidence_is_cached_only_for_the_current_renderer() {
        let mut current = LocaleEvidence::default();
        assert!(current.verified(0, async { Ok(()) }).await);
        assert!(
            current
                .verified(0, async { panic!("already loaded") })
                .await
        );
        let mut next = LocaleEvidence::default();
        assert!(!next.verified(0, missing_catalog()).await);
    }

    #[test]
    fn changing_theme_does_not_clear_locale() {
        let state = Directive {
            theme_dir: None,
            locale: Some(LocaleDirective::ZhCn),
        };
        let changed = state.with_theme(Some(PathBuf::from("orange")));
        assert_eq!(changed.locale, Some(LocaleDirective::ZhCn));
        assert_eq!(changed.theme_dir, Some(PathBuf::from("orange")));
    }

    #[test]
    fn clearing_locale_does_not_clear_theme() {
        let state = Directive {
            theme_dir: Some(PathBuf::from("orange")),
            locale: Some(LocaleDirective::ZhCn),
        };
        let changed = state.with_locale(None);
        assert_eq!(changed.theme_dir, state.theme_dir);
        assert_eq!(changed.locale, None);
    }

    #[tokio::test]
    async fn locale_reconciliation_runs_after_theme_failure() {
        let locale_ran = AtomicBool::new(false);

        let (theme_result, locale_result) =
            reconcile_independently(async { Err::<(), _>("theme failed") }, async {
                locale_ran.store(true, Ordering::SeqCst);
                Ok::<_, &str>(7usize)
            })
            .await;

        assert!(theme_result.is_err());
        assert_eq!(locale_result.unwrap(), 7);
        assert!(locale_ran.load(Ordering::SeqCst));
    }
}
