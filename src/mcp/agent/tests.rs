use super::*;
use std::sync::{Arc, Mutex};

#[test]
fn multi_step_history_uses_the_destination_entry_once_and_stays_on_the_same_tab() {
    let dispatch: Dispatcher = Arc::new(|call| {
        let Call::Agent(Command {
            op, tab: Some(9), ..
        }) = call
        else {
            panic!()
        };
        match op {
            Op::Begin(_) | Op::End => Ok(json!({"generation":3})),
            Op::Cdp(method, _) if method == "Page.getNavigationHistory" => Ok(
                json!({"currentIndex":2,"entries":[{"id":7,"url":"https://first.test/"},{},{},{},{"id":11,"url":"https://last.test/"}]}),
            ),
            Op::HistoryEntry { entry, url } => {
                assert!(matches!(
                    (entry, url.as_str()),
                    (7, "https://first.test/") | (11, "https://last.test/")
                ));
                Ok(json!({}))
            }
            other => panic!("Unexpected history step {other:?}"),
        }
    });
    for forward in [true, false] {
        let who = Identity::new("one", "agent", "");
        assert!(jump(who.clone(), 9, forward, 2, &dispatch).is_ok());
        assert!(jump(who, 9, forward, 3, &dispatch).is_err());
    }
}

#[test]
fn key_sequences_validate_before_input_and_release_each_press() {
    for invalid in [
        json!({"keys":[]}),
        json!({"key":"Enter","keys":["A"]}),
        json!({"key":"Tab","repeat":0}),
        json!({"key":"Enter","hold_ms":90000}),
    ] {
        let mut args = invalid;
        args["tab"] = json!(2);
        assert!(catalog::validate("press", &args).is_err());
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let dispatch: Dispatcher = Arc::new(move |call| {
        let Call::Agent(cmd) = call else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({"generation":1})),
            Op::Cdp(method, p) if method == "Input.dispatchKeyEvent" => {
                assert_eq!(p["modifiers"], 10);
                seen.lock()
                    .unwrap()
                    .push(p["type"].as_str().unwrap().to_string());
                Ok(json!({}))
            }
            other => panic!("Unexpected press step {other:?}"),
        }
    });
    let reply = call(
        "press",
        &json!({"session":"a","tab":2,"keys":["Control","Shift","A"],"repeat":2,"snapshot":false}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false);
    assert_eq!(
        *events.lock().unwrap(),
        ["keyDown", "keyUp", "keyDown", "keyUp"]
    );
}

#[test]
fn explicit_page_navigation_only_reserves_the_main_frame() {
    let dispatch: Dispatcher = Arc::new(|call| {
        let Call::Agent(cmd) = call else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({"generation":7})),
            Op::Cdp(method, _) if method == "Page.getFrameTree" => Ok(json!({
                "frameTree":{"frame":{"id":"root"},"childFrames":[
                    {"frame":{"id":"child"},"childFrames":[{"frame":{"id":"nested"}}]}
                ]}
            })),
            Op::Cdp(method, params) if method == "Page.navigate" => {
                assert_eq!(params["frameId"], "root");
                Ok(json!({}))
            }
            Op::ChildNavigate(params) => {
                assert_eq!(params["frameId"], "nested");
                Ok(json!({}))
            }
            other => panic!("unexpected operation: {other:?}"),
        }
    });
    for frame in ["root", "nested", "missing"] {
        let args = json!({"session":"a","tab":9,"method":"Page.navigate",
            "params":{"frameId":frame,"url":"https://example.org/"}});
        let result = call("devtools", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(result["isError"], frame == "missing", "{result}");
    }
}

#[test]
fn guardrails_only_exposes_devtools_scope_and_cannot_be_batched() {
    let dispatch: Dispatcher = Arc::new(|_| panic!("guardrails should not dispatch"));
    assert!(!catalog::known("clear_site_block"));
    assert!(!catalog::batchable("guardrails"));
    let listed = call(
        "guardrails",
        &json!({"session":"a"}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    let payload: Value =
        serde_json::from_str(listed["content"][0]["text"].as_str().unwrap()).unwrap();
    let ids: Vec<_> = payload["guardrails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["devtools_scope"]);
    assert!(catalog::validate("guardrails", &json!({"clear_site":"site.test"})).is_err());
    assert!(call(
        "guardrails",
        &json!({"session":"a","off":["devtools_scope"]}),
        &Value::Null,
        &dispatch,
    )
    .is_err());
    assert_eq!(
        strip_anonymous_stack(
            "Error: No element matches selector \"#missing\"\n    at <anonymous>:97:11\n    at <anonymous>:491:2"
        ),
        "Error: No element matches selector \"#missing\""
    );
    assert_eq!(
        strip_anonymous_stack("TypeError: boom\n    at app (https://example.test/app.js:4:2)"),
        "TypeError: boom\n    at app (https://example.test/app.js:4:2)"
    );
}

#[test]
fn snapshot_cache_is_separate_per_owner_and_tab_without_exposing_the_session() {
    let dispatch: Dispatcher = Arc::new(|_| panic!("only building a script"));
    let script = |session, tab, action| {
        Job {
            dispatch: &dispatch,
            who: Identity::new(session, "Agent", ""),
            tab: Some(tab),
            generation: None,
            deadline: Instant::now(),
        }
        .script(action, &json!({}))
    };
    let id = "0123456789abcdef01234567";
    let snapshot = script(id, 1, "snapshot");
    assert!(!snapshot.contains(id));
    assert_eq!(snapshot, script(id, 1, "snapshot"));
    assert_ne!(snapshot, script(id, 2, "snapshot"));
    assert_ne!(snapshot, script("other", 1, "snapshot"));
    assert_ne!(script(id, 1, "read"), script("other", 1, "read"));
    assert!(!script(id, 1, "read").contains(id));
}

#[test]
fn pdf_arguments_are_checked_before_batch_input() {
    for invalid in [
        json!({"page":0}),
        json!({"page":-1}),
        json!({"page":1.5}),
        json!({"page":9,"end_page":4}),
        json!({"page":2,"scan_limit":0}),
        json!({"end_page":4}),
        json!({"page":1,"selector":"main"}),
    ] {
        assert!(catalog::validate_step("read", &invalid).is_err());
        assert!(catalog::validate_step("capture", &invalid).is_err());
    }
    let range = json!({"page":21,"end_page":70});
    assert!(
        catalog::validate_step("read", &json!({"page":2,"end_page":22,"scan_limit":70000})).is_ok()
    );
    assert!(catalog::validate_step("read", &range).is_ok());
    assert!(catalog::validate_step("capture", &range).is_err());
    assert!(catalog::validate_step("capture", &json!({"page":2})).is_ok());
    for mixed in [
        json!({"page":1,"region":{}}),
        json!({"page":1,"hide_popups":true}),
        json!({"page":1,"hide":"aside"}),
        json!({"page":1,"allow_blocked":true}),
    ] {
        assert!(catalog::validate_step("capture", &mixed).is_err());
    }
}

#[test]
fn scope_and_cleanup_args_are_unambiguous() {
    assert_eq!(TabScope::parse(&json!({"mine":true})), Ok(TabScope::Mine));
    assert_eq!(
        TabScope::parse(&json!({"scope":"agents"})),
        Ok(TabScope::Agents)
    );
    assert!(catalog::validate("tabs", &json!({"mine":true,"scope":"user"})).is_err());
    assert!(catalog::validate(
        "cleanup",
        &json!({"preview":true,"idle_seconds":30,"keep_review":false})
    )
    .is_ok());
    assert!(catalog::validate("cleanup", &json!({"preview":{}})).is_err());
}

#[test]
fn catalog_matches_dispatch_and_validates_every_step_before_input() {
    let tools = tools();
    let mut names = std::collections::HashSet::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        assert!(known(name) && names.insert(name));
        for key in tool["inputSchema"]["required"].as_array().unwrap() {
            assert!(tool["inputSchema"]["properties"][key.as_str().unwrap()].is_object());
        }
    }
    let dispatch: Dispatcher = Arc::new(|_| panic!("invalid batch touched the page"));
    let args = json!({"session":"a","tab":9,"actions":[{"action":"click","selector":"button"},{"action":"go"}]});
    let r = call("perform", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("Step 2"));
    assert!(call("cleanup", &json!({}), &Value::Null, &dispatch).is_err());
}

/// The page step a video call asked for, and its time.
fn video_step(params: &Value) -> (String, Value) {
    let expression = params["expression"].as_str().unwrap();
    // The request follows "(" + page.js + ")(".
    let start = include_str!("page.js").len() + 3;
    let mut call = serde_json::Deserializer::from_str(&expression[start..]).into_iter::<Value>();
    let args = call.next().unwrap().unwrap()["args"].clone();
    (args["phase"].as_str().unwrap().into(), args["time"].clone())
}

#[test]
fn browser_status_names_no_tab_and_asks_for_the_notice_only_when_told() {
    for (args, expected) in [
        (json!({"session":"a"}), false),
        (json!({"session":"a","request_restart":true}), true),
    ] {
        let dispatch: Dispatcher = Arc::new(move |c| match c {
            Call::Agent(Command {
                tab: None,
                op: Op::BrowserStatus {
                    request_restart, ..
                },
                ..
            }) => {
                assert_eq!(request_restart, expected);
                Ok(json!({"version":"0.1.0.90"}))
            }
            _ => panic!("browser status touched a page"),
        });
        let r = call("browser_status", &args, &Value::Null, &dispatch).unwrap();
        assert!(r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("0.1.0.90"));
    }
    assert!(catalog::validate("browser_status", &json!({"request_restart":"yes"})).is_err());
    assert!(catalog::validate("browser_status", &json!({"tab":1})).is_err());
    assert!(!catalog::batchable("browser_status"));
}

#[test]
fn plugins_asks_only_for_what_it_names_and_never_wakes_a_tab() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dispatch: Dispatcher = {
        let seen = seen.clone();
        Arc::new(move |c| match c {
            Call::Agent(Command {
                tab,
                op: Op::Plugins(action),
                ..
            }) => {
                seen.lock().unwrap().push((action, tab));
                Ok(json!({"plugins":[]}))
            }
            other => panic!("plugins touched a page: {other:?}"),
        })
    };
    for args in [
        json!({"session":"a"}),
        json!({"session":"a","action":"enable","plugin":"log"}),
        json!({"session":"a","action":"disable","plugin":"log"}),
        json!({"session":"a","action":"reload"}),
        json!({"session":"a","action":"reload","plugin":"log"}),
        json!({"session":"a","action":"run","plugin":"log","command":"go","tab":4}),
    ] {
        let r = call("plugins", &args, &Value::Null, &dispatch).unwrap();
        assert_ne!(r["isError"], true, "{args}: {r}");
    }
    let id = || "log".to_string();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (PluginAction::List, None),
            (PluginAction::Enable(id(), true), None),
            (PluginAction::Enable(id(), false), None),
            (PluginAction::Reload(None), None),
            (PluginAction::Reload(Some(id())), None),
            (
                PluginAction::Run {
                    plugin: id(),
                    command: "go".into()
                },
                Some(4)
            ),
        ]
    );
    for (args, says) in [
        (json!({"session":"a","action":"enable"}), "plugin"),
        (
            json!({"session":"a","action":"run","plugin":"log"}),
            "command",
        ),
        (
            json!({"session":"a","action":"remove","plugin":"log"}),
            "Unknown action",
        ),
        (json!({"session":"a","plugin":7}), "Invalid plugin"),
        (json!({"session":"a","enabled":true}), "Unexpected enabled"),
    ] {
        let error = call("plugins", &args, &Value::Null, &dispatch).unwrap_err();
        assert!(error.contains(says), "{args}: {error}");
    }
    assert_eq!(seen.lock().unwrap().len(), 6);
    assert!(!catalog::batchable("plugins"));
    let tool = catalog::tools()
        .into_iter()
        .find(|t| t["name"] == "plugins")
        .unwrap();
    assert_eq!(
        tool["inputSchema"]["properties"]["action"]["enum"],
        json!(["list", "enable", "disable", "reload", "run"])
    );
    assert_eq!(tool["inputSchema"]["required"], json!([]));
}

#[test]
fn video_sampling_requires_ownership_and_limits_each_frame() {
    let args =
        json!({"tab":1,"session":"test","times":[0,3.2],"frame_width":168,"frame_timeout_ms":8000});
    assert!(catalog::validate("video_frames", &args).is_ok());
    assert!(catalog::validate(
        "video_frames",
        &json!({"tab":1,"resume":{"times":[2.0],"video_id":"abcdefghijk"}})
    )
    .is_ok());
    assert!(catalog::validate(
        "video_frames",
        &json!({"tab":1,"times":[1.0],"resume":{"times":[2.0]}})
    )
    .is_err());
    assert!(catalog::validate(
        "video_frames",
        &json!({"tab":1,"resume":{"times":[2.0],"video_id":42}})
    )
    .is_err());
    assert!(!catalog::batchable("video_frames") && !catalog::batchable("park"));
    assert!(catalog::validate("park", &json!({"tab":1,"blank":true})).is_ok());
    for bad in [
        json!({"tab":1,"times":[]}),
        json!({"tab":1,"times":[-1]}),
        json!({"tab":1,"times":[0,1,2,3,4,5,6,7,8]}),
        json!({"tab":1,"times":[0,1],"frame_timeout_ms":8001}),
        json!({"tab":1,"times":[1],"video_id":"https://example.org/"}),
    ] {
        assert!(catalog::validate("video_frames", &bad).is_err());
    }
    assert!(catalog::validate("park", &json!({"tab":1,"blank":"yes"})).is_err());
    for (mine, important) in [(false, false), (true, true)] {
        let dispatch: Dispatcher = Arc::new(move |call| {
            let Call::Agent(cmd) = call else { panic!() };
            match cmd.op {
                Op::Begin(_) | Op::End => Ok(json!({"mine":mine,"important":important})),
                _ => panic!("sample touched another session or a user tab"),
            }
        });
        for (name, args) in [
            ("video_frames", &args),
            ("park", &json!({"tab":1,"session":"test"})),
        ] {
            let r = call(name, args, &Value::Null, &dispatch).unwrap();
            assert_eq!(r["isError"], true);
        }
    }
}

#[test]
fn video_frames_keep_partial_results_and_resume_only_missing_times() {
    let steps = Arc::new(Mutex::new(Vec::new()));
    let seen = steps.clone();
    let dispatch: Dispatcher = Arc::new(move |call| {
        let Call::Agent(cmd) = call else { panic!() };
        let params = match cmd.op {
            Op::Begin(_) | Op::End => return Ok(json!({"mine":true})),
            Op::OwnedEval(params, None) => params,
            _ => panic!("video frames must check ownership before every page step"),
        };
        let (phase, time) = video_step(&params);
        seen.lock().unwrap().push((phase.clone(), time.clone()));
        let value = match (phase.as_str(), time.as_f64()) {
            ("prepare", _) => {
                json!({"error_code":null,"support":{"vp9":"probably"},"start":2.5,
                "expect":{"source":"abc:9","duration":20,"video_id":"sample00001"}})
            }
            ("frame", Some(3.0)) => json!({"missing":"frame timeout"}),
            ("frame", Some(25.0)) => json!({"missing":"outside duration"}),
            ("frame", Some(7.0)) => return Err(TAKEN.into()),
            ("frame", Some(t)) => json!({"actual":t - 0.01,"jpeg":"YQ=="}),
            ("restore", Some(2.5)) => json!({"restored":true}),
            other => panic!("unexpected step {other:?}"),
        };
        Ok(json!({"result":{"value":value}}))
    });
    let args = json!({"tab":1,"session":"test","times":[1,3,25,4]});
    let r = call("video_frames", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], false, "{r}");
    let report: Value = serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
    assert!(report.get("expect").is_none() && report.get("start").is_none());
    assert_eq!(report["frames"][0]["image"], 1);
    assert_eq!(report["frames"][3]["image"], 2);
    assert_eq!(report["frames"][1]["missing"], "frame timeout");
    assert_eq!(report["missing"], json!([3, 25]));
    assert_eq!(
        report["resume"],
        json!({"times":[3],"video_id":"sample00001"})
    );
    assert_eq!(report["restored_time"], 2.5);
    assert_eq!(r["content"][2]["mimeType"], "image/jpeg");
    assert_eq!(r["content"].as_array().unwrap().len(), 4);
    assert_eq!(steps.lock().unwrap().last().unwrap().0, "restore");

    // Tim takes over during the second frame: keep the first, stop, and leave the player alone.
    steps.lock().unwrap().clear();
    let args = json!({"tab":1,"session":"test","times":[1,7,4],"frame_timeout_ms":100});
    let r = call("video_frames", &args, &Value::Null, &dispatch).unwrap();
    let report: Value = serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["frames"][0]["image"], 1);
    assert_eq!(report["frames"][1]["missing"], TAKEN);
    assert_eq!(report["frames"][2]["missing"], TAKEN);
    assert_eq!(report["stopped"], TAKEN);
    assert!(report.get("resume").is_none() && report.get("restored_time").is_none());
    let phases: Vec<_> = steps.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert_eq!(phases, ["prepare", "frame", "frame"]);
}

#[test]
fn a_refused_video_still_reports_its_error_and_playback_support() {
    let dispatch: Dispatcher = Arc::new(|call| {
        let Call::Agent(cmd) = call else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({"mine":true})),
            Op::OwnedEval(_, None) => Ok(json!({"result":{"value":{"error_code":4,
                "error":"unsupported source","error_message":"MEDIA_ELEMENT_ERROR: Format error",
                "support":{"avc":"unsupported"},"unavailable":"Video failed to load"}}})),
            _ => panic!("a failed player must not be sought"),
        }
    });
    let args = json!({"tab":1,"session":"test","times":[1,2]});
    let r = call("video_frames", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    let report: Value = serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["error_code"], 4);
    assert_eq!(report["support"]["avc"], "unsupported");
    assert_eq!(report["missing"], json!([1, 2]));
    assert!(r["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Video failed to load"));
}

#[test]
fn park_records_the_place_only_while_the_tab_is_still_this_sessions() {
    for (taken, expected) in [(false, false), (true, true)] {
        let dispatch: Dispatcher = Arc::new(move |call| {
            let Call::Agent(cmd) = call else { panic!() };
            match cmd.op {
                Op::Begin(_) | Op::End => Ok(json!({"mine":true})),
                Op::OwnedEval(params, None) => {
                    assert!(params["expression"]
                        .as_str()
                        .unwrap()
                        .ends_with("(null,{\"phase\":\"park\"})"));
                    Ok(json!({"result":{"value":{"url":"http://127.0.0.1/v.html","time":12.5}}}))
                }
                Op::Park(place, blank) => {
                    assert!(blank && place["time"] == 12.5);
                    if taken {
                        Err(TAKEN.into())
                    } else {
                        Ok(json!({}))
                    }
                }
                _ => panic!("park must not touch the page another way"),
            }
        });
        let r = call(
            "park",
            &json!({"tab":1,"session":"test","blank":true}),
            &Value::Null,
            &dispatch,
        )
        .unwrap();
        assert_eq!(r["isError"], expected, "{r}");
        if !taken {
            assert_eq!(
                r["structuredContent"]["result"]["url"],
                "http://127.0.0.1/v.html"
            );
            assert_eq!(r["structuredContent"]["result"]["blank"], true);
        }
    }
}

#[test]
fn stable_capture_rejects_moving_targets_without_returning_the_frame() {
    for bad in [
        json!({"padding":4}),
        json!({"selector":"div","padding":129}),
        json!({"element":"id","stable_ms":5001}),
    ] {
        assert!(catalog::validate_step("capture", &bad).is_err());
    }
    let captured = Mutex::new(false);
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Cdp(method, _) if method == "Runtime.evaluate" => {
                let x = if *captured.lock().unwrap() { 272 } else { 104 };
                Ok(json!({"result":{"value":{"clip":{"x":x}}}}))
            }
            Op::Cdp(method, params) => {
                assert_eq!(method, "Page.captureScreenshot");
                assert_eq!(params["captureBeyondViewport"], false);
                assert!(params.get("clip").is_none());
                *captured.lock().unwrap() = true;
                Ok(json!({"data":"stale image"}))
            }
            _ => Ok(json!({"generation":0})),
        }
    });
    let args = json!({"tab":1,"session":"test","selector":"main","stable_ms":1,"padding":4});
    let result = call("capture", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(result["isError"], true);
    assert!(result.to_string().contains("Layout changed"));
    assert!(!result.to_string().contains("stale image"));
}

#[test]
fn private_checks_skip_personal_metadata_even_after_a_navigation() {
    let dispatcher: Dispatcher = Arc::new(|call| {
        let Call::Agent(cmd) = call else { panic!() };
        match cmd.op {
            Op::Cdp(_, _) => Ok(json!({"result":{"value":{"handle_matches":true}}})),
            Op::Begin(_) | Op::End => Ok(
                json!({"tab":1,"private":true,"url":"https://x.test/private","title":"secret","task":"secret","session":"secret","generation":0}),
            ),
            _ => panic!("read woke extra services"),
        }
    });
    for (name, args) in [
        (
            "snapshot",
            json!({"mask":true,"account_rows":".row","verbose":true,"tab":1,"session":"test"}),
        ),
        (
            "page_status",
            json!({"current_handle":".current","expected_handle":"@example","tab":1,"session":"test"}),
        ),
    ] {
        let answer = call(name, &args, &Value::Null, &dispatcher).unwrap();
        let info: Value =
            serde_json::from_str(answer["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(info, json!({"tab":1,"private":true}));
        assert!(!answer.to_string().contains("secret"));
    }
    assert!(catalog::validate("snapshot", &json!({"tab":1,"account_rows":"div"})).is_err());
    assert!(!catalog::batchable("page_status"));
    assert!(catalog::validate("page_status", &json!({"tab":1,"current_handle":".all"})).is_err());
}

#[test]
fn settled_page_status_keeps_readiness_details_private_and_does_not_scroll() {
    let args = json!({"tab":1,"session":"agent","ready":{"selector":"main","absent":"loading"},
        "checkbox_label":"Setting","sections":".section","timeout":5000});
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        assert!(!cmd.include_notices);
        match cmd.op {
            Op::Cdp(_, params) => {
                let expr = params["expression"].as_str().unwrap();
                if expr.contains("checkbox_matches") {
                    Ok(
                        json!({"result":{"value":{"checkbox_matches":1,"checkbox":{"checked":false},"sections":2}}}),
                    )
                } else {
                    Ok(
                        json!({"result":{"value":{"matched":true,"title":"secret","url":"https://example.test/secret"}}}),
                    )
                }
            }
            Op::Begin(_) | Op::Status | Op::End => {
                Ok(json!({"tab":1,"private":true,"title":"secret","loaded":true}))
            }
            _ => panic!(),
        }
    });
    let response = call("page_status", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(response["isError"], false);
    assert!(!response.to_string().contains("secret"));
    let state: Value =
        serde_json::from_str(response["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(state["checkbox"]["checked"], false);
    assert_eq!(state["sections"], 2);
    assert!(catalog::validate(
        "page_status",
        &json!({"tab":1,"ready":{"selector":"#test","scroll":true}})
    )
    .is_err());
    assert!(catalog::validate("page_status", &json!({"tab":1,"checkbox_label":" "})).is_err());
}

#[test]
fn report_read_waits_before_collecting_scoped_context() {
    let args = json!({"tab":1, "session":"agent", "view":"tables", "mask":true,
        "report":{"filters":".active","date_range":"#dates","currency":".money","region":"#region"},
        "ready":{"selected":"#advanced","absent":"Overview","selector":"#panel"}});
    let waited = Mutex::new(false);
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Cdp(_, params) => {
                let expr = params["expression"].as_str().unwrap();
                if expr.contains("currency_markers") {
                    assert!(*waited.lock().unwrap());
                    assert!(expr.contains("rowSelector"));
                    Ok(json!({"result":{"value":{"text":"rows","report":{"filters":["Shorts"]}}}}))
                } else {
                    assert!(expr.contains("control not selected"));
                    *waited.lock().unwrap() = true;
                    Ok(json!({"result":{"value":{"matched":true,"title":"private title"}}}))
                }
            }
            Op::Begin(_) | Op::Status | Op::End => {
                Ok(json!({"tab":1,"loaded":true,"title":"private title"}))
            }
            _ => panic!(),
        }
    });
    let response = call("read", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(response["isError"], false);
    assert!(response.to_string().contains("Shorts"));
    assert!(!response.to_string().contains("private title"));
    for bad in [
        json!({"report":{"filters":" "}}),
        json!({"report":{"region":false}}),
        json!({"report":{"other":".item"}}),
        json!({"ready":{"selector":"main","scroll":true}}),
        json!({"timeout":20}),
    ] {
        assert!(catalog::validate_step("read", &bad).is_err());
    }
}

#[test]
fn read_views_require_explicit_table_context_for_hidden_rows() {
    let table = json!({"tab":4, "view":"tables", "collapsed":true,"mask":true});
    assert!(catalog::validate("read", &table).is_ok());
    assert!(catalog::validate_step("read", &json!({"view":"typo"})).is_err());
    assert!(catalog::validate_step("read", &json!({"view":"article","collapsed":true})).is_err());
    assert!(catalog::validate_step("read", &json!({"view":"tables","collapsed":"yes"})).is_err());
}

#[test]
fn read_search_is_validated_before_batch_input() {
    let args = json!({"tab":1,"find":"a.b","context":0,"offset":12});
    assert!(catalog::validate("read", &args).is_ok());
    assert!(catalog::validate("snapshot", &args).is_err());
    for bad in [
        json!({"find":""}),
        json!({"find":"\u{200b}\u{ad}"}),
        json!({"find":"a".repeat(257)}),
        json!({"find":"a","context":501}),
        json!({"context":1}),
    ] {
        assert!(catalog::validate_step("read", &bad).is_err());
    }
}

#[test]
fn batch_uses_one_tab_stops_on_failure_and_reports_human_activity() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        assert_eq!(cmd.tab, Some(8));
        assert_eq!(cmd.who.session, "session-1");
        record.lock().unwrap().push(cmd.op.clone());
        match cmd.op {
            Op::Cdp(_, _) => Err("page closed".into()),
            _ => Ok(json!({"important":true,"generation":0})),
        }
    });
    let args = json!({"tab":8,"actions":[{"action":"mute","muted":true},{"action":"press","key":"Enter"},{"action":"mute","muted":false}]});
    let r = call(
        "perform",
        &args,
        &json!({"tachyon/session":"session-1"}),
        &dispatch,
    )
    .unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("Tim interacted"));
    assert!(r.to_string().contains("Step 2"));
    let seen = seen.lock().unwrap();
    assert!(matches!(
        seen.as_slice(),
        [Op::BeginBatch(first), Op::Mute(true), Op::Cdp(..), Op::End] if first == "mute"
    ));
}

#[test]
fn a_batch_whose_later_step_would_be_refused_sends_nothing() {
    let sent = Arc::new(Mutex::new(0));
    let count = sent.clone();
    let dispatch: Dispatcher = Arc::new(move |_| {
        *count.lock().unwrap() += 1;
        Ok(json!({"generation":0}))
    });
    for step in [
        json!({"action":"press","key":"Invalid+Enter"}),
        json!({"action":"press","key":"F13"}),
        json!({"action":"press","key":"Ctrl+"}),
        json!({"action":"click"}),
        json!({"action":"hover","x":5}),
        json!({"action":"fill","text":"a"}),
        json!({"action":"select","value":"a"}),
        json!({"action":"capture","region":{"x":0,"width":10,"height":10}}),
        json!({"action":"capture","region":{"x":0,"y":0,"width":0,"height":10}}),
        json!({"action":"capture","region":{"x":0,"y":0,"width":5000,"height":5000}}),
        json!({"action":"media","seek":3,"rate":32}),
    ] {
        let args = json!({"session":"a","tab":3,
            "actions":[{"action":"mute","muted":false}, step]});
        let r = call("perform", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(r["isError"], true);
        assert!(r.to_string().contains("Step 2"), "{r}");
    }
    let alone = json!({"session":"a","tab":3,"key":"Invalid+Enter"});
    assert!(call("press", &alone, &Value::Null, &dispatch).is_err());
    assert_eq!(*sent.lock().unwrap(), 0);
    for (name, args) in [
        ("press", json!({"key":"Ctrl+A"})),
        ("press", json!({"key":"Shift+Space"})),
        ("click", json!({"x":5,"y":6})),
        ("hover", json!({"element":"e1"})),
        ("fill", json!({"selector":"#q","text":""})),
        ("select", json!({"element":"e2","value":"de"})),
        (
            "capture",
            json!({"region":{"x":-5,"y":0,"width":4000,"height":4000}}),
        ),
        ("media", json!({"rate":0})),
        ("media", json!({"rate":0.0625})),
    ] {
        assert!(catalog::validate_step(name, &args).is_ok(), "{name} {args}");
    }
    let key =
        |chord: &'static str| parse_chord(chord).map(|c| (c.key, c.modifiers, c.code, c.text));
    assert_eq!(key("Ctrl+Shift+a"), Ok(("a", 10, 65, "a")));
    assert_eq!(key("Space"), Ok((" ", 0, 32, " ")));
}

#[test]
fn failed_confirmation_keeps_input_delivery_and_batch_progress() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap();
                if expr.contains(r#""op":"fill""#) {
                    Ok(json!({"result":{"value":true}}))
                } else if expr.contains(r#""op":"point""#) {
                    Ok(json!({"result":{"value":{"x":2,"y":3}}}))
                } else {
                    Err("Observation failed".into())
                }
            }
            Op::Cdp(method, params) if method == "Input.insertText" => {
                if params["text"] == "unknown" {
                    Err("Link lost".into())
                } else {
                    Ok(json!({}))
                }
            }
            Op::Cdp(_, _) => Ok(json!({})),
            _ => Ok(json!({"tab":1,"loaded":true,"mine":true,"generation":0})),
        }
    });
    let failed = |tool, mut args: Value| {
        args["session"] = json!("a");
        args["tab"] = json!(1);
        let response = call(tool, &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(response["isError"], true, "{response}");
        let metadata: Value =
            serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(metadata["tool_errors"].is_array());
        metadata
    };
    let fill = json!({"selector":"#q","text":"private draft","ready":{"selector":"#done"}});
    let info = failed("fill", fill.clone());
    assert_eq!(info["input"]["delivery"], "sent");
    assert_eq!(info["input"]["failed_phase"], "confirmation");
    assert!(!info.to_string().contains("private draft"));
    let click = failed("click", json!({"selector":"button"}));
    assert_eq!(click["input"]["delivery"], "sent");
    assert_eq!(click["input"]["failed_phase"], "snapshot");
    let lost = failed("fill", json!({"selector":"#q","text":"unknown"}));
    assert_eq!(lost["input"]["delivery"], "unknown");
    let mut second = fill;
    second["action"] = json!("fill");
    let batch = failed(
        "perform",
        json!({"actions":[{"action":"press","key":"Tab"},second]}),
    );
    assert_eq!(batch["completed_steps"], 1);
    assert_eq!(batch["failed_step"], 2);
    assert_eq!(batch["input"]["action"], "fill");
    assert_eq!(batch["input"]["delivery"], "sent");
}

#[test]
fn content_conditions_work_during_load_and_reject_invalid_batches() {
    let ready = json!({"selector":"main","min_chars":10,"absent":"Loading"});
    let args = json!({"tab":1,"session":"test","ready":ready});
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Cdp(method, params) => {
                assert_eq!(method, "Runtime.evaluate");
                assert!(params["expression"].as_str().unwrap().contains("min_chars"));
                Ok(
                    json!({"result":{"value":{"matched":true,"title":"Loaded","url":"https://example.com"}}}),
                )
            }
            Op::Begin(_) | Op::Status | Op::End => {
                Ok(json!({"loaded":true,"loading":true,"tab":1}))
            }
            _ => panic!(),
        }
    });
    let response = call("wait", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(response["isError"], false);
    assert!(response["content"][1]["text"]
        .as_str()
        .unwrap()
        .contains("Loaded"));
    for bad in [
        json!({}),
        json!({"stable_ms":20000}),
        json!({"typo":1}),
        json!({"label":"Missing selector"}),
    ] {
        assert!(
            catalog::validate_step("click", &json!({"selector":"button","ready":bad})).is_err()
        );
    }
    assert!(catalog::validate(
        "open",
        &json!({"url":"about:blank","wait":false,"ready":ready})
    )
    .is_err());
}

#[test]
fn tabs_cpu_sampling_is_explicit_and_bounded() {
    for bad in [
        json!(-1),
        json!(0),
        json!(1),
        json!(11),
        json!(2.5),
        json!("5"),
    ] {
        assert!(catalog::validate("tabs", &json!({"cpu_seconds":bad})).is_err());
    }
    for seconds in [2, 10] {
        assert!(catalog::validate("tabs", &json!({"cpu_seconds":seconds})).is_ok());
    }
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(Command {
            op: Op::Tabs { details, .. },
            ..
        }) = c
        else {
            panic!("must not touch discarded tabs")
        };
        assert!(details);
        Ok(json!({"tabs":[
            {"tab":12, "loaded":false, "renderer_client":null, "last_resume":null},
            {"tab":13, "owner":"Tim", "loaded":true, "private":true},
            {"tab":14, "owner":"Tim", "loaded":false}
        ]}))
    });
    let r = call(
        "tabs",
        &json!({"details":true}),
        &json!({"tachyon/session":"one"}),
        &dispatch,
    )
    .unwrap();
    let result: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    let row = &result["tabs"][0];
    assert!(row.get("renderer_client").is_none());
    assert_eq!(row.get("renderer_pid"), Some(&Value::Null));
    assert_eq!(row["renderer_note"], "No loaded page");
    assert!(row.get("renderer_cpu_percent").is_none());
    assert!(result.get("cpu_sample_ms").is_none());
    assert_eq!(
        result["tabs"][1],
        json!({"tab":13, "owner":"Tim", "loaded":true, "private":true})
    );
    assert_eq!(
        result["tabs"][2],
        json!({"tab":14, "owner":"Tim", "loaded":false})
    );
}

#[test]
fn review_and_tab_inventory_do_not_wake_the_page() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Tabs {
                scope: TabScope::Mine,
                details: true,
            } => Ok(json!({"tabs":[]})),
            Op::Review(true) => {
                assert_eq!(cmd.tab, Some(4));
                assert_eq!(cmd.who.label, "Video");
                Ok(json!({"kept_for_review":true}))
            }
            _ => panic!("inventory must not activate a page"),
        }
    });
    let meta = json!({"tachyon/session":"one"});
    let args = json!({"tab":4,"keep":true,"label":"Video"});
    assert!(call("review_tab", &args, &meta, &dispatch).is_ok());
    assert!(call(
        "tabs",
        &json!({"mine":true,"details":true}),
        &meta,
        &dispatch
    )
    .is_ok());
    assert!(!catalog::batchable("review_tab"));
}

#[test]
fn label_renames_or_clears_the_group_without_touching_a_tab() {
    let dispatch: Dispatcher = Arc::new(|c| match c {
        Call::Agent(Command {
            who,
            tab: None,
            op: Op::Label,
            ..
        }) => Ok(json!({ "label": who.label })),
        _ => panic!("label touched a tab"),
    });
    let meta = json!({"tachyon/session":"session-1"});
    let r = call(
        "label",
        &json!({"label":" Switch card\n to Revolut "}),
        &meta,
        &dispatch,
    )
    .unwrap();
    assert!(r.to_string().contains("Switch card to Revolut"));
    let r = call("label", &json!({"label":""}), &meta, &dispatch).unwrap();
    assert!(r.to_string().contains(r#"\"label\":\"\""#));
    assert!(call("label", &json!({}), &meta, &dispatch).is_err());
    assert!(!catalog::batchable("label"));
}

#[test]
fn request_summaries_do_not_include_headers_or_bodies() {
    let v=diagnostic("Network.requestWillBeSent",br#"{"requestId":"5","request":{"method":"POST","url":"https://example.com","headers":{"Authorization":"secret"},"postData":"secret"}}"#).unwrap();
    assert_eq!(v["id"], "5");
    assert!(!v.to_string().contains("secret"));
}

#[test]
fn evaluation_keeps_exact_types_and_takeover_notice() {
    for (value, kind) in [
        (Value::Null, "null"),
        (json!("null"), "string"),
        (json!(false), "boolean"),
        (json!(42), "number"),
        (json!([1]), "array"),
        (json!({"n":1}), "object"),
    ] {
        let answer = value.clone();
        let dispatch: Dispatcher = Arc::new(move |c| {
            let Call::Agent(cmd) = c else { panic!() };
            match cmd.op {
                Op::Cdp(_, _) => Ok(json!({"result":{"value":answer}})),
                Op::Begin(_) | Op::End => Ok(json!({"tab":4,"important":true})),
                _ => panic!(),
            }
        });
        let args = json!({"session":"a","tab":4,"script":"example"});
        let r = call("evaluate", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(r["structuredContent"]["type"], kind);
        assert_eq!(r["structuredContent"].get("result"), Some(&value));
        assert!(r["structuredContent"]["metadata"]["notice"].is_string());
        assert_eq!(r["content"][1], text(value));
    }
}

#[test]
fn routine_reads_keep_ids_and_content_with_optional_full_details() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Cdp(_, _) => {
                Ok(json!({"result":{"value":{"text":"sample","total":6,"next":null}}}))
            }
            Op::Begin(_) | Op::End => Ok(json!({
                "tab":842788125,"generation":1,"owner":"Codex","mine":true,"session":"session-1",
                "action":"read","actor":"Codex","title":"Sample","loaded":true,
                "url":"about:blank","loading":false,"playing":false,"muted":true,
                "working": matches!(cmd.op,Op::Begin(_)), "important":false,
                "popups":[],"error":null,"dialog":null,"opener":null,
            })),
            _ => panic!(),
        }
    });
    let args = json!({"tab":842788125,"session":"session-1"});
    let brief = call("read", &args, &Value::Null, &dispatch).unwrap();
    let mut args = args;
    args["verbose"] = json!(true);
    let full = call("read", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(
        brief["content"][0]["text"],
        concat!(r#"{"mine":true,"tab":842788125}"#, "\n")
    );
    assert_eq!(brief["content"][1], full["content"][1]);
    assert!(brief.get("structuredContent").is_none());
    args["structured"] = json!(true);
    let named = call("read", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(named["structuredContent"]["result"]["text"], "sample");
    assert_eq!(named["content"], full["content"]);
    assert!(full["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("about:blank"));
    args["verbose"] = json!("true");
    assert!(call("read", &args, &Value::Null, &dispatch).is_err());
}

#[test]
fn navigation_ownership_dialogs_and_user_activity_survive_compaction() {
    let before = json!({"tab":7,"url":"https://example.com","mine":false,"owner_relation":"user","owner":"Tim","muted":true});
    let mut after = before.clone();
    after["url"] = json!("https://example.com/next");
    after["popups"] = json!([8]);
    after["dialog"] = json!({"message":"Continue?"});
    after["tabs_used_by_tim"] = json!([4, 5]);
    after["user_interacted_ms_ago"] = json!(0);
    after["speaker_muted"] = json!(false);
    let expected = after.clone();
    compact_status("click", &before, &mut after);
    assert_eq!(after, expected);

    let owned_before = json!({
        "tab": 9, "mine": true, "owner_relation": "mine", "owner": "Agent",
        "important": false, "takeover_reason": null, "url": "https://a.test/"
    });
    let mut owned_after = owned_before.clone();
    compact_status("read", &owned_before, &mut owned_after);
    assert_eq!(
        owned_after,
        json!({"tab": 9, "mine": true, "owner_relation": "mine"})
    );

    let mut taken = owned_before.clone();
    taken["important"] = json!(true);
    taken["takeover_reason"] = json!("user_navigation");
    compact_status("read", &owned_before, &mut taken);
    assert_eq!(taken["important"], true);
    assert_eq!(taken["takeover_reason"], "user_navigation");
}

/// A fake browser for check: one new tab 5 that loads to a final URL.
fn check_browser(seen: Arc<Mutex<Vec<Op>>>, load_error: Option<&'static str>) -> Dispatcher {
    Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        seen.lock().unwrap().push(cmd.op.clone());
        if !matches!(cmd.op, Op::Open { .. }) {
            assert_eq!(cmd.tab, Some(5), "check touched another tab");
        }
        let page = json!({"tab":5,"mine":true,"owner":"Codex","session":"s","generation":0,
            "url":"https://shop.test/item#saved","title":"Item","loaded":true,"loading":false});
        match cmd.op {
            Op::Open { .. } => Ok(json!({"tab":5})),
            Op::Begin(_) => Ok(json!({"tab":5,"mine":true,"owner":"Codex","session":"s",
                "generation":0,"url":"https://shop.test/item","title":"","loaded":false,"loading":true})),
            Op::Status => Ok(
                json!({"loaded":true,"loading":false,"url":"https://shop.test/item#saved",
                "error":load_error}),
            ),
            Op::Cdp(method, params) => {
                assert_eq!(method, "Runtime.evaluate");
                let expr = params["expression"].as_str().unwrap();
                if expr.contains("responseStatus") {
                    assert!(expr.contains(r##"{"selector":"#price"}"##));
                    Ok(
                        json!({"result":{"value":{"url":"https://shop.test/item#saved","hash":"#saved",
                        "title":"Item","status":200,
                        "element":{"count":1,"exists":true,"visible":true,"text":"12 EUR"}}}}),
                    )
                } else {
                    Ok(
                        json!({"result":{"value":{"state":"complete","url":"https://shop.test/item#saved"}}}),
                    )
                }
            }
            Op::End => Ok(page),
            Op::Target => Ok(json!("A1B2C3")),
            Op::Close => Ok(json!({"closed":true})),
            other => panic!("check sent {other:?}"),
        }
    })
}

#[test]
fn existing_tab_check_never_opens_navigates_or_closes() {
    for err in [None, Some("Page failed")] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dispatch = check_browser(seen.clone(), err);
        let args = json!({"session":"s","tab":5,"selector":"#price"});
        let reply = call("check", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(reply["isError"], err.is_some());
        let seen = seen.lock().unwrap();
        assert!(matches!(seen.first(),Some(Op::Begin(name)) if name=="check_existing"));
        assert!(matches!(seen.last(), Some(Op::End)));
        assert!(!seen
            .iter()
            .any(|op| matches!(op, Op::Open { .. } | Op::Close | Op::OwnedNavigate(_))));
    }
    assert!(catalog::validate("check", &json!({"url":"https://a.test","muted":false})).is_ok());
    assert!(catalog::validate("read", &json!({"tab":1,"max_matches":0,"find":"a"})).is_err());
}

#[test]
fn check_reads_a_fresh_background_tab_once_and_closes_only_that_tab() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dispatch = check_browser(seen.clone(), None);
    let args = json!({"session":"s","url":"https://shop.test/item","selector":"#price"});
    let r = call("check", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], false, "{r}");
    let result = &r["structuredContent"]["result"];
    assert_eq!(result["hash"], "#saved");
    assert_eq!(result["status"], 200);
    assert_eq!(result["element"]["text"], "12 EUR");
    let info = &r["structuredContent"]["metadata"];
    assert_eq!(info, &json!({"tab":5,"mine":true,"closed":true}));
    let seen = seen.lock().unwrap();
    assert!(matches!(
        seen.first(),
        Some(Op::Open {
            activate: false,
            muted: true,
            private: false,
            canvas: None,
            ..
        })
    ));
    assert!(matches!(seen.last(), Some(Op::Close)));
    assert!(!seen.iter().any(|op| matches!(op, Op::Target)));
    assert!(!catalog::batchable("check"));
    for bad in [
        json!({"url":"https://a.test","tab":1}),
        json!({"url":"https://a.test","activate":true}),
        json!({"tab":5,"muted":false}),
        json!({"tab":5,"keep":false}),
        json!({"tab":5,"visitor":true}),
        json!({"url":"https://a.test","keep":"yes"}),
        json!({"selector":"main"}),
    ] {
        assert!(catalog::validate("check", &bad).is_err(), "{bad}");
    }
    let verbose = json!({"url":"https://a.test","verbose":true,"ready":{"selector":"main"}});
    assert!(catalog::validate("check", &verbose).is_ok());
}

#[test]
fn a_kept_check_returns_its_target_and_a_failed_check_still_closes() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dispatch = check_browser(seen.clone(), None);
    let args =
        json!({"session":"s","url":"https://shop.test/item","selector":"#price","keep":true});
    let r = call("check", &args, &Value::Null, &dispatch).unwrap();
    let info = &r["structuredContent"]["metadata"];
    assert_eq!(info["cdp_target"], "A1B2C3");
    assert!(info.get("closed").is_none());
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|op| matches!(op, Op::Close)));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let dispatch = check_browser(seen.clone(), Some("net::ERR_NAME_NOT_RESOLVED"));
    let args = json!({"session":"s","url":"https://shop.test/item"});
    let r = call("check", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("ERR_NAME_NOT_RESOLVED"));
    assert!(matches!(seen.lock().unwrap().last(), Some(Op::Close)));
}

#[test]
fn open_and_tabs_name_the_devtools_target_of_own_loaded_tabs_only() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Tabs { .. } => Ok(json!({"session":"s","tabs":[
                {"tab":1,"mine":true,"loaded":true},
                {"tab":2,"mine":false,"loaded":true},
                {"tab":3,"mine":true,"loaded":false},
            ]})),
            Op::Target => match cmd.tab {
                Some(1) => Ok(json!("AA11")),
                Some(4) => Ok(json!("BEEF")),
                other => panic!("asked for the target of tab {other:?}"),
            },
            Op::Open { .. } => Ok(json!({"tab":4})),
            Op::Begin(_) | Op::End => Ok(json!({"tab":4,"mine":true,"loaded":false})),
            other => panic!("unexpected {other:?}"),
        }
    });
    let r = call("tabs", &json!({"session":"s"}), &Value::Null, &dispatch).unwrap();
    let listing: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    let rows = listing["tabs"].as_array().unwrap();
    assert_eq!(rows[0]["cdp_target"], "AA11");
    assert!(rows[1].get("cdp_target").is_none() && rows[2].get("cdp_target").is_none());

    let args = json!({"session":"s","url":"https://a.test","wait":false,"label":"Test"});
    let r = call("open", &args, &Value::Null, &dispatch).unwrap();
    let info: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["tab"], 4);
    assert_eq!(info["cdp_target"], "BEEF");
}

fn page_op(params: &Value) -> String {
    let expr = params["expression"].as_str().unwrap_or_default();
    [
        "capture_prepare",
        "capture_restore",
        "images_start",
        "images_step",
        "images_finish",
    ]
    .into_iter()
    .find(|op| expr.contains(&format!("\"op\":\"{op}\"")))
    .unwrap_or("other")
    .to_owned()
}

/// Splits a page evaluation into whether it was owned, its method and params.
fn evaluation(op: Op) -> Option<(bool, String, Value)> {
    match op {
        Op::OwnedEval(params, None) => Some((true, "Runtime.evaluate".into(), params)),
        Op::Cdp(method, params) => Some((false, method, params)),
        _ => None,
    }
}

#[test]
fn covered_element_capture_reports_the_layer_and_restores_hidden_popups() {
    let shots = Arc::new(Mutex::new(0));
    let restores = Arc::new(Mutex::new(0));
    let used = Arc::new(Mutex::new(false));
    let (s, r, tim) = (shots.clone(), restores.clone(), used.clone());
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        let Some((owned, method, params)) = evaluation(cmd.op) else {
            return Ok(json!({"generation":0,"loaded":true,"mine":true}));
        };
        if method == "Page.captureScreenshot" {
            *s.lock().unwrap() += 1;
            return Ok(json!({"data":"aW1hZ2U="}));
        }
        // The UI thread refuses an owned evaluation once Tim used the tab.
        if owned && *tim.lock().unwrap() {
            return Err(TAKEN.into());
        }
        match page_op(&params).as_str() {
            "capture_prepare" => {
                assert!(owned, "popups were hidden without the ownership check");
                Ok(json!({"result":{"value":{
                    "covered":{"element":"a-1","role":"dialog","label":"Cookie choices"},
                    "hidden":[{"element":"a-2","role":"listbox","label":"#tag"}]}}}))
            }
            "capture_restore" => {
                *r.lock().unwrap() += 1;
                Ok(json!({"result":{"value":{"restored":1}}}))
            }
            _ => Ok(json!({"result":{"value":{"x":0,"y":0,"width":4,"height":4,"scale":1}}})),
        }
    });
    let mut args = json!({"tab":1,"session":"a","selector":"#photo","hide_popups":true});
    let refused = call("capture", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(refused["isError"], true);
    assert!(refused.to_string().contains("Cookie choices"));
    assert_eq!((*shots.lock().unwrap(), *restores.lock().unwrap()), (0, 1));
    args["allow_blocked"] = json!(true);
    let taken = call("capture", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(taken["isError"], false);
    let blocks = taken["content"].as_array().unwrap();
    assert!(blocks[1]["text"]
        .as_str()
        .unwrap()
        .contains("Cookie choices"));
    assert_eq!(blocks[2]["type"], "image");
    assert_eq!((*shots.lock().unwrap(), *restores.lock().unwrap()), (1, 2));
    // Begin still reported an untouched tab. The check at dispatch sees Tim.
    *used.lock().unwrap() = true;
    for hide in [json!({"hide_popups":true}), json!({"hide":"#consent"})] {
        let mut args = json!({"tab":1,"session":"a","allow_blocked":true});
        args.as_object_mut()
            .unwrap()
            .extend(hide.as_object().unwrap().clone());
        let refused = call("capture", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(refused["isError"], true);
        assert!(refused.to_string().contains("untouched tab"));
    }
    assert_eq!((*shots.lock().unwrap(), *restores.lock().unwrap()), (1, 2));
}

#[test]
fn failed_pages_stop_element_captures_and_annotate_page_captures() {
    let failing = Arc::new(Mutex::new(false));
    let fail = failing.clone();
    let restored = Arc::new(Mutex::new(false));
    let back = restored.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        let Some((_, method, params)) = evaluation(cmd.op) else {
            return Ok(json!({"generation":0,"loaded":true,"mine":true}));
        };
        if method != "Runtime.evaluate" {
            return if *fail.lock().unwrap() {
                Err("frame failed".into())
            } else {
                Ok(json!({"data":"aW1hZ2U="}))
            };
        }
        match page_op(&params).as_str() {
            "capture_prepare" => Ok(json!({"result":{"value":{
                "page":{"failed":"http_status","http_status":404,"title":"Error Page"},
                "hidden":[{"role":"menu"}]}}})),
            "capture_restore" => {
                *back.lock().unwrap() = true;
                Ok(json!({"result":{"value":{"restored":1}}}))
            }
            other => panic!("unexpected page op {other}"),
        }
    });
    let element = json!({"tab":1,"session":"a","selector":"img","hide_popups":true});
    let stopped = call("capture", &element, &Value::Null, &dispatch).unwrap();
    assert_eq!(stopped["isError"], true);
    assert!(stopped.to_string().contains("404") && stopped.to_string().contains("Error Page"));
    let page = json!({"tab":1,"session":"a","hide_popups":true});
    let shot = call("capture", &page, &Value::Null, &dispatch).unwrap();
    assert_eq!(shot["isError"], false);
    assert!(shot["content"][1]["text"].as_str().unwrap().contains("404"));
    assert_eq!(shot["content"][2]["type"], "image");
    *restored.lock().unwrap() = false;
    *failing.lock().unwrap() = true;
    let failed = call("capture", &page, &Value::Null, &dispatch).unwrap();
    assert_eq!(failed["isError"], true);
    assert!(
        *restored.lock().unwrap(),
        "popups stayed hidden after a failed capture"
    );
}

#[test]
fn image_pass_scrolls_only_while_the_tab_stays_untouched_and_always_finishes() {
    // Ownership at the start, Tim using the tab after the first step, a failing
    // step, then the scroll flag of each step that ran and whether the view is put back.
    for (mine, important, takeover, step_fails, scrolls, restore) in [
        (true, false, false, false, vec![true, true], true),
        (true, true, false, false, vec![false, false], false),
        (false, false, false, false, vec![false, false], false),
        (true, false, true, false, vec![true, false], false),
        (true, false, false, true, vec![], true),
    ] {
        let finished = Arc::new(Mutex::new(None));
        let steps = Arc::new(Mutex::new(Vec::new()));
        let (done, seen) = (finished.clone(), steps.clone());
        let dispatch: Dispatcher = Arc::new(move |c| {
            let Call::Agent(cmd) = c else { panic!() };
            let Some((owned, _, params)) = evaluation(cmd.op) else {
                return Ok(json!({"generation":0,"loaded":true,"mine":mine,"important":important}));
            };
            let mut seen = seen.lock().unwrap();
            let used = !mine || important || (takeover && !seen.is_empty());
            if owned && used {
                return Err(TAKEN.into());
            }
            let expr = params["expression"].as_str().unwrap();
            let flag = |key: &str| expr.contains(&format!("\"{key}\":true"));
            match page_op(&params).as_str() {
                "images_start" => {
                    assert_eq!(flag("scroll"), owned, "{expr:.200}");
                    assert_eq!(flag("scroll"), mine && !important);
                    Ok(json!({"result":{"value":{"images":2}}}))
                }
                "images_step" => {
                    assert_eq!(flag("scroll"), owned);
                    if step_fails {
                        return Ok(
                            json!({"exceptionDetails":{"text":"The page changed during the image pass"}}),
                        );
                    }
                    seen.push(owned);
                    Ok(json!({"result":{"value":{"done":seen.len() == 2}}}))
                }
                "images_finish" => {
                    assert_eq!(flag("restore"), owned);
                    *done.lock().unwrap() = Some(flag("restore"));
                    Ok(json!({"result":{"value":{"images":2,
                        "loaded":[{"i":0,"src":"https://example.test/a.jpg"}],
                        "missing":[{"i":1,"reason":"no source"}]}}}))
                }
                other => panic!("unexpected page op {other}"),
            }
        });
        let args = json!({"tab":3,"session":"a","selector":".card","timeout":20000});
        let r = call("images", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(*finished.lock().unwrap(), Some(restore));
        assert_eq!(*steps.lock().unwrap(), scrolls);
        assert_eq!(r["isError"], step_fails);
        if !step_fails {
            assert!(r["content"][1]["text"]
                .as_str()
                .unwrap()
                .contains("no source"));
        }
    }
    for bad in [
        json!({"tab":1}),
        json!({"tab":1,"selector":"img","elements":["a"]}),
        json!({"tab":1,"elements":[]}),
        json!({"tab":1,"selector":" "}),
        json!({"tab":1,"selector":"img","limit":201}),
        json!({"tab":1,"selector":"img","scroll":"yes"}),
    ] {
        assert!(catalog::validate("images", &bad).is_err(), "{bad}");
    }
    assert!(catalog::validate("images", &json!({"tab":1,"elements":["a-1"],"limit":5})).is_ok());
    assert!(!catalog::batchable("images") && !catalog::batchable("image"));
    assert!(catalog::validate_step("capture", &json!({"hide":""})).is_err());
    assert!(
        catalog::validate_step("capture", &json!({"hide":"#banner","hide_popups":true})).is_ok()
    );
}

#[test]
fn image_inspection_uses_a_private_background_tab_and_closes_it_unless_tim_took_it() {
    for (html, used) in [(false, false), (true, false), (false, true)] {
        let closes = Arc::new(Mutex::new(0));
        let count = closes.clone();
        let dispatch: Dispatcher = Arc::new(move |c| match c {
            Call::Agent(Command { op, tab, .. }) => match op {
                Op::Open {
                    private,
                    muted,
                    activate,
                    ..
                } => {
                    assert!(private && muted && !activate);
                    Ok(json!({"tab":5}))
                }
                Op::Close => {
                    assert_eq!(tab, Some(5));
                    *count.lock().unwrap() += 1;
                    Ok(json!({"closed":!used}))
                }
                Op::Status => {
                    Ok(json!({"loaded":true,"loading":false,"url":"https://x.test/a.png"}))
                }
                Op::OwnedEval(_, None) if used => Err(TAKEN.into()),
                Op::OwnedEval(params, None) => {
                    assert_eq!(tab, Some(5));
                    assert!(params["expression"]
                        .as_str()
                        .unwrap()
                        .contains("encodedBodySize"));
                    Ok(json!({"result":{"value":if html {
                        json!({"type":"text/html","http_status":200,"title":"Listing"})
                    } else {
                        json!({"type":"image/png","http_status":200,"width":40,"height":30,
                            "clip":{"x":0,"y":0,"width":40,"height":30,"scale":1}})
                    }}}))
                }
                Op::Cdp(method, params) => {
                    assert_eq!(tab, Some(5));
                    if method == "Page.captureScreenshot" {
                        assert_eq!(params["format"], "png");
                        assert_eq!(params["clip"]["width"], 40);
                        return Ok(json!({"data":"cG5n"}));
                    }
                    assert!(!params["expression"]
                        .as_str()
                        .unwrap()
                        .contains("encodedBodySize"));
                    Ok(
                        json!({"result":{"value":{"state":"complete","url":"https://x.test/a.png"}}}),
                    )
                }
                _ => Ok(json!({"generation":0,"loaded":true,"loading":false})),
            },
            _ => panic!("closed a tab without checking Tim's use"),
        });
        let args = json!({"session":"a","url":"https://x.test/a.png"});
        let r = call("image", &args, &Value::Null, &dispatch);
        assert_eq!(*closes.lock().unwrap(), 1);
        if used {
            let e = r.unwrap_err();
            assert!(e.contains("Tim switched") && e.contains("Tab 5 was left open"));
        } else if html {
            let e = r.unwrap_err();
            assert!(e.contains("Not an image") && !e.contains("left open"));
        } else {
            let r = r.unwrap();
            let info = r["content"][0]["text"].as_str().unwrap();
            assert!(info.contains("\"width\":40") && !info.contains("clip"));
            assert!(!info.contains("tab_left_open"));
            assert_eq!(r["content"][1]["mimeType"], "image/png");
        }
    }
    let refuse: Dispatcher = Arc::new(|_| panic!("a rejected URL opened a tab"));
    for url in [
        "file:///C:/a.png",
        "javascript:alert(1)",
        "https://x.test/a b.png",
    ] {
        assert!(call(
            "image",
            &json!({"session":"a","url":url}),
            &Value::Null,
            &refuse
        )
        .is_err());
    }
    assert!(catalog::validate("image", &json!({"url":"https://x.test/a","max_size":32})).is_err());
}

#[test]
fn a_hidden_fill_target_moves_to_its_visible_match_only_in_an_untouched_own_tab() {
    for used in [false, true] {
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let typed = inputs.clone();
        let dispatch: Dispatcher = Arc::new(move |c| {
            let Call::Agent(cmd) = c else { panic!() };
            match cmd.op {
                // The UI thread refuses the retry once the tab is not this session's own.
                Op::OwnedEval(_, None) if used => Err(TAKEN.into()),
                Op::OwnedEval(params, None) => {
                    let expr = params["expression"].as_str().unwrap();
                    if expr.contains(r#""op":"verify_edit""#) {
                        assert!(expr.contains(r#""element":"p-2""#));
                        assert!(expr.contains(r#""expected":"alpha""#));
                        assert_eq!(typed.lock().unwrap().len(), 1);
                        return Ok(json!({"result":{"value":"matched"}}));
                    }
                    assert!(
                        expr.contains(r#""element":"p-2""#) && expr.contains(r#""retry":false"#)
                    );
                    Ok(json!({"result":{"value":{"field":"p-2"}}}))
                }
                Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                    let expr = params["expression"].as_str().unwrap();
                    let value = if expr.contains(r#""op":"fill""#) {
                        json!({"focused":false,"retry":"p-2","match_count":1,
                            "target":{"element":"p-1","state":"hidden","label":"Search playlists"},
                            "matches":[{"element":"p-2","state":"visible","same_id":true}]})
                    } else {
                        assert!(expr.contains(r#""count":".result""#), "{expr:.300}");
                        json!({"matched":true,"url":"https://a.test/","count":2})
                    };
                    Ok(json!({"result":{"value":value}}))
                }
                Op::Cdp(method, params) => {
                    typed.lock().unwrap().push((method, params));
                    Ok(json!({}))
                }
                Op::Status => Ok(json!({"loaded":true,"loading":false,"url":"https://a.test/"})),
                _ => Ok(json!({"generation":0,"loaded":true,"mine":!used})),
            }
        });
        let args = json!({"tab":1,"session":"a","selector":"#q","text":"alpha","snapshot":false,"verify":true,
            "ready":{"count":".result","stable_ms":0}});
        let r = call("fill", &args, &Value::Null, &dispatch).unwrap();
        let text = r.to_string();
        assert_eq!(r["isError"], used, "{text}");
        let inputs = inputs.lock().unwrap();
        if used {
            assert!(text.contains("not tried") && text.contains("p-2") && text.contains("hidden"));
            assert!(inputs.is_empty(), "typed after a refused retry");
        } else {
            assert_eq!(inputs.len(), 1);
            assert_eq!(inputs[0].0, "Input.insertText");
            assert_eq!(inputs[0].1["text"], "alpha");
            let answer: Value =
                serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
            assert_eq!(answer["retargeted"]["to"], "p-2");
            assert_eq!(answer["verification"], "matched");
            assert!(!text.contains("alpha"));
            assert_eq!(answer["retargeted"]["from"]["state"], "hidden");
            assert_eq!(answer["ready"]["count"], 2);
        }
    }
    let step = |args: Value| catalog::validate_step("fill", &args);
    assert!(step(
        json!({"selector":"#q","text":"a","ready":{"count":".r","stable_ms":800},"timeout":5000})
    )
    .is_ok());
    assert!(step(json!({"selector":"#q","text":"a","ready":{"count":" "}})).is_err());
    assert!(step(json!({"selector":"#q","text":"a","retry":false})).is_err());
}

fn page_load(id: &str, frame: &str, url: &str, redirect: Option<u64>) -> Value {
    let mut request = json!({"requestId":id,"frameId":frame,"type":"Document",
        "request":{"method":"GET","url":url}});
    if let Some(status) = redirect {
        request["redirectResponse"] = json!({"status":status,"url":"https://hidden.test/?secret"});
    }
    diagnostic(
        "Network.requestWillBeSent",
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap()
}

#[test]
fn page_loads_name_their_reason_and_keep_no_queries() {
    for (url, reason) in [
        ("https://consent.youtube.com/m?continue=x", Some("consent")),
        ("https://example.org/cookie-settings", Some("consent")),
        (
            "https://accounts.google.com/ServiceLogin?continue=x",
            Some("sign-in"),
        ),
        ("https://example.org/en-US/login.html", Some("sign-in")),
        ("https://www.youtube.com/?gl=DE", Some("region")),
        ("https://example.org/de-de/home", Some("region")),
        ("https://example.org/tv/home?q=consent", None),
    ] {
        assert_eq!(diagnostics::navigation_reason(url), reason, "{url}");
    }
    let image = diagnostic(
        "Network.requestWillBeSent",
        &serde_json::to_vec(&json!({"requestId":"9","frameId":"F","type":"Image",
            "request":{"method":"GET","url":"https://example.org/a.png?secret"}}))
        .unwrap(),
    )
    .unwrap();
    let events = json!([
        page_load("1", "F", "http://example.org/start?secret", None),
        image,
        page_load("2", "A", "https://ads.test/frame?secret", None),
        page_load("1", "F", "https://example.org/start?secret", Some(301)),
        page_load("1", "F", "https://www.example.org/start", Some(301)),
        page_load("1", "F", "https://www.example.de/start", Some(302)),
        page_load("3", "F", "http://127.0.0.2/next?secret", None),
    ]);
    let chain = visitor::redirects(&events, "F");
    assert_eq!(
        json!(chain),
        json!([
            {"url":"http://example.org/start"},
            {"url":"https://example.org/start","status":301,"reason":"https"},
            {"url":"https://www.example.org/start","status":301,"reason":"www"},
            {"url":"https://www.example.de/start","status":302,"reason":"region"},
            {"url":"http://127.0.0.2/next","via":"page"},
        ])
    );
    assert!(!json!(chain).to_string().contains("secret"));
    // A page load is not counted as a document response in a summary.
    let summary = diagnostics::report(json!({"events":events}), &json!({"summary":true}));
    assert_eq!(summary["documents"], json!([]));
}

/// A fake browser for a visitor check of `target` in new tab 7. `takeover` makes
/// the UI thread refuse the navigation as if Tim switched to the tab.
fn visitor_browser(
    target: &'static str,
    takeover: bool,
    log: Arc<Mutex<Vec<String>>>,
) -> Dispatcher {
    let events = json!([
        page_load("1", "F", target, None),
        page_load("2", "G", "https://ads.test/frame?secret", None),
        page_load("3", "F", "https://site.test/home?from=start&secret", None),
        page_load(
            "3",
            "F",
            "https://site.test/intl/de/home?gl=DE&secret",
            Some(302)
        ),
        page_load(
            "3",
            "F",
            "https://site.test/consent?continue=%2Fhome%3Fsecret",
            Some(303)
        ),
    ]);
    Arc::new(move |c| {
        let Call::Agent(Command { op, tab, .. }) = c else {
            panic!()
        };
        let mut log = log.lock().unwrap();
        let navigated = log.iter().any(|step| step == "navigate");
        let address = if navigated {
            "https://site.test/consent?continue=secret"
        } else {
            "about:blank"
        };
        if !matches!(op, Op::Open { .. }) {
            assert_eq!(tab, Some(7), "the visitor check touched another tab");
        }
        match op {
            Op::Open {
                url,
                private,
                muted,
                activate,
                ..
            } => {
                assert!(url == "about:blank" && private && muted && !activate);
                log.push("open".into());
                Ok(json!({"tab":7}))
            }
            Op::Events(Some(true), true) => {
                log.push("record".into());
                Ok(json!({"events":null}))
            }
            Op::Events(Some(false), false) => {
                log.push("stop".into());
                Ok(json!({"events":events.clone(),"enabled":true}))
            }
            Op::OwnedNavigate(_) if takeover => Err(TAKEN.into()),
            Op::OwnedNavigate(url) => {
                assert_eq!(url, target);
                log.push("navigate".into());
                Ok(json!({"frameId":"F","loaderId":"L2"}))
            }
            Op::Close => {
                log.push("close".into());
                Ok(json!({"closed":!takeover}))
            }
            Op::Status => Ok(json!({"loaded":true,"loading":false,"url":address})),
            Op::Cdp(method, params) => match method.as_str() {
                "Network.getCookies" => {
                    assert_eq!(params["urls"], json!([target]));
                    Ok(json!({"cookies":[]}))
                }
                "Page.getFrameTree" => Ok(json!({"frameTree":{"frame":{"id":"F",
                    "loaderId":if navigated {"L2"} else {"L1"}}}})),
                "Network.enable" | "Network.disable" => {
                    log.push(method.clone());
                    Ok(json!({}))
                }
                "Runtime.evaluate" => {
                    let expr = params["expression"].as_str().unwrap();
                    let value = if expr.contains("checkbox_label") {
                        log.push("markers".into());
                        assert!(expr.contains(r#""sections":".shelf""#));
                        json!({"state":"complete","account":"signed_out_marker",
                            "dialog_sign_in":false,"sections":3,"consent":true})
                    } else if expr.contains("responseStatus") {
                        json!({"url":"https://site.test/consent?continue=secret#top","hash":"#top",
                            "title":"Before you continue","status":200})
                    } else if expr.contains("stable_ms") {
                        // The default settle time also holds the section count still.
                        assert!(
                            expr.contains(r#""count":".shelf""#)
                                && expr.contains(r#""stable_ms":1000"#)
                        );
                        json!({"matched":true,"url":address,"count":3})
                    } else {
                        json!({"state":"complete","url":address})
                    };
                    Ok(json!({"result":{"value":value}}))
                }
                other => panic!("unexpected {other}"),
            },
            Op::Begin(_) | Op::End => Ok(json!({"tab":7,"mine":true,"private":true,
                "generation":0,"loaded":true,"loading":false,"url":address,"title":"Consent"})),
            other => panic!("unexpected {other:?}"),
        }
    })
}

#[test]
fn a_visitor_check_records_every_page_load_in_a_closed_private_tab_without_queries() {
    let target = "https://site.test/start?ref=secret";
    let log = Arc::new(Mutex::new(Vec::new()));
    let dispatch = visitor_browser(target, false, log.clone());
    let args = json!({"session":"a","url":target,"visitor":true,"sections":".shelf",
        "consent":"#consent","signed_out":"#signin"});
    let r = call("check", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], false, "{r}");
    assert!(!r.to_string().contains("secret"), "{r}");
    let result = &r["structuredContent"]["result"];
    assert_eq!(result["url"], "https://site.test/consent");
    let visitor = &result["visitor"];
    assert_eq!(
        visitor["redirects"],
        json!([
            {"url":"https://site.test/start"},
            {"url":"https://site.test/home","via":"page"},
            {"url":"https://site.test/intl/de/home","status":302,"reason":"region"},
            {"url":"https://site.test/consent","status":303,"reason":"consent"},
        ])
    );
    assert_eq!(visitor["signed_out"], true);
    assert_eq!(visitor["account"], "signed_out_marker");
    assert_eq!(
        (&visitor["sections"], &visitor["consent"]),
        (&json!(3), &json!(true))
    );
    assert_eq!(visitor["settled"], true);
    let info = &r["structuredContent"]["metadata"];
    assert_eq!(
        (&info["closed"], &info["private"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        *log.lock().unwrap(),
        [
            "open",
            "record",
            "Network.enable",
            "navigate",
            "stop",
            "Network.disable",
            "markers",
            "close"
        ]
    );

    // Tim switched to the tab before it loaded: nothing loads, recording stops and it stays.
    let log = Arc::new(Mutex::new(Vec::new()));
    let dispatch = visitor_browser(target, true, log.clone());
    let r = call("check", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("Tim used the visitor tab"));
    assert!(!r.to_string().contains("secret"), "{r}");
    assert_eq!(
        *log.lock().unwrap(),
        [
            "open",
            "record",
            "Network.enable",
            "stop",
            "Network.disable",
            "close"
        ]
    );

    for bad in [
        json!({"url":"https://a.test","visitor":true,"keep":true}),
        json!({"url":"https://a.test","visitor":true,"private":false}),
        json!({"url":"https://a.test","sections":"section"}),
        json!({"url":"https://a.test","visitor":true,"consent":" "}),
        json!({"url":"file:///C:/a.html","visitor":true}),
    ] {
        assert!(catalog::validate("check", &bad).is_err(), "{bad}");
    }
    let good = json!({"url":"https://a.test","visitor":true,"sections":"section",
        "signed_in":"#avatar","ready":{"count":"section","stable_ms":500}});
    assert!(catalog::validate("check", &good).is_ok());
}

#[test]
fn approval_requests_carry_one_plain_reason_name_no_tab_and_cannot_be_batched() {
    let untouched: Dispatcher = Arc::new(|_| panic!("an invalid request reached Tim"));
    for reason in [
        json!(""),
        json!(" \n "),
        json!("x".repeat(REASON_LIMIT + 1)),
        json!("Ring\u{7}the bell"),
        json!(7),
    ] {
        let args = json!({"session":"a","reason":reason});
        assert!(call("request_approval", &args, &Value::Null, &untouched).is_err());
    }
    assert!(catalog::validate("request_approval", &json!({"reason":"Pay","tab":1})).is_err());
    assert!(!catalog::batchable("request_approval"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let dispatch: Dispatcher = Arc::new(move |c| match c {
        Call::Agent(Command {
            tab: None,
            op: Op::RequestApproval(reason, seconds),
            ..
        }) => {
            seen.lock().unwrap().push((reason, seconds));
            Ok(json!({"approved":false,"answer":"declined"}))
        }
        other => panic!("an approval request touched a page: {other:?}"),
    });
    let args = json!({"session":"a","reason":"  Delete the\n Upload key\ton create.roblox.com "});
    let r = call("request_approval", &args, &Value::Null, &dispatch).unwrap();
    assert!(r["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("declined"));
    let longest = "y".repeat(REASON_LIMIT);
    let args = json!({"session":"a","reason":longest,"timeout_seconds":75});
    call("request_approval", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        [
            (
                "Delete the Upload key on create.roblox.com".to_owned(),
                APPROVAL_SECONDS
            ),
            (longest, 75)
        ]
    );
    // The tool tells agents how long Tim has, as the browser enforces it.
    let tool = tools()
        .into_iter()
        .find(|t| t["name"] == "request_approval")
        .unwrap();
    assert_eq!(
        tool["inputSchema"]["properties"]["timeout_seconds"]["default"],
        APPROVAL_SECONDS
    );
    assert!(catalog::validate(
        "request_approval",
        &json!({"reason":"Read it","timeout_seconds":0})
    )
    .is_err());
    assert_eq!(
        tool["inputSchema"]["properties"]["reason"]["maxLength"],
        REASON_LIMIT
    );
}

#[test]
fn a_site_the_ad_blocker_turns_away_says_so_and_unblock_opens_it_once() {
    const BLOCKED: &str = "Tachyon's ad blocker blocked sentry.io: sentry.io is on Tachyon's \
        built-in list of ad and tracker sites.";
    let seen = Arc::new(Mutex::new(Vec::new()));
    let ops = seen.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        ops.lock().unwrap().push(cmd.op.clone());
        let unblocked = ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, Op::Unblock(u) if u.url == "https://sentry.io/"));
        let page = json!({"tab":3,"mine":true,"generation":0,"url":"https://sentry.io/",
            "loaded":true,"loading":false});
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(page),
            Op::Unblock(_) => Ok(Value::Null),
            Op::Cdp(method, _) if method == "Page.navigate" && !unblocked => {
                Ok(json!({"errorText":"net::ERR_ABORTED"}))
            }
            Op::Cdp(method, _) if method == "Page.navigate" => Ok(json!({"loaderId":"L"})),
            Op::Status if !unblocked => Ok(json!({"loaded":true,"loading":false,
                "error":BLOCKED,"blocked_page":{"host":"sentry.io","list":"built-in"}})),
            Op::Status => Ok(json!({"loaded":true,"loading":false})),
            Op::Cdp(..) => Ok(json!({"result":{"value":{"state":"complete",
                "url":"https://sentry.io/"}}})),
            other => panic!("unexpected {other:?}"),
        }
    });
    let args = json!({"session":"s","tab":3,"url":"https://sentry.io/","snapshot":false});
    let r = call("go", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    assert!(r["structuredContent"].is_null());
    let info: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["tool_errors"][0], BLOCKED, "{r}");

    let mut args = args;
    args["unblock"] = json!(true);
    let r = call("go", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], false, "{r}");
    let mut ops = seen.lock().unwrap();
    let unblock = ops
        .iter()
        .position(|op| matches!(op, Op::Unblock(u) if !u.always))
        .unwrap();
    let navigate = ops
        .iter()
        .rposition(|op| matches!(op, Op::Cdp(m, _) if m == "Page.navigate"))
        .unwrap();
    assert!(
        unblock < navigate,
        "the site is allowed before the tab goes there"
    );
    // Always allow is there for agents too, and implies unblock.
    ops.clear();
    drop(ops);
    args["unblock"] = json!(false);
    args["always_allow"] = json!(true);
    let r = call("go", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], false, "{r}");
    assert!(seen.lock().unwrap().iter().any(|op| matches!(op,
        Op::Unblock(u) if u.always && u.url == "https://sentry.io/")));
    assert!(catalog::validate("open", &json!({"url":"https://sentry.io/","unblock":true})).is_ok());
    assert!(catalog::validate(
        "go",
        &json!({"tab":1,"url":"https://sentry.io/","always_allow":true})
    )
    .is_ok());
    assert!(
        catalog::validate("check", &json!({"url":"https://sentry.io/","unblock":true})).is_ok()
    );
    assert!(catalog::validate(
        "go",
        &json!({"tab":1,"url":"https://sentry.io/","unblock":"yes"})
    )
    .is_err());
}

#[test]
fn blocked_hosts_show_with_a_new_page_and_when_they_change() {
    let blocked = json!({"hosts":{"doubleclick.net":3}});
    let before = json!({"tab":1,"mine":true,"url":"https://news.test/","blocked":blocked});
    let mut read = before.clone();
    compact_status("read", &before, &mut read);
    assert!(
        read.get("blocked").is_none(),
        "an unchanged tally stays out of routine reads"
    );
    let mut grown = before.clone();
    grown["blocked"]["hosts"]["clarity.ms"] = json!(1);
    compact_status("read", &before, &mut grown);
    assert_eq!(grown["blocked"]["hosts"]["clarity.ms"], 1);
    let mut opened = before.clone();
    compact_status("go", &before, &mut opened);
    assert_eq!(opened["blocked"], blocked);
}

#[test]
fn synchronous_page_reads_skip_await_promise_and_ready_waits_wake_frozen_tabs() {
    let seen = Arc::new(Mutex::new(Vec::<(String, Option<bool>)>::new()));
    let log = seen.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(action) => {
                log.lock().unwrap().push((format!("begin:{action}"), None));
                Ok(json!({"tab":1,"mine":true,"loaded":true,"loading":false}))
            }
            Op::Status => Ok(json!({"loaded":true,"loading":false,"url":"https://a.test/"})),
            Op::End => Ok(json!({"tab":1,"mine":true,"loaded":true,"loading":false})),
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                let await_promise = params["awaitPromise"].as_bool();
                let expr = params["expression"].as_str().unwrap_or("");
                let tag = if expr.contains("readyState") && expr.contains("control not selected") {
                    "ready_js"
                } else if expr.contains("\"op\":\"read\"") {
                    "read_js"
                } else if expr.contains("\"op\":\"snapshot\"") {
                    "snapshot_js"
                } else if expr.contains("axis-labels") {
                    "chart_js"
                } else {
                    "eval_js"
                };
                log.lock().unwrap().push((tag.into(), await_promise));
                if tag == "ready_js" {
                    Ok(json!({"result":{"value":{"matched":true,"url":"https://a.test/"}}}))
                } else if tag == "chart_js" {
                    Ok(json!({"result":{"value":{"kind":"svg","status":"ok"}}}))
                } else {
                    Ok(json!({"result":{"value":{"text":"ok","view":"ok","next":null}}}))
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    });

    // Plain read, snapshot, and chart stay Inspect (no _ready wake) and use awaitPromise: false.
    assert_eq!(
        call(
            "read",
            &json!({"session":"s","tab":1}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );
    assert_eq!(
        call(
            "snapshot",
            &json!({"session":"s","tab":1}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );
    assert_eq!(
        call(
            "chart",
            &json!({"session":"s","tab":1,"selector":"svg"}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );
    // Arbitrary evaluate keeps awaitPromise: true.
    assert_eq!(
        call(
            "evaluate",
            &json!({"session":"s","tab":1,"script":"Promise.resolve(1)"}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );
    // read / page_status / chart with ready send *_ready so frozen background tabs wake to settle.
    assert_eq!(
        call(
            "read",
            &json!({"session":"s","tab":1,"ready":{"absent":"Loading"}}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );
    assert_eq!(
        call(
            "chart",
            &json!({"session":"s","tab":1,"selector":"svg","ready":{"absent":"Loading"}}),
            &Value::Null,
            &dispatch
        )
        .unwrap()["isError"],
        false
    );

    let entries = seen.lock().unwrap();
    assert_eq!(
        *entries,
        [
            ("begin:read".into(), None),
            ("read_js".into(), Some(false)),
            ("begin:snapshot".into(), None),
            ("snapshot_js".into(), Some(false)),
            ("begin:chart".into(), None),
            ("chart_js".into(), Some(false)),
            ("begin:evaluate".into(), None),
            ("eval_js".into(), Some(true)),
            ("begin:read_ready".into(), None),
            ("ready_js".into(), Some(false)),
            ("read_js".into(), Some(false)),
            ("begin:chart_ready".into(), None),
            ("ready_js".into(), Some(false)),
            ("chart_js".into(), Some(false)),
        ]
    );
}

#[test]
fn read_with_ready_preserves_timeout_reason_and_masks_private_errors() {
    assert_eq!(
        Job::settle_error(
            "Timed out waiting for page content (old text still visible)".into(),
            true,
            "report"
        ),
        "Timed out waiting for page content (old text still visible)"
    );
    assert_eq!(
        Job::settle_error(
            "A dialog is blocking the requested content".into(),
            false,
            "report"
        ),
        "A dialog is blocking the requested content"
    );
    assert_eq!(
        Job::settle_error(
            "Failed to load https://private.example/secret".into(),
            true,
            "page"
        ),
        "Requested page content did not settle"
    );
    let shown =
        "Timed out waiting for page content (text missing). The tab stays open and shows {\"title\":\"secret (1)\"}";
    assert_eq!(
        Job::settle_error(shown.into(), true, "page"),
        "Timed out waiting for page content (text missing)"
    );
    assert_eq!(Job::settle_error(shown.into(), false, "chart"), shown);
}

/// A loaded page that never shows the awaited text.
fn unmet(cmd: Command) -> ResultValue {
    match cmd.op {
        Op::Begin(_) | Op::End => Ok(json!({"tab":1,"mine":true,"session":"s","title":"Sign in",
            "url":"https://a.test/","loaded":true,"loading":true,"dialog":null,"error":null})),
        Op::Status => Ok(json!({"loaded":true,"loading":true,"url":"https://a.test/"})),
        Op::Cdp(_, params) => {
            let expr = params["expression"].as_str().unwrap();
            Ok(if expr.contains("more_headings") {
                json!({"result":{"value":{"document":"complete","title":"Sign in","headings":["Welcome"]}}})
            } else {
                json!({"result":{"value":{"matched":false,"reason":"text missing","missing":["text"]}}})
            })
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn an_unmet_condition_leads_with_the_error_and_what_the_loaded_page_shows() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        unmet(cmd)
    });
    for (args, reason) in [
        (json!({"ready":{"text":"Total"}}), "(text missing)"),
        (json!({"text":"Total"}), "(not met: text)"),
    ] {
        let mut args = args;
        args["session"] = json!("s");
        args["tab"] = json!(1);
        args["timeout"] = json!(1);
        let r = call("wait", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(r["isError"], true);
        let status = r["content"][0]["text"].as_str().unwrap();
        assert!(
            status.starts_with(r#"{"tool_errors":["Timed out"#),
            "{status}"
        );
        assert!(
            status.contains(reason) && status.contains("Welcome"),
            "{status}"
        );
        let info: Value = serde_json::from_str(status).unwrap();
        assert_eq!(info["tab"], 1);
        // Loading already says the page is not finished. Its title is known.
        assert_eq!(info["loading"], true);
        assert!(info.get("loaded").is_none() && info.get("title_pending").is_none());
    }
}

#[test]
fn a_met_condition_snapshots_at_once_and_every_block_is_its_own_line() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({"tab":1,"mine":true,"loaded":true})),
            Op::Status => Ok(json!({"loaded":true,"loading":false})),
            Op::Cdp(_, params) => Ok(match params["expression"].as_str() {
                Some(e) if e.contains(r#""op":"snapshot""#) => {
                    json!({"result":{"value":{"view":"ok"}}})
                }
                Some(e) if e.contains(r#""op":"point""#) => {
                    json!({"result":{"value":{"x":1,"y":1}}})
                }
                _ => json!({"result":{"value":{"matched":true}}}),
            }),
            other => panic!("unexpected {other:?}"),
        }
    });
    let run = |ready: bool| {
        let mut args = json!({"session":"s","tab":1,"selector":"button"});
        if ready {
            args["ready"] = json!({"text":"Saved"});
        }
        let started = Instant::now();
        let r = call("click", &args, &Value::Null, &dispatch).unwrap();
        (r, started.elapsed())
    };
    let (reply, plain) = run(false);
    assert!(plain >= Duration::from_millis(100));
    let joined: String = reply["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["text"].as_str().unwrap())
        .collect();
    assert_eq!(joined.lines().count(), 3);
    for line in joined.lines() {
        serde_json::from_str::<Value>(line).unwrap();
    }
    // The fastest of a few runs, so a busy machine does not decide this.
    let quick = (0..5).map(|_| run(true).1).min().unwrap();
    assert!(quick < Duration::from_millis(100), "{quick:?}");
}

#[test]
fn an_unknown_argument_names_the_closest_one_and_the_whole_list() {
    let refused = |name: &str, args: Value| catalog::validate(name, &args).unwrap_err();
    let error = refused("click", json!({"tab":1,"selector":"a","timeout_ms":5}));
    assert!(
        error.starts_with("Unexpected timeout_ms for click. Closest: timeout."),
        "{error}"
    );
    assert!(error.ends_with("ready, timeout."), "{error}");
    // The wrong name is reported before the argument it was meant to be.
    assert!(refused("click", json!({"tab":1,"elemnt":"x"})).contains("Closest: element."));
    assert!(!refused("click", json!({"tab":1,"colour":"x"})).contains("Closest"));
    let step = catalog::validate_step("press", &json!({"tab":1,"key":"a"})).unwrap_err();
    assert!(step.starts_with("Unexpected tab for press.") && !step.contains("Arguments: tab"));
}

#[test]
fn click_retries_briefly_while_a_closing_overlay_covers_the_target() {
    let attempts = Arc::new(Mutex::new(0usize));
    let clicks = Arc::new(Mutex::new(0usize));
    let attempts_ref = attempts.clone();
    let clicks_ref = clicks.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({"tab":1,"mine":true,"loaded":true})),
            Op::Status => Ok(json!({"loaded":true,"loading":false})),
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                assert_eq!(params["awaitPromise"], json!(false));
                let mut n = attempts_ref.lock().unwrap();
                *n += 1;
                if *n < 3 {
                    Ok(
                        json!({"exceptionDetails":{"exception":{"description":"Error: Element covered by div \"\""}}}),
                    )
                } else {
                    Ok(json!({"result":{"value":{"x":42,"y":24}}}))
                }
            }
            Op::Cdp(method, _) if method == "Input.dispatchMouseEvent" => {
                *clicks_ref.lock().unwrap() += 1;
                Ok(json!({}))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let reply = call(
        "click",
        &json!({"session":"s","tab":1,"selector":"button","snapshot":false}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false, "{reply}");
    assert_eq!(*attempts.lock().unwrap(), 3);
    assert_eq!(*clicks.lock().unwrap(), 3);
}

#[test]
fn open_surfaces_http_error_on_timeout_and_verification_challenges_when_detected() {
    // 1. Timeout on a 404 page includes HTTP 404 in the error message.
    let not_found: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        assert_eq!(cmd.include_notices, matches!(cmd.op, Op::End));
        match cmd.op {
            Op::Open { .. } => Ok(json!({"tab":10})),
            Op::Begin(_) | Op::End => Ok(
                json!({"tab":10,"mine":true,"http_status":404,"loaded":true,"loading":false,"url":"https://raw.test/missing"}),
            ),
            Op::Status => Ok(
                json!({"loaded":true,"loading":false,"http_status":404,"url":"https://raw.test/missing"}),
            ),
            Op::Cdp(method, _) if method == "Runtime.evaluate" => Ok(
                json!({"result":{"value":{"matched":false,"reason":"text too short","url":"https://raw.test/missing"}}}),
            ),
            Op::Target => Ok(json!("T10")),
            _ => Ok(json!({})),
        }
    });
    let reply = call(
        "open",
        &json!({"session":"s","url":"https://raw.test/missing","timeout":50,"snapshot":false,"ready":{"min_chars":200}}),
        &Value::Null,
        &not_found,
    )
    .unwrap();
    assert_eq!(reply["isError"], true);
    let info: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        info["tool_errors"][0]
            .as_str()
            .unwrap()
            .contains("HTTP 404"),
        "{info}"
    );
    assert_eq!(info["http_status"], 404);
    assert!(info["tool_errors"][0]
        .as_str()
        .unwrap()
        .contains("The tab stays open"));

    // 2. Successful open surfaces a detected verification challenge and HTTP status.
    let challenged: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Open { .. } => Ok(json!({"tab":11})),
            Op::Begin(_) | Op::End => Ok(
                json!({"tab":11,"mine":true,"http_status":403,"loaded":true,"loading":false,"url":"https://gated.test/"}),
            ),
            Op::Status => Ok(
                json!({"loaded":true,"loading":false,"http_status":403,"url":"https://gated.test/"}),
            ),
            Op::Target => Ok(json!("T11")),
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap();
                if expr.contains("challenges.cloudflare.com") {
                    Ok(
                        json!({"result":{"value":{"detected":true,"kind":"cloudflare","signal":"Just a moment..."}}}),
                    )
                } else {
                    Ok(
                        json!({"result":{"value":{"state":"complete","url":"https://gated.test/","title":"Just a moment..."}}}),
                    )
                }
            }
            _ => Ok(json!({})),
        }
    });
    let reply = call(
        "open",
        &json!({"session":"s","url":"https://gated.test/","snapshot":false}),
        &Value::Null,
        &challenged,
    )
    .unwrap();
    assert_eq!(reply["isError"], false, "{reply}");
    let info: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["http_status"], 403);
    assert_eq!(info["verification_challenge"]["kind"], "cloudflare");
}

#[test]
fn plain_viewport_capture_keeps_capture_beyond_viewport_false() {
    let seen = Arc::new(Mutex::new(None));
    let capture_flag = seen.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => {
                Ok(json!({"tab":1,"mine":true,"loaded":true,"loading":false}))
            }
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                let _ = params;
                Ok(json!({"result":{"value":{}}}))
            }
            Op::Cdp(method, params) if method == "Page.captureScreenshot" => {
                *capture_flag.lock().unwrap() = params["captureBeyondViewport"].as_bool();
                Ok(json!({"data":"iVBORw0KGgo="}))
            }
            _ => Ok(json!({})),
        }
    });
    let reply = call(
        "capture",
        &json!({"session":"s","tab":1}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false, "{reply}");
    assert_eq!(*seen.lock().unwrap(), Some(false));
}

#[test]
fn a_blocking_dialog_on_open_does_not_run_the_challenge_probe() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Open { .. } => Ok(json!({"tab":10})),
            Op::Begin(_) | Op::Status | Op::End => Ok(json!({
                "tab":10,"mine":true,"loaded":true,"dialog":{"type":"alert"}
            })),
            Op::Target => Ok(json!("T10")),
            other => panic!("unexpected operation with a dialog: {other:?}"),
        }
    });
    let reply = call(
        "open",
        &json!({"session":"s","url":"https://example.test/","snapshot":false}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false);
}

#[test]
fn open_returns_early_when_main_document_is_ready_despite_slow_subresources() {
    // Subresources keep CEF loading=true, while the main document is already complete.
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Open { .. } => Ok(json!({"tab":7})),
            Op::Begin(_) | Op::End => Ok(json!({
                "tab":7, "mine":true, "loaded":true, "loading":true, "url":"https://inbox.test/"
            })),
            Op::Status => Ok(json!({"loaded":true,"loading":true,"url":"https://inbox.test/"})),
            Op::Target => Ok(json!("T7")),
            Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap_or("");
                assert_eq!(params["awaitPromise"], json!(false));
                let val = if expr.contains("document.readyState") {
                    json!({"state":"complete","url":"https://inbox.test/","title":"Inbox","chars":42})
                } else {
                    json!({"view":"Inbox","next":null})
                };
                Ok(json!({"result":{"value":val}}))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let reply = call(
        "open",
        &json!({"session":"s","url":"https://inbox.test/","timeout":500,"snapshot":false}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false, "{reply}");
}

#[test]
fn go_waits_for_new_loader_before_returning_during_subresource_load() {
    let calls = Arc::new(Mutex::new(0usize));
    let count = calls.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(_) | Op::End => Ok(json!({
                "tab":7, "mine":true, "loaded":true, "loading":true, "url":"https://inbox.test/2"
            })),
            // The first status can arrive before CEF reports the new load.
            Op::Status => Ok(
                json!({"loaded":true,"loading":*count.lock().unwrap() > 1,"url":"https://inbox.test/2"}),
            ),
            Op::Cdp(method, _) if method == "Page.getFrameTree" => {
                let mut n = count.lock().unwrap();
                *n += 1;
                // First call captures old loaderId; second is still old; third commits new loaderId.
                let loader = if *n <= 2 { "old" } else { "new" };
                Ok(json!({"frameTree":{"frame":{"loaderId":loader}}}))
            }
            Op::Cdp(method, _) if method == "Page.navigate" => Ok(json!({"loaderId":"new"})),
            Op::Cdp(method, _) if method == "Runtime.evaluate" => {
                assert!(
                    *count.lock().unwrap() >= 3,
                    "evaluated before navigation committed"
                );
                let val = json!({
                    "state":"complete", "url":"https://inbox.test/2", "title":"Thread", "chars":18
                });
                Ok(json!({"result":{"value":val}}))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let reply = call(
        "go",
        &json!({"session":"s","tab":7,"url":"https://inbox.test/2","timeout":2000,"snapshot":false}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    assert_eq!(reply["isError"], false, "{reply}");
    assert_eq!(*calls.lock().unwrap(), 3);
}

#[test]
fn internal_background_renderer_metadata_is_stripped_before_replying() {
    let dispatch: Dispatcher = Arc::new(|c| {
        let Call::Agent(cmd) = c else { panic!() };
        match cmd.op {
            Op::Begin(_) => Ok(json!({
                "tab":1,
                "mine":true,
                "loaded":true,
                "background_renderer_client":999_999,
                "background_renderer_op":777_777
            })),
            Op::End => Err("tab closed mid-call".into()),
            Op::Cdp(..) => Ok(json!({"result":{"value":{"text":"hi","next":null}}})),
            other => panic!("unexpected {other:?}"),
        }
    });
    let reply = call(
        "read",
        &json!({"session":"s","tab":1,"verbose":true}),
        &Value::Null,
        &dispatch,
    )
    .unwrap();
    let text = reply.to_string();
    assert!(!text.contains("background_renderer_client"));
    assert!(!text.contains("background_renderer_op"));
    assert!(!text.contains("999999"));
    assert!(!text.contains("777777"));
}
