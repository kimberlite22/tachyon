//! A first visit without cookies or sign-in, in the new private tab of a check.
use super::{json, string, Job, Op, ResultValue, Value, STOPPED};

/// The address without its query or fragment.
pub(super) fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or_default()
}

/// Main-frame page loads in order, from the first request. Later hops carry the
/// HTTP status that led to them or come from the previous page, and the reason
/// where the address shows it. Addresses were stored without their queries.
pub(super) fn redirects(events: &Value, frame: &str) -> Vec<Value> {
    let mut hops: Vec<Value> = Vec::new();
    for event in events.as_array().into_iter().flatten() {
        let detail = &event["detail"];
        if event["event"] != "Network.requestWillBeSent"
            || detail["document"] != true
            || detail["frame"] != frame
        {
            continue;
        }
        let Some(url) = detail["url"].as_str() else {
            continue;
        };
        let mut hop = json!({ "url": url });
        if let Some(previous) = hops.last().and_then(|h| h["url"].as_str()) {
            match detail["redirect"].as_u64() {
                Some(status) => hop["status"] = json!(status),
                None => hop["via"] = json!("page"),
            }
            if let Some(reason) = detail["reason"].as_str().or_else(|| moved(previous, url)) {
                hop["reason"] = json!(reason);
            }
        }
        hops.push(hop);
    }
    hops
}

/// A reason seen only by comparing two addresses.
fn moved(from: &str, to: &str) -> Option<&'static str> {
    fn parts(url: &str) -> Option<(&str, String)> {
        let (scheme, rest) = url.split_once("://")?;
        let host = rest.split('/').next()?;
        let host = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        Some((scheme, host.to_ascii_lowercase()))
    }
    fn bare(host: &str) -> &str {
        host.strip_prefix("www.").unwrap_or(host)
    }
    let ((from_scheme, a), (to_scheme, b)) = (parts(from)?, parts(to)?);
    if a == b {
        return (from_scheme == "http" && to_scheme == "https").then_some("https");
    }
    let (a, b) = (bare(&a), bare(&b));
    if a == b {
        return Some("www");
    }
    // The same site name under another country domain, e.g. example.com to example.de.
    let numeric = a
        .rsplit('.')
        .next()
        .is_some_and(|label| label.bytes().all(|b| b.is_ascii_digit()));
    let ((name_a, rest_a), (name_b, rest_b)) = (a.split_once('.')?, b.split_once('.')?);
    (!numeric && name_a == name_b && rest_a != rest_b).then_some("region")
}

impl Job<'_> {
    /// Loads the URL in this check's new private tab as a first-time visitor. Every
    /// page load is recorded from the first request, then the settled page is read once.
    pub(super) fn visit(&self, args: &Value) -> ResultValue {
        let url = string(args, "url")?;
        self.ready(args)?;
        // Cookies the first request would carry. A new private profile has none.
        let cookies = self.cdp("Network.getCookies", json!({"urls":[url]}))?["cookies"]
            .as_array()
            .map_or(0, Vec::len);
        let tree = self.cdp("Page.getFrameTree", json!({}))?;
        let frame = &tree["frameTree"]["frame"];
        let main = frame["id"].as_str().unwrap_or_default();
        self.send(Op::Events(Some(true), true))?;
        let navigated = self.cdp("Network.enable", json!({})).and_then(|_| {
            // Checked as it is sent: the user may have stopped the job meanwhile.
            match self.send(Op::VisitorNavigate(url.into())) {
                Err(e) if e == STOPPED => Err(
                    "The user stopped the visitor tab before it loaded, so it was left as it is"
                        .into(),
                ),
                reply => reply,
            }
        });
        let settled = navigated.clone().and_then(|navigation| {
            if let Some(error) = navigation["errorText"].as_str() {
                return Err(error.to_owned());
            }
            let mut ready = args.get("ready").cloned().unwrap_or_else(|| json!({}));
            if let Some(sections) = args.get("sections") {
                ready["count"] = sections.clone();
            }
            if ready.get("stable_ms").is_none() {
                ready["stable_ms"] = json!(1000);
            }
            let previous = frame["loaderId"]
                .as_str()
                .filter(|_| navigation["loaderId"].is_string());
            self.wait_for_view(&json!({"ready":ready,"timeout":args["timeout"]}), previous)
        });
        // Always stop recording, also after a refused or failed load.
        let events = self.send(Op::Events(Some(false), false));
        let _ = self.cdp("Network.disable", json!({}));
        navigated?;
        let mut visitor = json!({"redirects": redirects(&events?["events"], main)});
        match &settled {
            Ok(_) => visitor["settled"] = json!(true),
            Err(e) => {
                visitor["settled"] = json!(false);
                visitor["not_settled"] = json!(e);
            }
        }
        let read = if settled.as_ref().is_err_and(|e| e.contains("dialog")) {
            Err("A dialog is blocking the page".to_owned())
        } else {
            self.visited_page(args)
        };
        let (mut page, marks) = read.unwrap_or_else(|e| {
            visitor["page_error"] = json!(e);
            (json!({}), Value::Null)
        });
        let signed_in = marks["account"] == "signed_in_marker";
        visitor["signed_out"] = json!(cookies == 0 && !signed_in);
        visitor["signed_out_basis"] = json!(if cookies > 0 {
            format!("The private profile already had {cookies} cookies for this address")
        } else if signed_in {
            "A signed-in marker is visible".into()
        } else if marks["account"] == "signed_out_marker" {
            "No cookies before the first request, and a signed-out marker is visible".into()
        } else {
            "No cookies before the first request".to_owned()
        });
        if args.get("signed_in").is_some() || args.get("signed_out").is_some() {
            visitor["account"] = marks["account"].clone();
        }
        for key in ["sections", "consent"] {
            if args.get(key).is_some() && !marks[key].is_null() {
                visitor[key] = marks[key].clone();
            }
        }
        if let Some(address) = page["url"].as_str() {
            page["url"] = json!(without_query(address));
        }
        page["visitor"] = visitor;
        Ok(page)
    }

    /// The final document, its requested element and the requested markers.
    fn visited_page(&self, args: &Value) -> Result<(Value, Value), String> {
        let page = self.checked_page(args)?;
        let markers = json!({"signed_in":args["signed_in"],"signed_out":args["signed_out"],
            "sections":args["sections"],"consent":args["consent"]});
        let expression = format!("({})({markers})", include_str!("page-status.js"));
        Ok((page, self.eval(&expression)?))
    }
}
