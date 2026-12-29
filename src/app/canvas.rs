//! Only the native Keep button opts a canvas into disk storage. One lazy
//! writer serializes edits, removals and reads without blocking the UI.
use super::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc::{sync_channel, SyncSender};

const LIMIT: usize = 6 * 1024 * 1024;

/// How long closing waits for a Canvas's last change. Its page gives up on its content sooner, so
/// only one that stopped running takes this long.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

pub(super) struct Board {
    pub id: String,
    pub token: String,
    pub kept: bool,
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}

fn valid(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Board {
    pub fn new(key: Option<&str>) -> Result<Self, String> {
        let id = match key {
            Some(key) if valid(key) => key.to_owned(),
            Some(_) => return Err("Invalid Canvas ID".into()),
            None => random_id()?,
        };
        Ok(Self {
            id,
            token: random_id()?,
            kept: key.is_some(),
        })
    }
}

struct Write {
    tab: TabId,
    id: String,
    session: String,
    geometry: Value,
    message: String,
}

enum Task {
    Save(Write),
    Read {
        session: String,
        key: Option<String>,
        answer: McpAnswer,
    },
}

pub(super) struct Archive {
    sender: Option<SyncSender<Task>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Archive {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

fn read_file(path: &Path, session: &str, full: bool) -> Result<Value, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file.take((LIMIT + 4096) as u64));
    let mut header = String::new();
    reader.read_line(&mut header).map_err(|e| e.to_string())?;
    let mut meta: Value = serde_json::from_str(&header).map_err(|e| e.to_string())?;
    if meta["session"] != session {
        return Err("Canvas unavailable for this session".into());
    }
    meta.as_object_mut()
        .ok_or("Invalid Canvas record")?
        .remove("session");
    if full {
        meta["snapshot"] =
            serde_json::from_reader::<_, Value>(reader).map_err(|e| e.to_string())?;
    }
    Ok(meta)
}

fn library(root: &Path, session: &str, key: Option<&str>) -> Result<Value, String> {
    if let Some(id) = key {
        if !valid(id) {
            return Err("Invalid Canvas ID".into());
        }
        return read_file(&root.join(format!("{id}.json")), session, true);
    }
    let mut recent = Vec::new();
    if root.exists() {
        for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(item) = read_file(&path, session, false) {
                recent.push(item)
            }
        }
        recent.sort_by_key(|item| std::cmp::Reverse(item["saved"].as_u64()));
    }
    Ok(json!({"recent":recent}))
}

fn write(root: &Path, job: &Write, snapshot: &Value) -> Result<(), String> {
    let file = root.join(format!("{}.json", job.id));
    if snapshot.is_null() {
        return match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    let saved = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let meta = json!({"id":job.id,"session":job.session,"title":snapshot["doc"]["title"],
        "previous_tab":job.tab,"saved":saved,"window":job.geometry});
    let mut bytes = meta.to_string().into_bytes();
    bytes.push(b'\n');
    serde_json::to_writer(&mut bytes, snapshot).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    crate::paths::write_atomic(&file, &bytes).map_err(|e| e.to_string())
}

/// Acts on a page's save message, `{n, snapshot}`, where a null snapshot removes the kept copy.
/// Returns the save's number, what went wrong (empty if nothing) and whether a copy stays.
fn save(root: &Path, job: &Write) -> (u64, String, bool) {
    if job.message.len() > LIMIT {
        // Skip the snapshot without allocating its tree. A removal still works and the page
        // can ignore this reply if it has already sent a newer version.
        #[derive(serde::Deserialize)]
        struct Header {
            #[serde(default)]
            n: u64,
            #[serde(rename = "snapshot", default, deserialize_with = "is_null")]
            remove: bool,
        }
        fn is_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
            use serde::{de::IgnoredAny, Deserialize};
            Option::<IgnoredAny>::deserialize(d).map(|value| value.is_none())
        }
        return match serde_json::from_str::<Header>(&job.message) {
            Ok(Header { n, remove: true }) => {
                let error = write(root, job, &Value::Null).err().unwrap_or_default();
                (n, error, false)
            }
            Ok(header) => (
                header.n,
                "Canvas exceeds the 6 MiB local save limit".into(),
                true,
            ),
            Err(e) => (0, format!("Invalid Canvas content: {e}"), true),
        };
    }
    let data = match serde_json::from_str::<Value>(&job.message) {
        Ok(data) => data,
        Err(e) => return (0, format!("Invalid Canvas content: {e}"), true),
    };
    let version = data["n"].as_u64().unwrap_or_default();
    let Some(snapshot) = data.get("snapshot") else {
        return (version, "Invalid Canvas content".into(), true);
    };
    let error = write(root, job, snapshot).err().unwrap_or_default();
    (version, error, !snapshot.is_null())
}

impl Archive {
    fn start(root: PathBuf) -> Self {
        let (sender, receiver) = sync_channel(8);
        let thread = std::thread::spawn(move || {
            while let Ok(task) = receiver.recv() {
                match task {
                    Task::Read {
                        session,
                        key,
                        answer,
                    } => {
                        let _ = answer.send(library(&root, &session, key.as_deref()));
                    }
                    Task::Save(job) => {
                        let (version, error, kept) = save(&root, &job);
                        let tab = job.tab;
                        let _ = slint::invoke_from_event_loop(move || {
                            post(Event::Engine(
                                tab,
                                EngineEvent::CanvasSaved(version, error, kept),
                            ));
                        });
                    }
                }
            }
        });
        Self {
            sender: Some(sender),
            thread: Some(thread),
        }
    }
}

/// Canvases asked for the change they have not saved yet, since a page saves a moment after it.
#[derive(Default)]
pub(super) struct Flushes {
    /// A closed tab keeps its page here until then. A tab still open is one quitting waits for.
    waiting: Vec<(TabId, Option<Closed>)>,
    /// Reads asked for meanwhile, which must find that change.
    reads: Vec<Task>,
    quitting: bool,
}

struct Closed {
    tab: Tab,
    /// The window as it was, which may be gone by the time the page answers.
    geometry: Value,
}

/// Asks a page for its unsaved change. `CanvasFlushed` follows it, or comes without it in the end.
fn flush(view: &WebView, id: TabId) {
    let done = move |problem: String| {
        post(Event::Engine(id, EngineEvent::CanvasFlushed(problem)));
    };
    view.agent_cdp(
        "Runtime.evaluate",
        json!({"expression":"window.__tachyonFlush?.()","awaitPromise":true,"returnByValue":true}),
        move |result| {
            done(match result {
                Ok(reply) => reply["exceptionDetails"]["exception"]["description"]
                    .as_str()
                    .or(reply["result"]["value"].as_str())
                    .and_then(|text| text.lines().next())
                    .unwrap_or_default()
                    .to_owned(),
                Err(e) => e,
            })
        },
    );
    slint::Timer::single_shot(FLUSH_WAIT, move || done("its page did not answer".into()));
}

impl App {
    /// Drops a tab taken off the strip, which closes its page. A Canvas's page first saves what
    /// changed; `geometry` is its window's, from `canvas_geometry` before the tab left it.
    pub(super) fn dispose_tab(&mut self, tab: Tab, geometry: Option<Value>) {
        let (Some(view), Some(geometry)) = (&tab.view, geometry) else {
            return;
        };
        view.set_visibility(PageVisibility::Background);
        flush(view, tab.id);
        self.flushes
            .waiting
            .push((tab.id, Some(Closed { tab, geometry })));
    }

    pub(super) fn canvas_geometry(&self, tab: &Tab) -> Option<Value> {
        (tab.work.canvas && tab.view.is_some()).then(|| self.canvas_window())
    }

    /// Asks every open Canvas for its unsaved change. Returns whether quitting has to wait, in
    /// which case it goes on by itself.
    pub(super) fn flush_canvases_to_quit(&mut self) -> bool {
        if !std::mem::replace(&mut self.flushes.quitting, true) {
            let open: Vec<_> = self
                .all_tabs()
                .filter(|tab| tab.work.canvas)
                .filter_map(|tab| {
                    flush(tab.view.as_ref()?, tab.id);
                    Some((tab.id, None))
                })
                .collect();
            self.flushes.waiting.extend(open);
        }
        !self.flushes.waiting.is_empty()
    }

    pub(super) fn canvas_flushed(&mut self, id: TabId, problem: &str) {
        let waiting = &mut self.flushes.waiting;
        let Some(at) = waiting.iter().position(|(tab, _)| *tab == id) else {
            return;
        };
        if !problem.is_empty() {
            log!("tab {id}: its Canvas closed without its last change: {problem}");
        }
        waiting.remove(at);
        if !waiting.is_empty() {
            return;
        }
        for read in std::mem::take(&mut self.flushes.reads) {
            // Dropping a read that cannot be queued answers it with an error.
            let _ = self.queue_canvas(read, true);
        }
        if self.flushes.quitting {
            slint::quit_event_loop().ok();
        }
    }

    pub(super) fn restore_canvases(&mut self) {
        let boards = std::mem::take(&mut self.pending_canvases);
        if boards.is_empty() {
            return;
        }
        // Use the ordinary session-checked path, which also handles another
        // agent reconnecting while startup is still in progress.
        std::thread::spawn(move || {
            // The final error can contain private script text. Record the original cause only
            // for operations that cannot evaluate the page.
            let dispatch: mcp::Dispatcher = Arc::new(|call| {
                use mcp::agent::{Command, Op};
                let stage = match &call {
                    mcp::Call::Agent(Command {
                        op: Op::CanvasLibrary(_),
                        ..
                    }) => "reading the saved file",
                    mcp::Call::Agent(Command {
                        op: Op::Open { .. },
                        ..
                    }) => "opening the tab",
                    mcp::Call::Agent(Command {
                        op: Op::Begin(_) | Op::End,
                        ..
                    }) => "accessing the tab",
                    _ => return mcp_dispatch(call),
                };
                mcp_dispatch(call).inspect_err(|error| {
                    log!("Canvas restore failed while {stage}: {error}");
                })
            });
            for (session, key) in boards {
                let result = mcp::agent::call_as(
                    "canvas",
                    &json!({"restore":key}),
                    mcp::agent::Identity::new(&session, "Agent", ""),
                    &dispatch,
                );
                if result.is_err() {
                    log!("Could not reopen a kept Canvas. It can be retried from recent canvases.");
                }
            }
        });
    }

    /// `wait` holds the UI thread until the writer has room, for a change that has no second chance.
    fn queue_canvas(&mut self, task: Task, wait: bool) -> Result<(), String> {
        let store = self
            .canvas_archive
            .get_or_insert_with(|| Archive::start(self.paths.root.join("canvases")));
        let sender = store.sender.as_ref().unwrap();
        if wait {
            sender
                .send(task)
                .map_err(|_| "Canvas storage stopped".to_owned())
        } else {
            sender
                .try_send(task)
                .map_err(|_| "Canvas storage is busy. Please retry.".to_owned())
        }
    }
    pub(super) fn read_canvas(
        &mut self,
        session: String,
        key: Option<String>,
        answer: McpAnswer,
    ) -> Result<(), String> {
        let read = Task::Read {
            session,
            key,
            answer,
        };
        if !self.flushes.waiting.is_empty() {
            self.flushes.reads.push(read);
            return Ok(());
        }
        self.queue_canvas(read, false)
    }
    pub(super) fn keep_canvas(&mut self, id: TabId, payload: String) {
        let closed = self.flushes.waiting.iter().find_map(|(tab, closed)| {
            let closed = closed.as_ref()?;
            (*tab == id).then_some(closed)
        });
        let Some(t) = closed
            .map(|closed| &closed.tab)
            .or_else(|| self.all_tabs().find(|t| t.id == id))
        else {
            return;
        };
        if !t.work.canvas {
            return;
        }
        let (Some(board), Some(owner)) = (&t.work.board, &t.work.owner) else {
            return;
        };
        if !payload.starts_with(&board.token) {
            return;
        }
        // The page's message, without the token and without copying the rest of it.
        let mut message = payload;
        message.drain(..board.token.len());
        let task = Write {
            tab: t.id,
            id: board.id.clone(),
            session: owner.session.clone(),
            geometry: closed.map_or_else(|| self.canvas_window(), |closed| closed.geometry.clone()),
            message,
        };
        let last = closed.is_some() || self.flushes.quitting;
        if let Err(e) = self.queue_canvas(Task::Save(task), last) {
            self.canvas_saved(id, 0, e, false)
        }
    }
    pub(super) fn canvas_saved(&mut self, id: TabId, version: u64, error: String, kept: bool) {
        let Some(idx) = self.index_of(id) else {
            if !error.is_empty() {
                log!("tab {id}: its closed Canvas could not be saved: {error}");
            }
            return;
        };
        if error.is_empty() {
            if let Some(board) = &mut self.tabs[idx].work.board {
                if board.kept != kept {
                    board.kept = kept;
                    self.session_dirty = true;
                }
            }
        }
        let tab = &self.tabs[idx];
        if tab.work.canvas {
            if let Some(view) = &tab.view {
                view.execute_script(
                    &format!("window.__tachyonSaved?.({version},{})", json!(error)),
                    |_| {},
                );
            }
        }
    }
}

/// A monitor's name, or one made from where it is when the system gives none.
fn monitor_name(monitor: &slint::winit_030::winit::monitor::MonitorHandle) -> String {
    monitor.name().filter(|n| !n.is_empty()).unwrap_or_else(|| {
        let at = monitor.position();
        format!("screen-{}-{}", at.x, at.y)
    })
}

// Physical coordinates can be negative. The window size Slint takes is logical.
#[derive(Clone, Debug)]
struct Display {
    name: String,
    primary: bool,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    scale: f32,
}

fn target<'a>(screens: &'a [Display], choice: &str) -> Option<&'a Display> {
    match choice {
        "left" => screens.iter().min_by_key(|s| s.x),
        "right" => screens.iter().max_by_key(|s| s.x),
        "primary" => screens
            .iter()
            .find(|s| s.primary)
            .or_else(|| screens.first()),
        name => screens.iter().find(|s| s.name == name),
    }
}

impl App {
    fn canvas_displays(&self) -> Vec<Display> {
        use slint::winit_030::WinitWindowAccessor;
        self.ui
            .window()
            .with_winit_window(|w| {
                let primary = w.primary_monitor();
                w.available_monitors()
                    .map(|m| {
                        let p = m.position();
                        let size = m.size();
                        Display {
                            name: monitor_name(&m),
                            primary: primary.as_ref() == Some(&m),
                            x: p.x,
                            y: p.y,
                            w: size.width,
                            h: size.height,
                            scale: m.scale_factor() as f32,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn canvas_window(&self) -> Value {
        use slint::winit_030::WinitWindowAccessor;
        let w = self.ui.window();
        // Where the contents start, which is how `new_window` places a window again. On Windows
        // the window's own corner lies outside them, past its resize border.
        #[cfg(windows)]
        let pos = self.hwnd.map_or(w.position(), |hwnd| {
            let ((x, y), _) = win::client_origin_and_width(hwnd);
            slint::PhysicalPosition::new(x, y)
        });
        #[cfg(unix)]
        let pos = w.position();
        let size = self.restored_size();
        let display = w
            .with_winit_window(|w| w.current_monitor().map(|m| monitor_name(&m)))
            .flatten()
            .or_else(|| {
                let cx = pos.x + w.size().width as i32 / 2;
                let cy = pos.y + w.size().height as i32 / 2;
                self.canvas_displays()
                    .into_iter()
                    .find(|s| {
                        (s.x..s.x + s.w as i32).contains(&cx)
                            && (s.y..s.y + s.h as i32).contains(&cy)
                    })
                    .map(|s| s.name)
            });
        let minimized = w.is_minimized();
        // Windows reports parking coordinates while minimized. They are not a
        // display position and must never be used to place the restored editor.
        json!({"display":display,"id":self.win,
            "x":(!minimized).then_some(pos.x),"y":(!minimized).then_some(pos.y),
            "minimized":minimized,"visible":w.is_visible() && !minimized,
            "width":size.0,"height":size.1,"maximized":w.is_maximized(),"separate":self.tabs.len()==1})
    }

    pub(super) fn canvas_place(&mut self, options: &Value) -> Result<bool, String> {
        let requested = options["display"].as_str();
        let saved = &options["window"];
        if requested.is_none() && saved.is_null() {
            return Ok(false);
        }
        let screens = self.canvas_displays();
        let restore = requested.is_none();
        let name = requested
            .or_else(|| saved["display"].as_str())
            .unwrap_or("primary");
        if restore && saved["separate"] == false && self.canvas_window()["display"] == name {
            return Ok(false);
        }
        let dest = if name == "new" {
            target(&screens, "primary")
        } else {
            target(&screens, name)
        };
        let Some(s) = dest.or_else(|| restore.then(|| target(&screens, "primary")).flatten())
        else {
            return Err(
                "Display not found. Use left, right, primary, new or a connected display name"
                    .into(),
            );
        };
        let available = |size: u32| size as f32 / s.scale;
        let w = available(s.w);
        let h = available(s.h);
        let width = (if restore {
            saved["width"].as_f64().unwrap_or(1200.) as f32
        } else {
            w * 0.86
        })
        .clamp(400., w.max(400.));
        let height = (if restore {
            saved["height"].as_f64().unwrap_or(780.) as f32
        } else {
            h * 0.82
        })
        .clamp(300., h.max(300.));
        let center = (
            s.x + ((w - width) * s.scale * 0.5) as i32,
            s.y + ((h - height) * s.scale * 0.45) as i32,
        );
        let pos = (
            saved["x"].as_i64().unwrap_or_default() as i32,
            saved["y"].as_i64().unwrap_or_default() as i32,
        );
        let at = if restore
            && saved["minimized"] != true
            && saved["maximized"] != true
            && (s.x..s.x + s.w as i32 - 80).contains(&pos.0)
            && (s.y..s.y + s.h as i32 - 50).contains(&pos.1)
        {
            pos
        } else {
            center
        };
        self.new_window(
            Some(WindowState {
                width,
                height,
                maximized: false,
            }),
            Some(at),
        )
        .ok_or("Could not open Canvas window")?;
        if restore && saved["maximized"] == true {
            self.ui.window().set_maximized(true)
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_canvas_is_scoped_and_can_be_removed() {
        let root = std::env::temp_dir().join(random_id().unwrap());
        let mut job = Write {
            tab: 14,
            id: random_id().unwrap(),
            session: "one".into(),
            geometry: json!({"x":-1850}),
            message: String::new(),
        };
        write(
            &root,
            &job,
            &json!({"doc":{"title":"First","html":"personal"}}),
        )
        .unwrap();
        let list = library(&root, "one", None).unwrap();
        assert_eq!(list["recent"][0]["title"], "First");
        assert!(!list.to_string().contains("personal"));
        assert_eq!(library(&root, "two", None).unwrap()["recent"], json!([]));
        assert!(library(&root, "two", Some(&job.id)).is_err());
        assert!(library(&root, "one", Some("../private")).is_err());
        assert_eq!(
            library(&root, "one", Some(&job.id)).unwrap()["window"]["x"],
            -1850
        );
        job.message = r#"{"n":1}"#.into();
        assert!(!save(&root, &job).1.is_empty());
        assert!(library(&root, "one", Some(&job.id)).is_ok());
        job.message = r#"{"n":2,"snapshot":null}"#.into();
        assert_eq!(save(&root, &job), (2, String::new(), false));
        assert!(library(&root, "one", Some(&job.id)).is_err());
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn a_refused_save_keeps_its_number_and_says_why() {
        let root = std::env::temp_dir().join(random_id().unwrap());
        let mut job = Write {
            tab: 14,
            id: random_id().unwrap(),
            session: "one".into(),
            geometry: Value::Null,
            message: format!(r#"{{"n":3,"snapshot":"{}"}}"#, "x".repeat(LIMIT)),
        };
        let (version, error, _) = save(&root, &job);
        assert_eq!(version, 3);
        assert!(!error.is_empty());
        job.message = format!(r#"{{"n":4,"snapshot":null}}{}"#, " ".repeat(LIMIT));
        assert_eq!(save(&root, &job), (4, String::new(), false));
        job.message = "{".into();
        let (_, error, _) = save(&root, &job);
        let cause = serde_json::from_str::<Value>(&job.message).unwrap_err();
        assert!(error.contains(&cause.to_string()), "{error}");
        assert!(!root.exists());
    }
}
