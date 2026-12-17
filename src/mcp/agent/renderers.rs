use super::{Job, Op, ResultValue};
use crate::memory::{cpu_count, RendererSample};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

impl Job<'_> {
    pub(super) fn tabs(&self, args: &Value) -> ResultValue {
        let seconds = args["cpu_seconds"].as_u64();
        let details = args["details"] == true || seconds.is_some();
        let list = || {
            self.send(Op::Tabs {
                mine: args["mine"] == true,
                details,
            })
        };
        if !details {
            return list();
        }

        // Bracket the process measurements with browser-side frame snapshots.
        // Neither the OS queries nor the wait run on the UI thread.
        let mut initial = HashMap::new();
        let before = if let Some(seconds) = seconds {
            let listing = list()?;
            for row in listing["tabs"].as_array().into_iter().flatten() {
                if let (Some(tab), Some(client)) =
                    (row["tab"].as_u64(), client_id(&row["renderer_client"]))
                {
                    initial.insert(tab, (client, row["renderer_shared_with_tabs"].as_u64()));
                }
            }
            let sample = RendererSample::take();
            std::thread::sleep(Duration::from_secs(seconds));
            Some(sample)
        } else {
            None
        };
        let now = RendererSample::take();
        let mut listing = list()?;
        listing["renderer_scope"] = json!("Agent tabs only. Main frame process only. Sharing includes frames across all windows. Counts appear only when all tabs sharing the process are listed agent tabs. Separate iframe renderers, workers and GPU are excluded.");
        listing["resume_scope"] = json!("Last confirmed Tachyon resume from suspension for agent tabs. Internal Chromium activity such as timers or media cannot be attributed.");
        let cpus = before.as_ref().map(|sample| {
            listing["cpu_sample_ms"] = json!(now.taken.duration_since(sample.taken).as_millis());
            listing["cpu_scope"] = json!("Percent of total machine CPU per renderer. Count each PID once. A shared process cannot be split by tab. Sharing is checked at the sample endpoints only.");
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
            row["renderer_pid"] = Value::Null;
            if before.is_some() {
                row["renderer_cpu_percent"] = Value::Null;
            }
            let Some(client) = client_id(&client) else {
                row["renderer_note"] = if row["loaded"] == true {
                    json!("Main frame renderer unknown")
                } else {
                    json!("No loaded page")
                };
                continue;
            };
            let Some(cpu) = now.process(client) else {
                row["renderer_note"] = json!("No unique renderer process match");
                continue;
            };
            row["renderer_pid"] = json!(cpu.pid);
            let shared = row["renderer_shared_with_tabs"].as_u64();
            if row["renderer_shared"] == true {
                row["renderer_note"] = match shared {
                    Some(1) => json!("Shared with 1 other tab"),
                    Some(n) => json!(format!("Shared with {n} other tabs")),
                    None => json!("Shared renderer. Process total only."),
                };
            }
            if let (Some(before), Some(cpus)) = (&before, cpus) {
                let prior = row["tab"].as_u64().and_then(|id| initial.get(&id));
                if prior.is_none_or(|(id, _)| *id != client) {
                    row["cpu_note"] = json!("Tab or main renderer changed during the sample");
                    continue;
                }
                if let Some(percent) = now.percent(before, client, cpus) {
                    row["renderer_cpu_percent"] = json!((percent * 1000.0).round() / 1000.0);
                    if prior.and_then(|(_, count)| *count) != shared {
                        row["cpu_note"] =
                            json!("Sharing changed during the sample. Process total only.");
                    }
                } else {
                    row["cpu_note"] = json!("No comparable process counters at both endpoints");
                }
            }
        }
        Ok(listing)
    }
}

fn client_id(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}
