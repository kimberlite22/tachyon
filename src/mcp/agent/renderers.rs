use super::{Job, Op, ResultValue};
use crate::memory::{cpu_count, RendererSample};
use crate::webview::FrameWatch;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

impl Job<'_> {
    pub(super) fn tabs(&self, args: &Value) -> ResultValue {
        let scope = super::TabScope::parse(args)?;
        let seconds = args["cpu_seconds"].as_u64();
        let details = args["details"] == true || seconds.is_some();
        let list = || self.send(Op::Tabs { scope, details });
        if !details {
            return list();
        }

        // Bracket the process measurements with browser-side frame snapshots.
        // Neither the OS queries nor the wait run on the UI thread.
        let mut initial = HashMap::new();
        let mut participants = Value::Null;
        let before = if let Some(seconds) = seconds {
            let mut listing = list()?;
            participants = take_participants(&mut listing);
            for row in listing["tabs"].as_array().into_iter().flatten() {
                if let (Some(tab), Some(client)) =
                    (row["tab"].as_u64(), client_id(&row["renderer_client"]))
                {
                    initial.insert(tab, client);
                }
            }
            let watch = FrameWatch::start(initial.values().copied());
            let sample = RendererSample::take();
            std::thread::sleep(Duration::from_secs(seconds));
            Some((sample, watch))
        } else {
            None
        };
        let now = RendererSample::take();
        let mut listing = list()?;
        let current = take_participants(&mut listing);
        listing["renderer_scope"] = json!("Main frame process of your untouched agent tabs only. Sharing includes frames across all windows. A hidden participant withholds PID, CPU and counts. Separate iframe renderers, workers and GPU are excluded.");
        listing["resume_scope"] = json!("Last confirmed Tachyon resume from suspension for your untouched agent tabs. Internal Chromium activity such as timers or media cannot be attributed.");
        let cpus = before.as_ref().map(|(sample, _)| {
            listing["cpu_sample_ms"] = json!(now.taken.duration_since(sample.taken).as_millis());
            listing["cpu_scope"] = json!("Percent of total machine CPU per renderer. Count each PID once. A shared process cannot be split by tab. Changes in frames or ownership invalidate the sample.");
            cpu_count()
        });

        for row in listing["tabs"].as_array_mut().into_iter().flatten() {
            // Absent means the browser withheld diagnostics. Explicit null
            // means an eligible agent tab has no known main renderer.
            let Some(client) = row
                .as_object_mut()
                .and_then(|r| r.remove("renderer_client"))
            else {
                continue;
            };
            let Some(client) = client_id(&client) else {
                row["renderer_pid"] = Value::Null;
                row["renderer_note"] = if row["loaded"] == true {
                    json!("Main frame renderer unknown")
                } else {
                    json!("No loaded page")
                };
                continue;
            };
            if let Some((_, watch)) = &before {
                let key = client.to_string();
                if row["tab"].as_u64().and_then(|id| initial.get(&id)) != Some(&client)
                    || !watch.unchanged(client)
                    || !same_participants(&participants, &current, &key)
                {
                    row["cpu_note"] = json!("Renderer or participants changed during the sample");
                    continue;
                }
                row["renderer_cpu_percent"] = Value::Null;
            }
            let Some(cpu) = now.process(client) else {
                row["renderer_pid"] = Value::Null;
                row["renderer_note"] = json!("No unique renderer process match");
                continue;
            };
            row["renderer_pid"] = json!(cpu.pid);
            if let Some(n) = row["renderer_shared_with_tabs"].as_u64().filter(|&n| n > 0) {
                row["renderer_note"] = match n {
                    1 => json!("Shared with 1 other tab"),
                    n => json!(format!("Shared with {n} other tabs")),
                };
            }
            if let (Some((before, _)), Some(cpus)) = (&before, cpus) {
                if let Some(percent) = now.percent(before, client, cpus) {
                    row["renderer_cpu_percent"] = json!((percent * 1000.0).round() / 1000.0);
                } else {
                    row["cpu_note"] = json!("No comparable process counters at both endpoints");
                }
            }
        }
        listing["session_summary"] = summarize_session(&listing["tabs"], before.is_some());
        Ok(listing)
    }
}

/// Session-level tab counts and deduplicated renderer CPU total across this session's own tabs.
fn summarize_session(tabs: &Value, sampled_cpu: bool) -> Value {
    let mut own_tabs = 0u64;
    let mut loaded_tabs = 0u64;
    let mut idle_cleanable_tabs = 0u64;
    let mut seen_pids: HashMap<u64, f64> = HashMap::new();
    let mut incomplete_tabs = 0u64;
    for row in tabs.as_array().into_iter().flatten() {
        if row["mine"] != true {
            continue;
        }
        own_tabs += 1;
        let loaded = row["loaded"] == true;
        if loaded {
            loaded_tabs += 1;
        }
        if row.get("kept_reason").is_some_and(Value::is_null) {
            idle_cleanable_tabs += 1;
        }
        if sampled_cpu && loaded {
            match (
                row["renderer_pid"].as_u64(),
                row["renderer_cpu_percent"].as_f64(),
            ) {
                (Some(pid), Some(pct)) => {
                    seen_pids.entry(pid).or_insert(pct);
                }
                _ => incomplete_tabs += 1,
            }
        }
    }
    let mut summary = json!({
        "own_tabs": own_tabs,
        "loaded_tabs": loaded_tabs,
        "idle_cleanable_tabs": idle_cleanable_tabs,
    });
    if sampled_cpu {
        let total: f64 = seen_pids.values().sum();
        summary["session_cpu_percent"] = json!((total * 1000.0).round() / 1000.0);
        summary["measured_renderers"] = json!(seen_pids.len());
        summary["incomplete_tabs"] = json!(incomplete_tabs);
    }
    summary
}

fn take_participants(listing: &mut Value) -> Value {
    listing
        .as_object_mut()
        .and_then(|m| m.remove("renderer_participants"))
        .unwrap_or_default()
}

fn same_participants(before: &Value, after: &Value, client: &str) -> bool {
    before[client].is_object() && before[client] == after[client]
}

fn client_id(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_counts_do_not_imply_equal_participants() {
        let before = json!({"7":{"1":"a","2":"b"}});
        assert!(same_participants(
            &before,
            &json!({"7":{"2":"b","1":"a"}}),
            "7"
        ));
        for changed in [
            json!({"7":{"1":"a","3":"b"}}),
            json!({"7":{"1":"a","2":"c"}}),
            json!({}),
        ] {
            assert!(!same_participants(&before, &changed, "7"));
        }
        assert!(!same_participants(&before, &before, "8"));
    }

    #[test]
    fn session_summary_counts_shared_renderer_pid_once_and_marks_incomplete_tabs() {
        let rows = json!([
            {"tab":1,"mine":true,"loaded":true,"kept_reason":null,"renderer_pid":100,"renderer_cpu_percent":1.5},
            {"tab":2,"mine":true,"loaded":true,"kept_reason":"review","renderer_pid":100,"renderer_cpu_percent":1.5},
            {"tab":3,"mine":true,"loaded":true,"kept_reason":null,"renderer_pid":200,"renderer_cpu_percent":2.25},
            {"tab":4,"mine":true,"loaded":true,"kept_reason":null,"shared_with_hidden":true},
            {"tab":5,"mine":false,"loaded":true,"renderer_pid":300,"renderer_cpu_percent":9.0}
        ]);
        let summary = summarize_session(&rows, true);
        assert_eq!(summary["own_tabs"], 4);
        assert_eq!(summary["loaded_tabs"], 4);
        assert_eq!(summary["idle_cleanable_tabs"], 3);
        assert_eq!(summary["session_cpu_percent"], 3.75);
        assert_eq!(summary["measured_renderers"], 2);
        assert_eq!(summary["incomplete_tabs"], 1);
    }
}
