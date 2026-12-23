use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const EXAMPLE_TOML: &str = include_str!("../../tools/plugin-example/plugin.toml");
const EXAMPLE_SCRIPT: &str = include_str!("../../tools/plugin-example/plugin.mjs");

#[test]
fn the_example_manifest_parses() {
    let m = Manifest::parse(EXAMPLE_TOML).unwrap();
    assert_eq!(m.name, "Event log");
    assert_eq!(m.run, ["node", "plugin.mjs"]);
    assert_eq!(m.start, Start::OnDemand);
    assert_eq!(m.events, EventKind::ALL);
    assert_eq!(m.commands.len(), 1);
    assert_eq!(m.commands[0].id, "page-title");
    assert_eq!(m.commands[0].title, "Log page title");
    assert_eq!(
        m.commands[0].shortcut.map(|s| s.to_string()).as_deref(),
        Some("Ctrl+Shift+Y")
    );
}

#[test]
fn a_manifest_needs_little_and_says_what_is_wrong() {
    let m = Manifest::parse("name = \"  Small \\n one \"\nrun = \"tool.exe\"").unwrap();
    assert_eq!(m.name, "Small one");
    assert_eq!(m.start, Start::OnDemand);
    assert!(m.commands.is_empty() && m.events.is_empty() && m.description.is_empty());
    let startup = Manifest::parse("name=\"a\"\nrun=\"a\"\nstart=\"startup\"").unwrap();
    assert_eq!(startup.start, Start::Startup);
    let twice = Manifest::parse("name=\"a\"\nrun=\"a\"\nevents=[\"page_loaded\",\"page_loaded\"]");
    assert_eq!(twice.unwrap().events, [EventKind::PageLoaded]);

    for (text, says) in [
        ("run = \"a\"", "name"),
        ("name = \"a\"", "run"),
        ("name = \" \"\nrun = \"a\"", "name"),
        ("name = \"a\"\nrun = \"  \"", "run"),
        ("name = \"a\"\nrun = \"\\\"a\"", "quote"),
        ("name = \"a\"\nrun = \"a\"\nstart = \"later\"", "on_demand"),
        ("name = \"a\"\nrun = \"a\"\nevents = [\"tab_moved\"]", "tab_opened"),
        ("name = \"a\"\nrun = \"a\"\nevent = [\"tab_opened\"]", "event"),
        (
            "name = \"a\"\nrun = \"a\"\n[[commands]]\nid = \"a b\"\ntitle = \"A\"",
            "letters",
        ),
        (
            "name = \"a\"\nrun = \"a\"\n[[commands]]\nid = \"a\"\ntitle = \"A\"\n[[commands]]\nid = \"a\"\ntitle = \"B\"",
            "twice",
        ),
        (
            "name = \"a\"\nrun = \"a\"\n[[commands]]\nid = \"a\"\ntitle = \" \"",
            "title",
        ),
        (
            "name = \"a\"\nrun = \"a\"\n[[commands]]\nid = \"a\"\ntitle = \"A\"\nshortcut = \"Y\"",
            "Ctrl or Alt",
        ),
    ] {
        let error = Manifest::parse(text).expect_err(text);
        assert!(error.contains(says), "{text}: {error}");
    }
}

#[test]
fn run_splits_on_spaces_outside_quotes_and_keeps_backslashes() {
    let split = |s| split_command_line(s).unwrap();
    assert_eq!(split("node plugin.mjs"), ["node", "plugin.mjs"]);
    assert_eq!(
        split(r#""C:\Program Files\nodejs\node.exe"  plugin.mjs --name "two words""#),
        [
            r"C:\Program Files\nodejs\node.exe",
            "plugin.mjs",
            "--name",
            "two words"
        ]
    );
    assert_eq!(split(r#"a "" b"#), ["a", "", "b"]);
    assert_eq!(split("   "), Vec::<String>::new());
    assert!(split_command_line(r#"a "b"#).is_err());
}

#[test]
fn events_show_a_plugin_what_an_agent_may_see() {
    let session = session_of("mine");
    assert_eq!(session.len(), 24);
    assert!(session.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(session, session_of("other"));
    let line = |event: Event| -> Value { serde_json::from_str(&event.line(&session)).unwrap() };
    let user = TabInfo {
        tab: 7,
        url: "https://example.com/".into(),
        title: "Example".into(),
        ..Default::default()
    };
    assert_eq!(
        line(Event::PageLoaded(user.clone())),
        json!({"type":"page_loaded","tab":7,"url":"https://example.com/","title":"Example"})
    );
    assert_eq!(
        line(Event::TabOpened(TabInfo {
            tab: 8,
            ..Default::default()
        })),
        json!({"type":"tab_opened","tab":8,"url":"","title":""})
    );
    assert_eq!(
        line(Event::TabClosed(user.clone()))["type"],
        json!("tab_closed")
    );
    // A private tab, and another agent's, only as such.
    let private = TabInfo {
        private: true,
        ..user.clone()
    };
    assert_eq!(
        line(Event::PageLoaded(private.clone())),
        json!({"type":"page_loaded","tab":7,"private":true})
    );
    let theirs = TabInfo {
        agent: Some(session_of("other")),
        ..user.clone()
    };
    assert_eq!(
        line(Event::TabClosed(theirs.clone())),
        json!({"type":"tab_closed","tab":7,"agent":true})
    );
    let own = TabInfo {
        agent: Some(session.clone()),
        ..user.clone()
    };
    assert_eq!(line(Event::PageLoaded(own))["mine"], json!(true));

    let download = |tab: TabInfo| Event::DownloadFinished {
        download: 3,
        end: DownloadEnd::Completed,
        path: r"C:\Users\user\Downloads\a.zip".into(),
        tab,
    };
    assert_eq!(
        line(download(user)),
        json!({"type":"download_finished","tab":7,"download":3,"state":"completed",
               "path":r"C:\Users\user\Downloads\a.zip"})
    );
    assert_eq!(
        line(download(private)),
        json!({"type":"download_finished","tab":7,"download":3,"state":"completed","private":true})
    );
    assert_eq!(download(theirs).line(&session).find("Downloads"), None);

    // One line each, as the plugin reads them.
    let command = command_line("page-title", Some(7));
    assert!(!command.contains('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&command).unwrap(),
        json!({"type":"command","command":"page-title","tab":7})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&command_line("x", None)).unwrap()["tab"],
        Value::Null
    );
}

#[test]
fn the_mcp_identity_is_signed_for_this_run_and_named_as_a_plugin() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use hmac::{Hmac, Mac};
    let session = session_of("event-log");
    let meta = mcp_meta(&[7; 32], &session, "Event log");
    assert_eq!(meta["tachyon/session"], json!(session));
    assert_eq!(meta["tachyon/agent"], json!("plugin Event log"));
    let proof = STANDARD
        .decode(meta["tachyon/sessionProof"].as_str().unwrap())
        .unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&[7; 32]).unwrap();
    mac.update(session.as_bytes());
    mac.verify_slice(&proof).unwrap();
    assert_ne!(mcp_meta(&[8; 32], &session, "Event log"), meta);
}

/// A folder of its own for a test, removed after it. (`tempfile` is a Windows-only dependency.)
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tachyon-plugins-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(dir: &Path, id: &str, manifest: &str) {
    std::fs::create_dir_all(dir.join(id)).unwrap();
    std::fs::write(dir.join(id).join(MANIFEST), manifest).unwrap();
}

/// A host whose plugins report their exits on a channel.
fn host(dir: &Path) -> (Host, mpsc::Receiver<(String, u64, Exit)>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let on_exit: OnExit = Arc::new(move |id, generation, exit| {
        let _ = tx.lock().unwrap().send((id, generation, exit));
    });
    (Host::new(dir.into(), on_exit), rx)
}

#[test]
fn the_host_lists_folders_keeps_switches_and_reports_bad_ones() {
    let dir = Scratch::new();
    let plugins = dir.path().join("plugins");
    let (mut host, _) = host(&plugins);
    // No folder: no plugins, nothing to report and nothing created.
    host.load();
    assert!(host.plugins.is_empty() && host.take_problems().is_empty());
    assert!(!plugins.exists());

    let command = "[[commands]]\nid = \"go\"\ntitle = \"Go\"\nshortcut = \"Ctrl+Alt+8\"";
    write(
        &plugins,
        "b",
        &format!("name = \"Beta\"\nrun = \"b\"\n{command}"),
    );
    write(
        &plugins,
        "a",
        &format!("name = \"alpha\"\nrun = \"a\"\n{command}"),
    );
    write(
        &plugins,
        "c",
        "name = \"Gamma\"\nrun = \"c\"\nshortcut = \"x\"",
    );
    std::fs::create_dir_all(plugins.join("empty")).unwrap();
    std::fs::create_dir_all(plugins.join(".hidden")).unwrap();
    host.load();
    let ids: Vec<_> = host.plugins.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(
        ids,
        ["a", "b", "c", "empty"],
        "by name, or folder without one"
    );
    let problems = host.take_problems();
    let texts: Vec<_> = problems.iter().map(|p| p.text.as_str()).collect();
    assert!(
        texts.iter().any(|t| t.contains("Plugin c was not loaded")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("plugin.toml is missing")),
        "{texts:?}"
    );
    // The second plugin with the same shortcut is told the first holds it.
    assert!(texts
        .iter()
        .any(|t| t.contains("Plugin Beta: Ctrl+Alt+8 already belongs to plugin a")));
    let chord = Chord::parse("Ctrl+Alt+8").unwrap();
    assert_eq!(host.shortcut(chord), Some(("a".into(), "go".into())));
    assert_eq!(
        host.plugins[1].error.as_deref(),
        Some("Ctrl+Alt+8 already belongs to plugin a")
    );

    // Off stays off across a load, and frees the shortcut for the next plugin.
    host.set_enabled("a", false).unwrap();
    assert_eq!(host.shortcut(chord), Some(("b".into(), "go".into())));
    host.load();
    assert!(!host.plugins[0].enabled && host.plugins[1].enabled);
    assert!(host.set_enabled("nope", true).is_err());
    assert!(host
        .run("a", "go", None)
        .unwrap_err()
        .contains("switched off"));
    assert!(host
        .run("b", "stop", None)
        .unwrap_err()
        .contains("Its commands: go"));
    assert!(host.run("c", "go", None).is_err());

    // A folder written after the load comes in on a reload of it, or of all.
    write(&plugins, "d", "name = \"Delta\"\nrun = \"d\"");
    assert!(host.plugins.iter().all(|p| p.id != "d"));
    host.reload("d").unwrap();
    assert!(host.plugins.iter().any(|p| p.id == "d"));
    std::fs::remove_dir_all(plugins.join("d")).unwrap();
    host.reload("d").unwrap();
    assert!(host.plugins.iter().all(|p| p.id != "d"));
    assert!(host.reload("d").is_err());
    assert!(host.reload("..").is_err());

    let status = host.status();
    assert_eq!(status["folder"], json!(plugins));
    let b = &status["plugins"][1];
    assert_eq!(b["id"], "b");
    assert_eq!(b["agent_name"], "plugin Beta");
    assert_eq!(b["commands"][0]["shortcut"], "Ctrl+Alt+8");
    assert_eq!(status["plugins"][0]["commands"][0]["shortcut"], Value::Null);
    assert!(status["plugins"][2]["error"]
        .as_str()
        .unwrap()
        .contains("shortcut"));
    assert_eq!(status["plugins"][3]["error"], "plugin.toml is missing");
    crate::shortcuts::set_plugin_keys(Vec::new());
}

#[test]
fn a_full_plugin_log_moves_aside_as_does_the_last_run() {
    let dir = Scratch::new();
    let folder = dir.path();
    std::fs::write(folder.join(LOG), "last run").unwrap();
    let mut log = Output::start(folder).unwrap();
    let read = |name| std::fs::read_to_string(folder.join(name)).unwrap();
    assert_eq!(read(OLD_LOG), "last run");
    assert_eq!(read(LOG), "");

    let line = format!("{}\n", "x".repeat(1023));
    for _ in 0..MAX_LOG_BYTES / 1024 {
        log.write(line.as_bytes());
    }
    assert_eq!(
        std::fs::metadata(folder.join(LOG)).unwrap().len(),
        MAX_LOG_BYTES
    );
    log.write(b"next\n");
    assert_eq!(read(LOG), "next\n");
    assert_eq!(
        std::fs::metadata(folder.join(OLD_LOG)).unwrap().len(),
        MAX_LOG_BYTES
    );
    // It copies a stream until the stream ends.
    log.copy(&b"and the rest\n"[..]);
    assert_eq!(read(LOG), "next\nand the rest\n");
}

#[cfg(windows)]
#[test]
fn a_locked_old_plugin_log_keeps_the_log_growing_instead_of_losing_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Scratch::new();
    let folder = dir.path();
    std::fs::write(folder.join(OLD_LOG), "older").unwrap();
    std::fs::write(folder.join(LOG), "last run\n").unwrap();
    // Open with no sharing, as an editor might hold it.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(folder.join(OLD_LOG))
        .unwrap();
    let mut log = Output::start(folder).unwrap();
    log.write(b"this run\n");
    let text = std::fs::read_to_string(folder.join(LOG)).unwrap();
    assert!(text.starts_with("last run\n"), "{text}");
    assert!(
        text.contains("could not move this log to plugin.old.log"),
        "{text}"
    );
    assert!(text.ends_with("this run\n"), "{text}");
    assert!(log.limit > log.len && log.limit <= log.len + RETRY_BYTES);
    drop(lock);
}

/// Waits for `plugin.log` of `folder` to hold `text`.
fn wait_for_log(folder: &Path, text: &str) -> String {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let log = std::fs::read_to_string(folder.join(LOG)).unwrap_or_default();
        if log.contains(text) {
            return log;
        }
        assert!(Instant::now() < until, "{text} not in the log:\n{log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_example_plugin_hears_its_events_and_commands_and_ends_with_its_host() {
    let dir = Scratch::new();
    write(dir.path(), "event-log", EXAMPLE_TOML);
    let folder = dir.path().join("event-log");
    std::fs::write(folder.join("plugin.mjs"), EXAMPLE_SCRIPT).unwrap();
    let (mut host, exits) = host(dir.path());
    host.load();
    assert!(host.take_problems().is_empty());
    assert!(!host.plugins[0].running(), "it starts on demand");
    assert!(host.wants(EventKind::PageLoaded));

    let page = TabInfo {
        tab: 4,
        url: "https://example.com/".into(),
        title: "Example".into(),
        ..Default::default()
    };
    host.deliver(&Event::PageLoaded(page));
    assert!(host.plugins[0].running());
    assert!(host.take_problems().is_empty());
    let log = wait_for_log(&folder, r#""url":"https://example.com/""#);
    assert!(
        log.contains(r#""plugin":"event-log","protocol":1,"mcp":false"#),
        "{log}"
    );
    // Without an MCP server the command says so in its log.
    host.run("event-log", "page-title", Some(4)).unwrap();
    wait_for_log(&folder, r#""tab":4,"error":"The MCP server is off"#);

    // Switched off, it ends; its exit is not held against it.
    let generation = host.plugins[0].generation;
    host.set_enabled("event-log", false).unwrap();
    assert!(!host.plugins[0].running());
    let (id, ended, _) = exits.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!((id.as_str(), ended), ("event-log", generation));
    host.exited(
        &id,
        ended,
        Exit {
            success: false,
            status: "exit code 1".into(),
        },
    );
    assert!(host.take_problems().is_empty() && host.plugins[0].error.is_none());
}

#[test]
fn a_plugin_that_fails_is_reported_and_left_alone_until_asked() {
    let dir = Scratch::new();
    write(
        dir.path(),
        "broken",
        r#"name = "Broken"
run = "node -e \"console.log('bye'); process.exit(3)\""
events = ["tab_closed"]
[[commands]]
id = "again"
title = "Again""#,
    );
    write(
        dir.path(),
        "missing",
        "name = \"Missing\"\nrun = \"no-such-program-for-tachyon\"\nstart = \"startup\"",
    );
    let (mut host, exits) = host(dir.path());
    host.load();
    // The missing program is reported at once.
    let problems = host.take_problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0]
        .text
        .starts_with("Plugin Missing could not start"));
    assert!(problems[0].details.contains("no-such-program-for-tachyon"));
    let missing = host.plugins.iter().find(|p| p.id == "missing").unwrap();
    assert!(missing.failed && missing.error.is_some());

    let closed = Event::TabClosed(TabInfo::default());
    host.deliver(&closed);
    let (id, generation, exit) = exits.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(exit.status, "exit code 3");
    host.exited(&id, generation, exit);
    let problems = host.take_problems();
    assert_eq!(problems.len(), 1);
    assert_eq!(
        problems[0].text,
        "Plugin Broken stopped with exit code 3. Its commands and a reload start it again."
    );
    assert!(
        problems[0].details.contains("bye"),
        "{}",
        problems[0].details
    );
    let broken = || host.plugins.iter().find(|p| p.id == "broken").unwrap();
    assert!(broken().failed && !broken().running());
    assert_eq!(
        host.status()["plugins"][0]["starts_on_events"],
        json!(false)
    );

    // Events leave it alone; a command starts it again.
    host.deliver(&closed);
    assert!(!host
        .plugins
        .iter()
        .find(|p| p.id == "broken")
        .unwrap()
        .running());
    host.run("broken", "again", None).unwrap();
    assert!(host
        .plugins
        .iter()
        .find(|p| p.id == "broken")
        .unwrap()
        .running());
    let (_, _, exit) = exits.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(!exit.success);
}
