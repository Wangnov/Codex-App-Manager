use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write},
    os::windows::io::AsRawHandle,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};

use super::{app_page, State};

const MAX_FRAME: u64 = 2 * 1024 * 1024;
const BUTTON: &str = include_str!("button.js");
// Do not multiply the grace period by the idle polling interval during
// long sign-ins. The sole page keeps its observer between probes.
const PAGE_GRACE: Duration = Duration::from_millis(750);

pub(super) struct Pipes {
    input: PipeWriter,
    output: PipeReader,
}

type ChildEnds = (PipeReader, PipeWriter, PipeWriter);

impl Pipes {
    // Called only in the single-purpose launcher, after validation and before
    // starting any threads. No other executable is spawned with these handles.
    pub(super) fn prepare(command: &mut Command) -> io::Result<(Self, ChildEnds)> {
        let (read, input) = io::pipe()?;
        let (output, write) = io::pipe()?;
        // Chromium treats EOF on the command pipe as a request to close its
        // windows. Let the desktop retain a writer to its own pipe so a
        // Manager crash only expires the button lease. No extra process or
        // named endpoint is needed and Windows closes it with the desktop.
        let keep_open = input.try_clone()?;
        let rx = read.as_raw_handle();
        let tx = write.as_raw_handle();
        for handle in [rx, tx, keep_open.as_raw_handle()] {
            // SAFETY: live child endpoints owned by the returned tuple.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg("--remote-debugging-pipe")
            .arg(format!(
                "--remote-debugging-io-pipes={},{}",
                rx as usize, tx as usize
            ));
        Ok((Self { input, output }, (read, write, keep_open)))
    }

    pub(super) fn connect(self) -> Client {
        // A wedged renderer cannot keep either the Manager window or its
        // launcher waiting on blocking pipe I/O. No unsolicited data is kept.
        let (send, requests) = mpsc::sync_channel::<Vec<u8>>(1);
        let (replies, receive) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut input = self.input;
            let mut output = BufReader::new(self.output);
            let mut row = Vec::new();
            for request in requests {
                if input.write_all(&request).is_err() {
                    break;
                }
                loop {
                    row.clear();
                    if Read::by_ref(&mut output)
                        .take(MAX_FRAME)
                        .read_until(0, &mut row)
                        .is_err()
                        || row.pop() != Some(0)
                    {
                        return;
                    }
                    let Ok(reply) = serde_json::from_slice::<Value>(&row) else {
                        return;
                    };
                    if reply.get("id").is_some() {
                        if replies.send(reply).is_err() {
                            return;
                        }
                        break;
                    }
                }
            }
        });
        Client {
            send,
            receive,
            id: 0,
            tried: HashSet::new(),
        }
    }
}

pub(super) struct Client {
    send: SyncSender<Vec<u8>>,
    receive: Receiver<Value>,
    id: u64,
    tried: HashSet<String>,
}

pub(super) struct View {
    target: String,
    missing_since: Option<Instant>,
    session: String,
    object: String,
}

impl View {
    // Only queried after poll(), which drops stale views.
    pub(super) fn bound(&self) -> bool {
        self.missing_since.is_none()
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Error {
    Disconnected,
    Stale,
}

fn decode_reply(mut reply: Value, id: u64, session: Option<&str>) -> Result<Value, Error> {
    if reply["id"] != id {
        return Err(Error::Disconnected);
    }
    // A destroyed renderer can no longer echo its flattened session ID.
    // Chromium sends that error from the root, over the still-live pipe.
    let response_session = reply["sessionId"].as_str();
    if reply.get("error").is_some() && (response_session == session || response_session.is_none()) {
        return Err(Error::Stale);
    }
    if response_session != session {
        return Err(Error::Disconnected);
    }
    Ok(reply["result"].take())
}

fn page_candidate(page: &Value) -> Option<(&str, bool)> {
    let url = page["url"].as_str()?;
    let id = page["targetId"].as_str()?;
    (page["type"] == "page" && !id.is_empty() && app_page(url)).then_some((id, url.contains('?')))
}

// Record the selection before attaching. A disappearing frame or a failed
// installation should not keep other candidate windows from being tried.
fn next_page<'a>(pages: &'a [Value], tried: &mut HashSet<String>) -> Option<&'a str> {
    let candidates: Vec<_> = pages.iter().filter_map(page_candidate).collect();
    tried.retain(|old| candidates.iter().any(|(id, _)| old == id));
    if candidates.iter().all(|(id, _)| tried.contains(*id)) {
        tried.clear();
    }
    let &(id, _) = candidates
        .iter()
        .filter(|(id, _)| !tried.contains(*id))
        .min_by_key(|(_, query)| *query)?;
    tried.insert(id.to_owned());
    Some(id)
}

// The renderer can return only an action name. There is no general bridge
// from page scripts to files, the command line, the clipboard or the network.
impl Client {
    pub(super) fn ready(&mut self) -> bool {
        self.call(None, "Browser.getVersion", json!({})).is_ok()
    }

    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value, Error> {
        self.id += 1;
        let mut packet = json!({"id":self.id,"method":method,"params":params});
        if let Some(session) = session {
            packet["sessionId"] = Value::from(session);
        }
        let mut data = packet.to_string().into_bytes();
        data.push(0);
        self.send.try_send(data).map_err(|_| Error::Disconnected)?;
        // The first request can sit in the pipe while Windows is still
        // loading the executable. A live renderer has a much shorter lease.
        let timeout = if method == "Browser.getVersion" {
            crate::process::PORTABLE_STARTUP_WINDOW
        } else {
            Duration::from_secs(5)
        };
        let reply = self
            .receive
            .recv_timeout(timeout)
            .map_err(|_| Error::Disconnected)?;
        decode_reply(reply, self.id, session)
    }

    fn pages(&mut self) -> Result<Value, Error> {
        self.call(
            None,
            "Target.getTargets",
            json!({"filter":[{"type":"page"}]}),
        )
    }

    fn attach(&mut self) -> Result<View, Error> {
        let pages = self.pages()?;
        let candidates = pages["targetInfos"].as_array().ok_or(Error::Stale)?;
        let id = next_page(candidates, &mut self.tried).ok_or(Error::Stale)?;
        let result = self.call(
            None,
            "Target.attachToTarget",
            json!({"targetId":id,"flatten":true}),
        )?;
        let session = result["sessionId"].as_str().ok_or(Error::Stale)?;
        let attached = self.install(session, id);
        if attached.is_err() {
            self.detach(session);
        }
        attached
    }

    fn install(&mut self, session: &str, id: &str) -> Result<View, Error> {
        let sid = Some(session);
        let info = self.call(sid, "Page.getFrameTree", json!({}))?;
        let frame = &info["frameTree"]["frame"];
        if !frame["url"].as_str().is_some_and(app_page) || frame.get("parentId").is_some() {
            return Err(Error::Stale);
        }
        let context = self.call(
            sid,
            "Page.createIsolatedWorld",
            json!({"frameId":frame["id"],"worldName":"CodexAppManager.Skydive"}),
        )?;
        let object = self.call(
            sid,
            "Runtime.evaluate",
            json!({
                "contextId":context["executionContextId"].as_i64().ok_or(Error::Stale)?,
                "expression":BUTTON,"silent":true,"returnByValue":false,
            }),
        )?;
        if object.get("exceptionDetails").is_some() {
            return Err(Error::Stale);
        }
        Ok(View {
            target: id.to_owned(),
            missing_since: None,
            session: session.into(),
            object: object["result"]["objectId"]
                .as_str()
                .ok_or(Error::Stale)?
                .into(),
        })
    }

    fn detach(&mut self, session: &str) {
        let _ = self.call(
            None,
            "Target.detachFromTarget",
            json!({"sessionId":session}),
        );
    }

    fn tick(&mut self, view: &View, state: State, final_probe: bool) -> Result<String, Error> {
        let value = self.call(
            Some(&view.session),
            "Runtime.callFunctionOn",
            json!({
                "objectId":view.object,
                "functionDeclaration":"function(state,finalProbe){return this.tick(state,finalProbe)}",
                "arguments":[{"value":state.label()},{"value":final_probe}],
                "silent":true,"returnByValue":true
            }),
        )?;
        value["result"]["value"]
            .as_str()
            .map(String::from)
            .ok_or(Error::Stale)
    }

    pub(super) fn poll(&mut self, view: &mut Option<View>, state: State) -> Option<String> {
        let result = (|| {
            if view.is_none() {
                *view = Some(self.attach()?);
            }
            let active = view.as_mut().ok_or(Error::Stale)?;
            // Do not tear down the only page's mount listener in the middle
            // of sign-in, even when the next pipe poll will be throttled.
            let mut final_probe = false;
            if active
                .missing_since
                .is_some_and(|start| start.elapsed() >= PAGE_GRACE)
            {
                let alternatives = self.pages()?;
                final_probe = alternatives["targetInfos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(page_candidate)
                    .any(|(id, _)| id != active.target);
                active.missing_since = None;
            }
            let result = self.tick(active, state, final_probe)?;
            // A transient app window or an old renderer can outlive the main
            // page. Give its launcher time to hydrate, then look for a new one.
            if result == "unbound" {
                if final_probe {
                    return Err(Error::Stale);
                }
                active.missing_since.get_or_insert_with(Instant::now);
                return Ok(String::new());
            }
            active.missing_since = None;
            // If a bound page subsequently loses its button, try other
            // windows before spending another grace period on this one.
            self.tried.retain(|id| id == &active.target);
            Ok(result)
        })();
        match result {
            Ok(action) => Some(action),
            Err(Error::Disconnected) => None,
            Err(Error::Stale) => {
                if let Some(view) = view.take() {
                    self.detach(&view.session);
                }
                Some(String::new())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_every_candidate_before_retrying_even_if_attach_fails() {
        let pages = [
            json!({"type":"page","targetId":"aux","url":"app://-/index.html?window=settings"}),
            json!({"type":"page","targetId":"main","url":"app://-/index.html?window=main"}),
            json!({"type":"iframe","targetId":"child","url":"app://-/"}),
            json!({"type":"page","url":"app://-/"}),
            json!({"type":"page","targetId":"a","url":"app://-/"}),
            json!({"type":"page","targetId":"b","url":"app://-/index.html"}),
        ];
        let mut tried = HashSet::new();
        for id in ["a", "b", "main", "a", "b"] {
            assert_eq!(next_page(&pages, &mut tried), Some(id));
        }
        assert_eq!(next_page(&pages[..5], &mut tried), Some("main"));
        assert!(!tried.contains("b"));
        assert_eq!(next_page(&pages, &mut tried), Some("b"));
        assert_eq!(next_page(&[], &mut tried), None);
        assert!(tried.is_empty());
    }

    #[test]
    fn a_previously_bound_page_does_not_get_two_grace_periods() {
        let (send, _requests) = mpsc::sync_channel(6);
        let (replies, receive) = mpsc::sync_channel(6);
        let mut client = Client {
            send,
            receive,
            id: 0,
            tried: HashSet::from(["old".into(), "new".into()]),
        };
        let mut view = Some(View {
            target: "old".into(),
            missing_since: None,
            session: "s".into(),
            object: "o".into(),
        });
        let pages = ["old", "new"].map(|id| json!({"type":"page","targetId":id,"url":"app://-/"}));
        let tick =
            |id, value| json!({"id": id, "sessionId":"s", "result":{"result":{"value":value}}});
        replies.send(tick(1, "")).unwrap();
        replies
            .send(json!({"id":2,"result":{"targetInfos":[pages[0]]}}))
            .unwrap();
        replies.send(tick(3, "unbound")).unwrap();
        replies
            .send(json!({"id":4,"result":{"targetInfos":pages}}))
            .unwrap();
        replies.send(tick(5, "unbound")).unwrap();
        replies.send(json!({"id":6,"result":{}})).unwrap();
        assert_eq!(client.poll(&mut view, State::Closed).as_deref(), Some(""));
        view.as_mut().unwrap().missing_since = Some(Instant::now() - PAGE_GRACE);
        assert_eq!(client.poll(&mut view, State::Closed).as_deref(), Some(""));
        assert!(!view.as_ref().unwrap().bound());
        view.as_mut().unwrap().missing_since = Some(Instant::now() - PAGE_GRACE);
        assert_eq!(client.poll(&mut view, State::Closed).as_deref(), Some(""));
        assert!(view.is_none());
        assert_eq!(next_page(&pages, &mut client.tried), Some("new"));
    }

    #[test]
    fn a_destroyed_window_expires_only_its_session() {
        let missing = json!({"id": 4, "error": {"code": -32001}});
        assert_eq!(
            decode_reply(missing.clone(), 4, Some("old")),
            Err(Error::Stale)
        );
        assert_eq!(
            decode_reply(missing, 5, Some("old")),
            Err(Error::Disconnected)
        );
        for invalid in [
            json!({"id": 4, "result": {}}),
            json!({"id": 4, "sessionId": "other", "result": {}}),
            json!({"id": 4, "sessionId": "other", "error": {}}),
        ] {
            assert_eq!(
                decode_reply(invalid, 4, Some("old")),
                Err(Error::Disconnected)
            );
        }
        let ready = json!({"id": 5, "sessionId":"new", "result":{"ok":true}});
        assert_eq!(decode_reply(ready, 5, Some("new")).unwrap()["ok"], true);
    }
}
