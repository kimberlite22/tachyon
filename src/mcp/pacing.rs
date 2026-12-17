//! A single HTTP request can run many operations (perform). Keep a single wait
//! budget and replace the entire reply on a block, including earlier snapshots,
//! errors and structured values that could contain a challenge URL or token.
use super::*;
use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Report {
    pub waited: Duration,
    pub stop: Option<Value>,
    reservation: Option<(u64, Instant)>,
}

// Each connection runs synchronously on its own request thread. No shared lock
// or per-client state. The browser-wide host table lives on the UI thread.
thread_local! {
    static REPORT: Cell<Report> = const { Cell::new(Report { waited: Duration::ZERO, stop: None, reservation: None }) };
}

pub fn take() -> Report {
    REPORT.take()
}

pub fn reserved(id: u64, started: Instant) {
    let mut report = take();
    report.reservation = Some((id, started));
    REPORT.set(report);
}

pub fn waited() -> Duration {
    let report = take();
    let duration = report.waited;
    REPORT.set(report);
    duration
}

pub fn record(duration: Duration, stop: Option<Value>) {
    let mut report = take();
    report.waited += duration;
    if report.stop.is_none() {
        report.stop = stop;
    }
    REPORT.set(report);
}

impl Report {
    pub(super) fn annotate(&self, value: &mut Value) {
        if !self.waited.is_zero() && value.is_object() {
            value["waited_ms"] = json!(self.waited.as_millis());
        }
    }

    pub(super) fn finish(mut self, mut reply: Value, raw: bool) -> Value {
        // Only the request that dispatched this load can cancel it. A
        // different session exhausting its wait budget must not free it.
        if reply["isError"] == true || self.stop.is_some() {
            if let Some((id, started)) = self.reservation {
                let _ = slint::invoke_from_event_loop(move || {
                    crate::app::post(crate::app::Event::Engine(
                        id,
                        crate::webview::EngineEvent::AgentChecked(started, None),
                    ));
                });
            }
        }
        if let Some(mut status) = self.stop.take() {
            status["waited_ms"] = json!(self.waited.as_millis());
            return json!({"isError":true,"structuredContent":status,
                "content":[{"type":"text","text":status.to_string()}]});
        }
        if !self.waited.is_zero() {
            if let Some(meta) = reply
                .get_mut("structuredContent")
                .and_then(|v| v.get_mut("metadata"))
            {
                self.annotate(meta);
            }
            // Legacy text, HTML and screenshots don't have a metadata block.
            let blocks = reply["content"].as_array_mut().expect("MCP tool content");
            let info = &blocks[0]["text"];
            if let Some(mut obj) = info
                .as_str()
                .filter(|_| !raw)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .filter(Value::is_object)
            {
                self.annotate(&mut obj);
                blocks[0]["text"] = json!(obj.to_string());
            } else {
                blocks.push(json!({"type":"text","text":json!({"waited_ms":self.waited.as_millis()}).to_string()}));
            }
        }
        reply
    }
}
