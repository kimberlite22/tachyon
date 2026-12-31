use serde_json::{json, Value};

struct Tool {
    name: &'static str,
    desc: &'static str,
    fields: &'static str,
}

// A trailing ? denotes an optional argument. The same catalog drives validation,
// tool discovery and the list of supported actions in a batch.
const TOOLS:&[Tool]=&[
    Tool{name:"guardrails",desc:"List limits, reasons, defaults and current settings. Use off or on with IDs to change this session until restart.",fields:"off? on? reason?"},
    Tool{name:"canvas",desc:"Show or update a visual draft on a chosen display. A title alone opens a sketch. Reuse its tab for edits, feedback and selections. Current state and events are returned separately.",fields:"tab? title? html? patch? marks? label? activate? display? recent? restore? crop? preview? choose? after? wait_ms?"},
    Tool{name:"tabs",desc:"List tabs and stable IDs without waking them. Set mine=true for this session or details=true for window position, review labels, unsaved input and restart status. Sites in agent tabs never notify the user: what they showed or asked for is in notifications.",fields:"scope? mine? details? cpu_seconds?"},
    Tool{name:"review_tab",desc:"Keep your tab out of cleanup with keep=true. Release it with keep=false. This does not save edits, prevent manual closure or survive every restart.",fields:"tab keep label?"},
    Tool{name:"open",desc:"Open a tab in the user's signed-in browser profile. Return its ID, status and snapshot.",fields:"url label? activate? private? muted? wait? timeout? snapshot? ready? unblock? always_allow?"},
    Tool{name:"label",desc:"Set your tab group's label, up to 32 characters. An empty label clears it.",fields:"label"},
    Tool{name:"request_approval",desc:"Ask the user to approve an action.",fields:"reason timeout_seconds?"},
    Tool{name:"browser_status",desc:"Show the running version, commit, uptime, known update and restart blockers. Set request_restart=true to offer the user a restart. This does not check for updates or restart the browser.",fields:"request_restart?"},
    Tool{name:"plugins",desc:"List plugins, commands, errors and the plugin folder by default. Enable or disable a plugin persistently. Reload one by ID or all if omitted. Run sends a command for the specified or foreground tab and returns without waiting for completion.",fields:"action? plugin? command? tab?"},
    Tool{name:"autofill",desc:"List, read, fill, save or delete Tachyon autofill passwords, payment methods and addresses. Agent-tier entries work immediately; Protected-tier entries ask the user via Tachyon's approval notice unless autofill_protected is switched off in guardrails.",fields:"action? kind? id? tab? site? query? tier? timeout_seconds? wait_ms? username? password? note? label? holder? number? exp_month? exp_year? cvc? billing_zip? full_name? email? phone? organization? street? street2? city? state? postal_code? country?"},
    Tool{name:"cleanup",desc:"Close this session's idle tabs. Report which tabs stayed open and why.",fields:"keep_canvas? keep_review? keep_user_modified? idle_seconds? preview?"},
    Tool{name:"downloads",desc:"List this session's downloads, download a URL, set a tab's save path, wait or cancel.",fields:"tab? url? save_to? save_dir? overwrite? wait? wait_for? cancel? timeout?"},
    Tool{name:"go",desc:"Navigate an existing tab to an absolute URL. A snapshot follows by default.",fields:"tab url timeout? snapshot? ready? unblock? always_allow?"},
    Tool{name:"read",desc:"Read page or element text. Continue with the same arguments plus continue_with. A changed HTML revision returns a restart position. PDF scan size is adjustable.",fields:"tab selector? element? within? scan_limit? revision? offset? limit? find? max_matches? context? structured? view? collapsed? mask? report? ready? timeout? page? end_page?"},
    Tool{name:"snapshot",desc:"List visible text and controls with stable IDs. When controls share a label, context_rows maps each ID to its unique nearby text row index (or null). Set changes=true for differences since the last snapshot of the same scope; full_view_reason explains when a full view is returned instead. Use within to inspect marked open components and same-origin frames.",fields:"tab selector? element? within? changes? offset? limit? mask? account_rows?"},
    Tool{name:"page_status",desc:"Check visible sign-in, confirmation and blocker indicators without returning page text, names or URLs. Missing or conflicting account indicators return unknown.",fields:"tab signed_in? signed_out? sections? current_handle? expected_handle? confirmation? consent? verification? checkbox_label? ready? timeout?"},
    Tool{name:"check",desc:"Check a URL in a new tab or inspect an existing tab. Return the final URL, title, available HTTP status and optional first match. Existing tabs stay open.",fields:"url? tab? selector? ready? keep? private? muted? label? timeout? visitor? sections? signed_in? signed_out? consent? unblock? always_allow?"},
    Tool{name:"capture",desc:"Capture a tab, element, region or PDF page as a PNG.",fields:"tab selector? element? region? padding? stable_ms? timeout? hide_popups? hide? allow_blocked? page?"},
    Tool{name:"images",desc:"Load images by selector or snapshot ID. Report which loaded and why others are missing.",fields:"tab selector? elements? limit? scroll? timeout?"},
    Tool{name:"image",desc:"Inspect one public image URL in a temporary private tab. Return its type, dimensions, HTTP status and capture, then close the tab.",fields:"url max_size? timeout?"},
    Tool{name:"click",desc:"Click once by element ID, CSS selector or viewport coordinates. Optionally wait for the result with ready.",fields:"tab selector? element? x? y? snapshot? ready? timeout?"},
    Tool{name:"hover",desc:"Hover an element or viewport position.",fields:"tab selector? element? x? y? snapshot?"},
    Tool{name:"drag",desc:"Drag between two element IDs, CSS selectors or viewport points in an agent tab opened by this session.",fields:"tab from to steps? snapshot?"},
    Tool{name:"chart",desc:"Read an SVG chart's axes, series and data points. Distinguishes exact and estimated values.",fields:"tab selector? element? plot? x_ticks? y_ticks? points? report? ready? timeout?"},
    Tool{name:"chart_hover",desc:"Sample chart tooltips at specified positions on SVG or canvas charts.",fields:"tab selector? element? plot? x_ticks? count? positions? x_values? y? tooltip? tooltip_x? report? ready? timeout?"},
    Tool{name:"fill",desc:"Replace an editable field's contents. A hidden field can switch to one unambiguous match. Otherwise, report up to 8 candidates without typing. Set verify=true to check the edit.",fields:"tab selector? element? text snapshot? ready? timeout? verify?"},
    Tool{name:"type_text",desc:"Insert text at the caret, optionally focusing an element first.",fields:"tab selector? element? text snapshot?"},
    Tool{name:"press",desc:"Press a key.",fields:"tab key? keys? hold_ms? repeat? interval_ms? snapshot?"},
    Tool{name:"select",desc:"Choose an option by its HTML value.",fields:"tab selector? element? value snapshot?"},
    Tool{name:"scroll",desc:"Scroll a page or element by pixels.",fields:"tab selector? element? x? y? snapshot?"},
    Tool{name:"wait",desc:"Wait for all supplied conditions. With no conditions, wait for page load.",fields:"tab text? selector? url? timeout? ready?"},
    Tool{name:"mute",desc:"Mute or unmute the tab for the user without changing player volume.",fields:"tab muted"},
    Tool{name:"listen",desc:"Capture playing audio as WAV. A selector limits capture to one player.",fields:"tab seconds? selector?"},
    Tool{name:"watch",desc:"Capture timestamped frames during playback. Set audio=false for frames only.",fields:"tab seconds? frames? audio? selector? expected_url?"},
    Tool{name:"media",desc:"Inspect playback, captions, player bounds, media ID, codecs and errors. Optionally play, pause, seek in seconds, set speed or select a caption track by index.",fields:"tab selector? element? playing? seek? rate? track?"},
    Tool{name:"video_frames",desc:"Capture up to 8 timestamped JPEGs from a finite video. Each frame gets 4 seconds by default, up to 8. Restore the original time paused by default. With allow_playback, leave previously playing video running. Retry missing frames with resume.",fields:"tab selector? times? resume? video_id? frame_width? frame_timeout_ms? allow_playback?"},
    Tool{name:"park",desc:"Pause playback in the tab. Record the URL, media time and YouTube ID in list_pages. Set blank=true to unload it. Resume with go, then set seek on media.",fields:"tab blank?"},
    Tool{name:"evaluate",desc:"Run JavaScript in the tab and await the result. structuredContent separates the type, metadata and result, including null.",fields:"tab script"},
    Tool{name:"diagnostics",desc:"Set enabled=true to collect up to 150 events or false to stop. Omit enabled to read 30 rows by default, up to 150. Set summary=true to group requests by host and outcome.",fields:"tab enabled? clear? summary? host? limit? offset?"},
    Tool{name:"dialog",desc:"Accept or dismiss a JavaScript dialog. Optionally enter text for a prompt.",fields:"tab accept text?"},
    Tool{name:"devtools",desc:"Call a Chromium DevTools Protocol method on this tab. Target.* and Browser.* can affect other tabs and require devtools_scope to be off.",fields:"tab method params?"},
    Tool{name:"perform",desc:"Run up to 40 actions in order on one tab. Each step takes action and its arguments, without tab. Stops at the first failure and reports completed steps.",fields:"tab actions snapshot?"},
];

pub fn known(name: &str) -> bool {
    TOOLS.iter().any(|t| t.name == name)
}
pub fn batchable(name: &str) -> bool {
    // A canvas request owns its whole tab lifecycle, including opening a new tab.
    name != "canvas"
        && known(name)
        && !matches!(
            name,
            "open"
                | "check"
                | "browser_status"
                | "request_approval"
                | "guardrails"
                | "cleanup"
                | "label"
                | "tabs"
                | "review_tab"
                | "page_status"
                | "chart"
                | "chart_hover"
                | "perform"
                | "downloads"
                | "images"
                | "image"
                | "listen"
                | "watch"
                | "video_frames"
                | "park"
                | "plugins"
                | "autofill"
        )
}

fn kind(field: &str) -> &'static str {
    match field {
        "scan_limit" | "idle_seconds" | "page" | "end_page" | "hold_ms" | "repeat"
        | "interval_ms" | "exp_month" | "exp_year" => "integer",
        "max_matches" | "timeout_seconds" | "seconds" | "frames" | "tab" | "wait_for"
        | "cancel" | "timeout" | "offset" | "limit" | "track" | "after" | "wait_ms" | "context"
        | "padding" | "stable_ms" | "frame_width" | "frame_timeout_ms" | "count" | "max_size"
        | "cpu_seconds" | "steps" => "integer",
        "x" | "y" | "seek" | "rate" => "number",
        "keep_canvas" | "keep_review" | "keep_user_modified" | "recent" | "crop" | "audio"
        | "activate" | "muted" | "wait" | "snapshot" | "private" | "changes" | "playing"
        | "accept" | "enabled" | "clear" | "structured" | "mine" | "details" | "keep"
        | "collapsed" | "mask" | "summary" | "hide_popups" | "verify" | "allow_blocked"
        | "scroll" | "request_restart" | "visitor" | "blank" | "unblock" | "always_allow"
        | "overwrite" | "allow_playback" => "boolean",
        "resume" | "params" | "region" | "patch" | "ready" | "report" | "preview" | "from"
        | "to" => "object",
        "keys" | "marks" | "actions" | "times" | "positions" | "x_values" | "elements" | "off"
        | "on" => "array",
        _ => "string",
    }
}

fn describe(tool: &Tool) -> Value {
    let mut properties = json!({});
    if reports_status(tool) {
        properties["verbose"] = json!({"type":"boolean","description":"Include full tab metadata even when unchanged."});
    }
    let mut required = Vec::new();
    for field in tool.fields.split_whitespace() {
        let key = field.trim_end_matches('?');
        if key == field {
            required.push(key);
        }
        properties[key] = match key {
            "cpu_seconds" => {
                json!({"type":"integer","minimum":2,"maximum":10,"description":"Include details and sample main renderer CPU as a percentage of the whole machine for 2 to 10 seconds. Only stable groups of your untouched agent tabs show process totals. A hidden participant withholds PID, CPU and count."})
            }
            "plot" => {
                json!({"type":"string","description":"CSS selector for one plot inside the selected panel, e.g. svg, an SVG group or canvas. Defaults to its single chart. Hover positions use this element's bounds."})
            }
            "x_ticks" | "y_ticks" => {
                json!({"type":"string","description":"CSS selector for SVG tick text inside the chart. Defaults to common axis classes and data-axis groups."})
            }
            "points" => {
                json!({"type":"string","description":"CSS selector for plotted circles, polylines or straight line paths inside the plot."})
            }
            "count" => {
                json!({"type":"integer","minimum":1,"maximum":32,"description":"Evenly spaced samples from left to right. One samples the center."})
            }
            "positions" => {
                json!({"type":"array","minItems":1,"maxItems":32,"items":{"type":"number","minimum":0,"maximum":1},"description":"Fractions of plot width from the left."})
            }
            "x_values" => {
                json!({"type":"array","minItems":1,"maxItems":32,"items":{"type":["number","string"]},"description":"SVG only. Exact tick labels or numbers in linear x-axis units (seconds for m:ss or h:mm:ss)."})
            }
            "y" if tool.name == "chart_hover" => {
                json!({"type":"number","minimum":0,"maximum":1,"default":0.5,"description":"Fraction of plot height from the top."})
            }
            "tooltip" => {
                json!({"type":"string","description":"Document CSS selector for a tooltip that appears on hover. Defaults to [role=tooltip] or .tooltip."})
            }
            "tooltip_x" => {
                json!({"type":"string","description":"CSS selector inside the tooltip for the actual x label. Otherwise use data-x or a leading timestamp matching the SVG x axis."})
            }
            "summary" => {
                json!({"type":"boolean","description":"Group requests by host and outcome. Pending means no response or failure in the retained events. Includes document protocol and verified-format Test stage headers."})
            }
            "host" => {
                json!({"type":"string","description":"Exact request host. Leaves out console messages and other domains."})
            }
            "hide_popups" => {
                json!({"type":"boolean","description":"Make open suggestion lists, autocomplete dropdowns, menus, tooltips and popovers transparent for this capture only. Focus, field values and layout stay unchanged."})
            }
            "hide" => {
                json!({"type":"string","description":"CSS selector of more elements to make transparent for this capture only, such as a layer named in an earlier result. Nothing is clicked or dismissed."})
            }
            "unblock" => {
                json!({"type":"boolean","default":false,"description":"Open the site even though Tachyon's ad blocker blocks it, once and only in this tab, until the tab leaves the site. Logged. Without it a blocked site fails with the blocking list and host. Status blocked lists hosts the page could not load from, with counts; those stay blocked."})
            }
            "always_allow" => {
                json!({"type":"boolean","default":false,"description":"Let the site through Tachyon's ad blocker everywhere from now on, as the user's Always allow does: adds @@<site> to blocklist.txt. Logged with your name. The site's switch in the page info menu, or removing the line, blocks it again."})
            }
            "allow_blocked" => {
                json!({"type":"boolean","description":"Capture an element even when the page failed to load or a layer covers it. The result still names the problem."})
            }
            "selector" if tool.name == "images" => {
                json!({"type":"string","description":"CSS selector for images or for cards that contain them. A card stands for its largest image."})
            }
            "elements" => {
                json!({"type":"array","minItems":1,"maxItems":200,"items":{"type":"string"},"description":"Element IDs from snapshot, images or cards that contain them. Results use positions in this list."})
            }
            "limit" if tool.name == "images" => {
                json!({"type":"integer","minimum":1,"maximum":200,"default":60,"description":"Most images to check, in page order for a selector."})
            }
            "scroll" => {
                json!({"type":"boolean","default":true,"description":"Allow scrolling images into view. Scrolling stops on user input during the pass."})
            }
            "url" if tool.name == "image" => {
                json!({"type":"string","description":"Absolute http or https URL of the image itself."})
            }
            "max_size" => {
                json!({"type":"integer","minimum":64,"maximum":4096,"default":1600,"description":"Longest side of the returned capture in pixels. Width and height stay the original size."})
            }
            "limit" if tool.name == "diagnostics" => {
                json!({"type":"integer","minimum":1,"maximum":150,"default":30})
            }
            "offset" if tool.name == "diagnostics" => {
                json!({"type":"integer","minimum":0,"description":"Next event or summary row from the retained window. New events can shift row positions."})
            }
            "off" | "on" => {
                json!({"type":"array","items":{"type":"string","enum":super::super::guardrails::ALL.iter().map(|g|g.id).collect::<Vec<_>>()},"description":"Guardrail IDs from the list."})
            }
            "resume" => {
                json!({"type":"object","description":"The resume object returned by video_frames. Replaces times and video_id.","required":["times"],"additionalProperties":false,"properties":{"times":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"number","minimum":0}},"video_id":{"type":"string"}}})
            }
            "times" => {
                json!({"type":"array","minItems":1,"maxItems":8,"items":{"type":"number","minimum":0},"description":"Requested video timestamps in seconds, up to 8 per call."})
            }
            "blank" => {
                json!({"type":"boolean","default":false,"description":"Also replace the page with about:blank to free its memory. The recorded place stays listed."})
            }
            "video_id" => {
                json!({"type":"string","description":"Require the player and page to match this public YouTube video ID. Stops before capture on a mismatch."})
            }
            "frame_width" => {
                json!({"type":"integer","minimum":120,"maximum":640,"default":320,"description":"Pixels per image in the sheet."})
            }
            "frame_timeout_ms" => {
                json!({"type":"integer","minimum":100,"maximum":super::video::FRAME_LIMIT_MS,"default":super::video::FRAME_DEFAULT_MS,"description":"Wait for each frame on its own."})
            }
            "from" | "to" => json!({"$ref":"#/$defs/point"}),
            "steps" => {
                json!({"type":"integer","minimum":1,"description":"Number of pointer moves between endpoints."})
            }
            "expected_url" => {
                json!({"type":"string","description":"Check the full URL before and during capture. Stop on frame navigation. Omit to record the current page."})
            }
            "allow_playback" => {
                json!({"type":"boolean","default":false,"description":"Accept matching frames during playback and report actual timestamps. Resume previously playing video and restore previously paused video paused."})
            }
            "page" => {
                json!({"type":"integer","minimum":1,"description":"One-based PDF page number. Reads default to the first 10 pages."})
            }
            "scan_limit" => {
                json!({"type":"integer","minimum":1,"default":50000,"description":"PDF text to scan in UTF-16 units, independent of the reply size."})
            }
            "end_page" => {
                json!({"type":"integer","minimum":1,"description":"Last PDF page to read, inclusive. Use with page."})
            }
            "view" => {
                json!({"type":"string","enum":["article","links","tables","sections"],
                "description":"Article reads the main content. Links groups destinations by URL. Tables gives one JSON row per line with cell boundaries. Sections includes headings and section links with each paragraph."})
            }
            "collapsed" => {
                json!({"type":"boolean","description":"Include hidden rows and their labels only in the tables view. Does not expand controls."})
            }
            "report" => {
                json!({"type":"object","additionalProperties":false,
                "description":"Include visible currency markers and preceding headings on table rows. Supply CSS selectors inside the read scope for current filter chips, date, currency and region labels. Missing labels stay empty. No location inferred.",
                "properties":{
                    "filters":{"type":"string","description":"Match active filters only"},
                    "date_range":{"type":"string"},
                    "currency":{"type":"string"},
                    "region":{"type":"string"}
                }})
            }
            "mask" => {
                json!({"type":"boolean","description":"Replace email addresses and URL queries in page text. A masked snapshot also omits page title and URL. Use account_rows to hide unselected account labels."})
            }
            "account_rows" => {
                json!({"type":"string","description":"With mask=true, hide labels and links in these CSS account rows unless explicitly selected. Scope the snapshot to the account list."})
            }
            "private" => {
                json!({"type":"boolean","description":"Use a temporary in-memory profile, separate from personal cookies and browsing history."})
            }
            "signed_in" | "signed_out" => {
                json!({"type":"string","description":"CSS selector for a visible account indicator outside of dialogs. Missing or conflicting indicators return unknown."})
            }
            "tab" if tool.name == "check" => {
                json!({"type":"integer","description":"A user tab or a tab from this session. Omit url to inspect it in place."})
            }
            "url" if tool.name == "check" => {
                json!({"type":"string","description":"Open a new tab and close it after checking unless keep=true."})
            }
            "max_matches" => {
                json!({"type":"integer","minimum":1,"default":20,"description":"Excerpts per search within the text budget. Continue with next as offset."})
            }
            "selector" if tool.name == "check" => {
                json!({"type":"string","description":"Report the first match and total count. Text and eligible values each stop at 2,000 UTF-16 units."})
            }
            "keep" if tool.name == "check" => {
                json!({"type":"boolean","description":"Leave the tab open and return its tab and cdp_target instead of closing it."})
            }
            "visitor" => {
                json!({"type":"boolean","description":"Load in a fresh private profile, report redirects without URL queries and close the tab. Content waits for stable_ms 1000 unless ready sets it. Not with keep."})
            }
            "sections" if tool.name == "check" => {
                json!({"type":"string","description":"CSS selector for rendered sections. The visible count must hold still before it is reported."})
            }
            "sections" => {
                json!({"type":"string","description":"CSS selector for rendered sections to count."})
            }
            "confirmation" => {
                json!({"type":"string","description":"CSS selector for the expected visible action confirmation. No submission is performed."})
            }
            "consent" | "verification" => {
                json!({"type":"string","description":"CSS selector for a visible consent or verification prompt. No prompt is accepted or dismissed."})
            }
            "checkbox_label" => {
                json!({"type":"string","description":"Wait for a checkbox or switch with this exact visible or accessible label. Return only checked and disabled state. Ambiguous matches are not selected."})
            }
            "current_handle" => {
                json!({"type":"string","description":"CSS selector matching only the current channel handle. Requires expected_handle."})
            }
            "expected_handle" => {
                json!({"type":"string","description":"Public @handle to compare with the current_handle element. Only the match result is returned."})
            }
            "structured" => {
                json!({"type":"boolean","description":"Also return the text and positions as structuredContent.result with separate metadata."})
            }
            "ready" => readiness(),
            "find" => {
                json!({"type":"string","minLength":1,"maxLength":256,"description":"Case-insensitive literal text. Ignore zero-width spaces and soft hyphens. Each match has an offset and a verbatim excerpt starting at start."})
            }
            "verify" => {
                json!({"type":"boolean","default":false,"description":"Report whether the field kept the edit."})
            }
            "context" => {
                json!({"type":"integer","minimum":0,"maximum":500,"default":100,"description":"Characters on either side of each find match."})
            }
            "revision" => {
                json!({"type":"string","description":"Compare this read with the previous page. If the text changed, return the new starting point."})
            }
            "within" => {
                json!({"type":"string","description":"Inspect an open shadow root or same-origin frame by its snapshot ID."})
            }
            "offset" => {
                let unit = if tool.name == "snapshot" {
                    "Row index from next"
                } else {
                    "UTF-16 text position to start reading or searching"
                };
                json!({"type":"integer","minimum":0,"description":unit})
            }
            "limit" => {
                json!({"type":"integer","description":"Text budget in UTF-16 units. Snapshot pagination uses row numbers.","minimum":1,"default":12000,"maximum":50000})
            }
            "display" => {
                json!({"type":"string","description":"Open a dedicated window on left, right, primary or a named display. Omit to open in the current window or restore saved placement. Opening only."})
            }
            "html" if tool.name == "canvas" => {
                json!({"type":"string","description":"Self-contained HTML up to 2 MiB. For short status use <span data-canvas-state='mode'>phone</span>. For a layout use <div data-canvas-id='cover' data-canvas-json='{}'></div>. Read health.editors by id for the full json string (16 editors, 32 KiB total). Update data-canvas-json and dispatch canvaschange on window after editing. Keep and exported copies restore the attribute before the window canvasrestore event. Only export intended state. Open shadow roots are supported. On a plain image set data-compare to the ID of a loaded prior image. Holding shows that image until release. On a container style [data-comparing] while held. Comparison events have phase start or end and never submit a choice. Use separate data-send buttons for selections."})
            }
            "activate" if tool.name == "canvas" => {
                json!({"type":"boolean","description":"Show on creation only. False is also accepted on updates."})
            }
            "recent" => {
                json!({"type":"boolean","description":"List local canvases kept by this session. Use alone."})
            }
            "restore" => {
                json!({"type":"string","description":"A saved ID from recent. Resume with a new tab or reconnect if already open."})
            }
            "crop" => {
                json!({"type":"boolean","description":"Include a PNG of the currently selected area on a read. No full screenshot needed."})
            }
            "preview" if tool.name == "cleanup" => {
                json!({"type":"boolean","default":false,"description":"List what would close without closing any tabs."})
            }
            "keep_canvas" | "keep_review" => json!({"type":"boolean","default":true}),
            "keep_user_modified" => {
                json!({"type":"boolean","default":true,"description":"Keep tabs the user interacted with. For unsaved input or explicit Keep or Stop, use close_page with force=true on the specific tab."})
            }
            "idle_seconds" => {
                json!({"type":"integer","minimum":0,"default":0,"description":"Minimum idle time since the last action. Zero includes all idle tabs."})
            }
            "scope" => {
                json!({"type":"string","enum":["all","mine","agents","user"],"default":"all"})
            }
            "preview" => preview_schema(),
            "choose" => {
                json!({"type":"string","minLength":1,"maxLength":200,"description":"Select one radio, checkbox, switch or tab by its data-canvas-id or exact label from health.choices. Runs the page's own handlers without recording feedback. Refused while the user has paused the Canvas."})
            }
            "patch" => {
                json!({"type":"object","additionalProperties":{"type":"string"},"description":"Element ID to inner HTML. Use disjoint targets. For scripts send a full html document."})
            }
            "marks" => {
                let coord = json!({"type":"number","minimum":0,"maximum":100});
                json!({"type":"array","maxItems":64,
                "description":"Replace only your marks. One [x,y] percent point makes a pin, more make a stroke. Optional plain text label at first point. Empty list clears your marks.",
                "items":{"type":"object","additionalProperties":false,"required":["points"],"properties":{
                    "label":{"type":"string","maxLength":100},
                    "points":{"type":"array","minItems":1,"maxItems":128,
                        "items":{"type":"array","minItems":2,"maxItems":2,"items":coord}}
                }}})
            }
            "wait_ms" if tool.name == "autofill" => {
                json!({"type":"integer","minimum":50,"maximum":10000,"default":350,"description":"Milliseconds to wait for frames to reply during fill."})
            }
            "wait_ms" => {
                json!({"type":"integer","maximum":60000,"minimum":0,"description":"Wait up to this long for a new event on a read."})
            }
            "reason" if tool.name == "request_approval" => {
                json!({"type":"string","minLength":1,"maxLength":super::REASON_LIMIT,"description":"What you will do and where, as the user reads it on the notice, like \"Delete the Upload API key on create.roblox.com\"."})
            }
            "action" if tool.name == "plugins" => {
                json!({"type":"string","enum":["list","enable","disable","reload","run"],"default":"list"})
            }
            "action" if tool.name == "autofill" => {
                json!({"type":"string","enum":["list","get","fill","save","delete"],"default":"list","description":"list returns metadata only (plus never_save_sites); get returns decrypted fields; fill populates matching fields in tab and its iframes; save adds or updates an entry; delete removes an entry by id or a never-save host by site."})
            }
            "kind" if tool.name == "autofill" => {
                json!({"type":"string","enum":["all","password","card","address"],"default":"all","description":"Entry category. Required for save; defaults to password for fill when id is omitted."})
            }
            "id" if tool.name == "autofill" => {
                json!({"type":"string","description":"Entry ID from list. Required for get; optional for fill (defaults to best match for the tab's site), save (updates an existing entry), and delete (or pass site to clear a never-save host)."})
            }
            "tab" if tool.name == "autofill" => {
                json!({"type":"integer","description":"Tab ID to fill (required for fill) or to filter list by that tab's current URL."})
            }
            "site" if tool.name == "autofill" => {
                json!({"type":"string","description":"Site URL or host to filter list, save a password for, or clear from never_save_sites with delete."})
            }
            "query" if tool.name == "autofill" => {
                json!({"type":"string","description":"Case-insensitive text filter for list."})
            }
            "tier" if tool.name == "autofill" => {
                json!({"type":"string","enum":["agent","protected"],"description":"Access tier when saving (defaults to agent for passwords and addresses, protected for cards)."})
            }
            "exp_month" if tool.name == "autofill" => {
                json!({"type":"integer","minimum":1,"maximum":12,"description":"Card expiration month (1 to 12)."})
            }
            "exp_year" if tool.name == "autofill" => {
                json!({"type":"integer","minimum":2000,"maximum":2100,"description":"Four-digit card expiration year."})
            }
            "plugin" => {
                json!({"type":"string","description":"Plugin ID: its folder name under plugins. Optional for reload, which then reloads all."})
            }
            "command" => {
                json!({"type":"string","description":"Command ID from the plugin's plugin.toml, for run."})
            }
            "label" if tool.name == "review_tab" => {
                json!({"type":"string","description":"Short handoff label shown by tabs with details. Does not rename the site or tab group."})
            }
            "label" => {
                json!({"type":"string","description":"Up to 32 characters the user sees on your tab group and its hover card: your task, or what the user should do there, like \"Switch card to Revolut\"."})
            }
            "actions" => {
                json!({"type":"array","minItems":1,"maxItems":40,"items":{"type":"object","required":["action"],"properties":{"action":{"type":"string","enum":TOOLS.iter().filter(|t|batchable(t.name)).map(|t|t.name).collect::<Vec<_>>()}}}})
            }
            "padding" => {
                json!({"type":"integer","minimum":0,"maximum":128,"description":"Extra CSS pixels around the target, for example to include a focus ring."})
            }
            "stable_ms" => {
                json!({"type":"integer","minimum":1,"maximum":5000,"description":"Wait for a stationary target and viewport. Requires a fully visible region or element. Fails if layout changes during capture."})
            }
            "region" => {
                json!({"type":"object","description":"Document CSS pixels: x, y, width, height"})
            }
            "mine" => {
                json!({"type":"boolean","default":false,"description":"Only this session's tabs."})
            }
            "details" => {
                json!({"type":"boolean","default":false,"description":"Include window and tab state. Other agents' tabs show only their owner and basic status."})
            }
            "seconds" => json!({"type":"integer","minimum":1,"maximum":30,"default":5}),
            "frames" => json!({"type":"integer","minimum":1,"maximum":12,"default":4}),
            "audio" => json!({"type":"boolean","default":true,"description":"Include WAV audio."}),
            "keys" => {
                json!({"type":"array","minItems":1,"items":{"type":"string"},"description":"Modifiers followed by the key, such as Control, Shift, A. Use instead of key."})
            }
            "hold_ms" | "interval_ms" => {
                json!({"type":"integer","minimum":0,"default":0,"description": if key=="hold_ms" {"Milliseconds held per press."} else {"Milliseconds between presses."}})
            }
            "repeat" => {
                json!({"type":"integer","minimum":1,"default":1,"description":"Number of presses within the 90-second operation budget."})
            }
            "key" => {
                json!({"type":"string","description":"A key or combination such as Enter, ArrowDown or Ctrl+Shift+A."})
            }
            "reason" if tool.name == "guardrails" => {
                json!({"type":"string","description":"Required when disabling a limit. Logged and visible in browser_status."})
            }
            "timeout_seconds" => {
                json!({"type":"integer","minimum":1,"maximum":super::MAX_WAIT_MS/1000,"default":super::APPROVAL_SECONDS,"description":"Time for the user to answer in seconds."})
            }
            "muted" if matches!(tool.name, "open" | "check") => {
                json!({"type":"boolean","default":true})
            }
            "tab" if tool.name == "downloads" => {
                json!({"type":"integer","description":"Filters list; required for url (uses its profile), save_to and save_dir."})
            }
            "url" if tool.name == "downloads" => {
                json!({"type":"string","description":"Absolute http or https URL."})
            }
            "save_to" => {
                json!({"type":"string","description":"Absolute file path. Without url, next download on tab; empty clears."})
            }
            "save_dir" => {
                json!({"type":"string","description":"Absolute directory. Without url, sticky on tab; empty clears."})
            }
            "overwrite" => {
                json!({"type":"boolean","default":false,"description":"Replace existing file."})
            }
            "wait" if tool.name == "downloads" => {
                json!({"type":"boolean","default":true,"description":"With url: false returns once started."})
            }
            "wait_for" | "cancel" => {
                json!({"type":"integer","description":"Download ID."})
            }
            "timeout" if tool.name == "downloads" => {
                json!({"type":"integer","minimum":1,"maximum":super::DOWNLOAD_TIMEOUT_MAX_MS,"default":super::DOWNLOAD_TIMEOUT_DEFAULT_MS,"description":"Milliseconds."})
            }
            "wait" if tool.name == "open" => json!({"type":"boolean","default":true}),
            "snapshot" => json!({"type":"boolean","default":true}),
            "timeout" => {
                json!({"type":"integer","description":"Page wait in milliseconds.","default":10000,"minimum":1,"maximum":60000})
            }
            "element" => {
                json!({"type":"string","description":"An ID from snapshot, valid until the element is replaced or navigation occurs"})
            }
            _ => json!({"type":kind(key)}),
        };
    }
    let mut schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    if tool.name == "drag" {
        let one = |properties: Value, required: Value| json!({"type":"object","additionalProperties":false,"properties":properties,"required":required});
        schema["$defs"] = json!({"point":{"oneOf":[
            one(json!({"element":{"type":"string"}}), json!(["element"])),
            one(json!({"selector":{"type":"string"}}), json!(["selector"])),
            one(json!({"x":{"type":"number"},"y":{"type":"number"}}), json!(["x","y"])),
        ]}});
    }
    json!({"name":tool.name,"description":tool.desc,"inputSchema":schema})
}

fn preview_schema() -> Value {
    let size = json!({"type":"number","minimum":0,"maximum":2000});
    json!({"type":"object","additionalProperties":false,"required":["width"],
        "description":"Read-only PNG of the frame as currently drawn, scaled to width CSS pixels. Layout, scroll position, pending updates and feedback stay unchanged. The target must be fully on screen. Overlays use preview pixels. covered names letters and data-canvas-id layers under the badge or outside the safe area.",
        "properties":{
            "width":{"type":"integer","minimum":48,"maximum":1600},
            "target":{"type":"string","description":"data-canvas-id or id of one image or element. Omit for the visible board."},
            "pixel_ratio":{"type":"number","minimum":1,"maximum":3,"default":1,"description":"Image pixels per CSS pixel, like a phone screen."},
            "badge":{"type":"object","additionalProperties":false,"required":["width","height"],
                "description":"A dark box such as a video duration, placed from the bottom right corner.",
                "properties":{"width":size,"height":size,"right":size,"bottom":size}},
            "safe_area":{"type":"array","minItems":4,"maxItems":4,"items":size,"description":"Margins top, right, bottom, left. Tints what falls outside."},
            "phone":{"type":"boolean","description":"Round the screen corners and add a phone bezel."}
        }
    })
}

fn readiness() -> Value {
    json!({"type":"object","additionalProperties":false,"minProperties":1,
        "description":"Wait for these conditions together, even if other resources are still loading. The selector also scopes the returned snapshot.",
        "properties":{
            "selector":{"type":"string","description":"Visible CSS selector, e.g. main"},
            "text":{"type":"string","description":"Visible text in that element or the whole page"},
            "absent":{"type":"string","description":"Wait for this text to disappear"},
            "url":{"type":"string","description":"Match part of the final URL"},
            "label":{"type":"string","description":"Exact rendered or accessible label of the selected control"},
            "selected":{"type":"string","description":"CSS selector for a separate active tab, pressed button or checked option"},
            "min_chars":{"type":"integer","minimum":1,"description":"Minimum visible text length, excluding surrounding whitespace"},
            "stable_ms":{"type":"integer","minimum":0,"maximum":10000,"description":"Require stable text, URL and title for this many milliseconds"},
            "scroll":{"type":"boolean","description":"Scroll the selected element into view to populate lazy content"},
            "count":{"type":"string","description":"CSS selector for items such as search results. Returns their visible count, which stable_ms also requires to hold still"}
        }
    })
}

fn check_ready(args: &Value, ready: &Value) -> Result<(), String> {
    let fields = ready.as_object().ok_or("Expected ready conditions")?;
    if fields.is_empty() || args["wait"] == false {
        return Err("Supply ready conditions with waiting enabled".into());
    }
    for (key, value) in fields {
        let valid = match key.as_str() {
            "selector" | "text" | "absent" | "url" | "label" | "selected" | "count" => {
                value.as_str().is_some_and(|s| !s.trim().is_empty())
            }
            "min_chars" => value.as_u64().is_some_and(|n| n > 0),
            "stable_ms" => value.as_u64().is_some_and(|n| n <= 10000),
            "scroll" => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err(format!("Invalid ready.{key}"));
        }
    }
    if (ready["scroll"] == true || ready.get("label").is_some()) && ready.get("selector").is_none()
    {
        return Err("Use ready.selector with scroll or label".into());
    }
    Ok(())
}

pub fn tools() -> Vec<Value> {
    TOOLS.iter().map(describe).collect()
}

pub fn validate(name: &str, args: &Value) -> Result<(), String> {
    check(name, args, false)
}
pub fn validate_step(name: &str, args: &Value) -> Result<(), String> {
    check(name, args, true)
}
fn reports_status(tool: &Tool) -> bool {
    matches!(tool.name, "open" | "check") || tool.fields.split_whitespace().any(|key| key == "tab")
}

/// Name the closest argument and list all of them, so the next call can be right.
fn unexpected(key: &str, tool: &Tool, step: bool) -> String {
    let names: Vec<_> = tool
        .fields
        .split_whitespace()
        .map(|f| f.trim_end_matches('?'))
        .filter(|f| !step || *f != "tab")
        .collect();
    let wanted = key.to_lowercase();
    let closest = names
        .iter()
        .map(|name| {
            let part = name.len().min(wanted.len()) >= 3
                && (wanted.contains(name) || name.contains(wanted.as_str()));
            (if part { 1 } else { distance(&wanted, name) }, name)
        })
        .min()
        .filter(|(edits, name)| *edits <= 2 && *edits < name.len());
    let hint = closest.map_or(String::new(), |(_, name)| format!(" Closest: {name}."));
    let list = if names.is_empty() {
        "It takes no arguments.".to_owned()
    } else {
        format!("Arguments: {}.", names.join(", "))
    };
    format!("Unexpected {key} for {}.{hint} {list}", tool.name)
}

/// Single-character edits between two short names.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<_> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replace = diagonal + usize::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = replace.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

/// Selectors and labels need some text, up to 512 bytes.
fn blank_or_long(v: &Value) -> bool {
    v.as_str()
        .is_none_or(|s| s.trim().is_empty() || s.len() > 512)
}

fn check(name: &str, args: &Value, step: bool) -> Result<(), String> {
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or("Unknown tool")?;
    let fields = || tool.fields.split_whitespace();
    // A misspelled argument comes first. Otherwise the reply names the argument it replaced.
    for key in args.as_object().into_iter().flat_map(|o| o.keys()) {
        let known = fields().any(|f| f.trim_end_matches('?') == key) && !(step && key == "tab");
        let general = if step {
            key == "action"
        } else {
            key == "session" || (key == "verbose" && reports_status(tool))
        };
        if !known && !general {
            return Err(unexpected(key, tool, step));
        }
    }
    if name == "cleanup" && args.get("preview").is_some_and(|v| !v.is_boolean()) {
        return Err("preview must be a boolean".into());
    }
    if name == "tabs" {
        super::TabScope::parse(args)?;
    }
    if name == "tabs"
        && args
            .get("cpu_seconds")
            .is_some_and(|s| !matches!(s.as_u64(), Some(2..=10)))
    {
        return Err("Use cpu_seconds from 2 to 10".into());
    }
    if step && name == "snapshot" && args["mask"] == true {
        return Err(
            "Use a standalone masked snapshot to keep batch metadata out of the result".into(),
        );
    }
    if name == "snapshot"
        && args.get("account_rows").is_some()
        && (args["mask"] != true
            || args["account_rows"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty()))
    {
        return Err("Supply a nonempty account_rows selector with mask=true".into());
    }
    if name == "page_status"
        && (args["ready"]["scroll"] == true
            || args.get("checkbox_label").is_some_and(blank_or_long)
            || (args.get("timeout").is_some()
                && args.get("ready").is_none()
                && args.get("checkbox_label").is_none()))
    {
        return Err("Use a nonempty checkbox_label or ready conditions without scrolling for a timed page status check".into());
    }
    if name == "page_status"
        && (args.get("expected_handle").is_some() != args.get("current_handle").is_some()
            || args
                .get("expected_handle")
                .and_then(Value::as_str)
                .is_some_and(|s| {
                    !s.starts_with('@')
                        || s.len() < 2
                        || s.len() > 256
                        || s.contains(char::is_whitespace)
                }))
    {
        return Err("Use current_handle with an expected_handle beginning with @".into());
    }
    if name == "request_approval" {
        // The reason itself is checked where the request is built, before anything is sent.
        if args.get("timeout_seconds").is_some_and(|v| {
            v.as_u64()
                .is_none_or(|n| n == 0 || n > super::MAX_WAIT_MS / 1000)
        }) {
            return Err(format!(
                "The bridge timer supports 1 to {} seconds",
                super::MAX_WAIT_MS / 1000
            ));
        }
    }
    if name == "diagnostics" {
        if args
            .get("limit")
            .is_some_and(|v| v.as_u64().is_none_or(|n| !(1..=150).contains(&n)))
        {
            return Err("Use 1 to 150 diagnostic rows".into());
        }
        if args.get("host").and_then(Value::as_str).is_some_and(|s| {
            s.is_empty()
                || s.len() > 253
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
        }) {
            return Err("Provide a hostname without URL or path".into());
        }
    }
    if name == "video_frames" {
        let source = args.get("resume").unwrap_or(args);
        if args.get("resume").is_some()
            && (args.get("times").is_some()
                || args.get("video_id").is_some()
                || source
                    .as_object()
                    .is_none_or(|o| o.keys().any(|k| k != "times" && k != "video_id"))
                || source.get("video_id").is_some_and(|id| !id.is_string()))
        {
            return Err("Supply resume or explicit times and video_id".into());
        }
        let times = source["times"].as_array().ok_or("Provide video times")?;
        if !(1..=8).contains(&times.len())
            || times.iter().any(|t| t.as_f64().is_none_or(|n| n < 0.0))
        {
            return Err("Use 1 to 8 non-negative timestamps in seconds".into());
        }
        if args
            .get("frame_width")
            .is_some_and(|v| v.as_u64().is_none_or(|n| !(120..=640).contains(&n)))
            || args.get("frame_timeout_ms").is_some_and(|v| {
                v.as_u64()
                    .is_none_or(|n| !(100..=super::video::FRAME_LIMIT_MS).contains(&n))
            })
        {
            return Err("Use a width of 120 to 640 and 100 to 8000 ms per frame".into());
        }
        if let Some(id) = source.get("video_id").and_then(Value::as_str) {
            if id.len() != 11
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err("Use an 11-character YouTube video ID".into());
            }
        }
    }
    if args
        .get("scan_limit")
        .is_some_and(|v| v.as_u64().unwrap_or(0) == 0)
    {
        return Err("Use a positive PDF scan_limit".into());
    }
    if args.get("page").is_some() || args.get("end_page").is_some() {
        let first = args["page"].as_u64().unwrap_or(0);
        let last = args["end_page"].as_u64().unwrap_or(first);
        if first == 0 || last < first || last > u32::MAX as u64 {
            return Err(
                "Supply a PDF page starting at 1 and an optional end_page at or after it".into(),
            );
        }
        if [
            "selector",
            "element",
            "region",
            "view",
            "report",
            "ready",
            "hide",
            "hide_popups",
            "allow_blocked",
        ]
        .iter()
        .any(|key| args.get(key).is_some())
        {
            return Err("Use PDF page numbers without HTML or region options".into());
        }
    }
    if name == "capture" {
        let targeted = ["selector", "element", "region"]
            .iter()
            .any(|key| args.get(key).is_some());
        if args
            .get("padding")
            .is_some_and(|p| !targeted || p.as_u64().is_none_or(|n| n > 128))
        {
            return Err("Use padding of 0 to 128 CSS pixels with an element or region".into());
        }
        if args
            .get("stable_ms")
            .is_some_and(|p| !targeted || p.as_u64().is_none_or(|n| !(1..=5000).contains(&n)))
        {
            return Err("Use stable_ms of 1 to 5000 with an element or region".into());
        }
        if args.get("timeout").is_some() && args.get("stable_ms").is_none() {
            return Err("Use timeout with stable_ms".into());
        }
        if args.get("hide").is_some_and(blank_or_long) {
            return Err("Supply a nonempty hide selector up to 512 characters".into());
        }
        if let Some(region) = args.get("region").and_then(Value::as_object) {
            let side = |key: &str| region.get(key).and_then(Value::as_f64);
            let (Some(_), Some(_), Some(width), Some(height)) =
                (side("x"), side("y"), side("width"), side("height"))
            else {
                return Err("Supply a region with numeric x, y, width and height".into());
            };
            if width <= 0.0 || height <= 0.0 || width * height > 16e6 {
                return Err("Use a region with a positive size of up to 16 megapixels".into());
            }
        }
    }
    if name == "images" {
        if args.get("selector").is_some() == args.get("elements").is_some() {
            return Err("Supply either selector or elements".into());
        }
        if args.get("selector").is_some_and(blank_or_long) {
            return Err("Supply a nonempty selector up to 512 characters".into());
        }
        if args.get("elements").is_some_and(|v| {
            v.as_array().is_none_or(|ids| {
                !(1..=200).contains(&ids.len())
                    || ids
                        .iter()
                        .any(|id| id.as_str().is_none_or(|s| s.is_empty() || s.len() > 64))
            })
        }) {
            return Err("Use 1 to 200 element IDs from snapshot".into());
        }
        if args
            .get("limit")
            .is_some_and(|v| v.as_u64().is_none_or(|n| !(1..=200).contains(&n)))
        {
            return Err("Use a limit of 1 to 200 images".into());
        }
    }
    let web_url = |url: &str| {
        let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
        matches!(scheme.as_deref(), Some("http" | "https"))
            && url.len() <= 8192
            && !url.contains(char::is_whitespace)
    };
    if name == "check" {
        let existing = args.get("tab").is_some();
        if existing == args.get("url").is_some() {
            return Err("Supply either url or tab for check".into());
        }
        if existing
            && ["keep", "private", "label", "muted", "visitor"]
                .iter()
                .any(|key| args.get(key).is_some())
        {
            return Err("Existing tabs stay open. keep, private, label, muted and visitor apply only to new tabs.".into());
        }
        let visitor = args["visitor"] == true;
        let markers = ["sections", "signed_in", "signed_out", "consent"];
        if !visitor && markers.iter().any(|key| args.get(key).is_some()) {
            return Err("Use sections, signed_in, signed_out and consent with visitor".into());
        }
        if visitor && (args["keep"] == true || args["private"] == false) {
            return Err(
                "A visitor check always uses a temporary private profile and closes its tab".into(),
            );
        }
        for key in markers {
            if args.get(key).is_some_and(blank_or_long) {
                return Err(format!(
                    "Supply a nonempty {key} selector up to 512 characters"
                ));
            }
        }
        if visitor && args["url"].as_str().is_some_and(|url| !web_url(url)) {
            return Err("Use an absolute http or https URL for a visitor check".into());
        }
    }
    if name == "image" {
        if args["url"].as_str().is_some_and(|url| !web_url(url)) {
            return Err("Use an absolute http or https image URL".into());
        }
        if args
            .get("max_size")
            .is_some_and(|v| v.as_u64().is_none_or(|n| !(64..=4096).contains(&n)))
        {
            return Err("Use a max_size of 64 to 4096 pixels".into());
        }
    }
    if name == "downloads" {
        let has_tab = args.get("tab").is_some();
        let has_url = args.get("url").is_some();
        let has_save_to = args.get("save_to").is_some();
        let has_save_dir = args.get("save_dir").is_some();
        let has_wait_for = args.get("wait_for").is_some();
        let has_cancel = args.get("cancel").is_some();
        let has_wait = args.get("wait").is_some();
        let has_overwrite = args.get("overwrite").is_some();
        let has_timeout = args.get("timeout").is_some();

        if usize::from(has_url) + usize::from(has_wait_for) + usize::from(has_cancel) > 1 {
            return Err("Choose one of url, wait_for or cancel".into());
        }
        if has_save_to && has_save_dir {
            return Err("Choose either save_to or save_dir".into());
        }
        if let Some(op) = has_wait_for
            .then_some("wait_for")
            .or(has_cancel.then_some("cancel"))
        {
            if let Some(arg) = has_save_to
                .then_some("save_to")
                .or(has_save_dir.then_some("save_dir"))
            {
                return Err(format!("{arg} cannot be used with {op}"));
            }
        }
        if has_url && !has_tab {
            return Err("url requires tab".into());
        }
        if has_save_to && !has_tab {
            return Err("save_to requires tab".into());
        }
        if has_save_dir && !has_tab {
            return Err("save_dir requires tab".into());
        }
        if has_wait && !has_url {
            return Err("wait requires url".into());
        }
        if has_timeout && !(has_wait_for || has_url) {
            return Err("timeout requires wait_for or url".into());
        }
        if let Some(v) = args.get("timeout") {
            if v.as_u64()
                .is_none_or(|n| !(1..=super::DOWNLOAD_TIMEOUT_MAX_MS).contains(&n))
            {
                return Err(format!(
                    "Use timeout from 1 to {} ms",
                    super::DOWNLOAD_TIMEOUT_MAX_MS
                ));
            }
        }
        let non_empty_path = args["save_to"].as_str().is_some_and(|s| !s.is_empty())
            || args["save_dir"].as_str().is_some_and(|s| !s.is_empty());
        if has_overwrite && !non_empty_path {
            return Err("overwrite requires save_to or save_dir".into());
        }
        if let Some(v) = args.get("url") {
            if v.as_str().is_none_or(|url| !web_url(url)) {
                return Err("Use an absolute http or https URL".into());
            }
        }
        if let Some(v) = args.get("save_to") {
            match v.as_str() {
                Some("") if !has_url => {}
                Some(raw) => {
                    crate::webview::validate_save_path(raw, false)?;
                }
                None => return Err("Invalid save_to, expected string".into()),
            }
        }
        if let Some(v) = args.get("save_dir") {
            match v.as_str() {
                Some("") if !has_url => {}
                Some(raw) => {
                    crate::webview::validate_save_path(raw, true)?;
                }
                None => return Err("Invalid save_dir, expected string".into()),
            }
        }
    }
    // Arguments the page or key step would refuse, checked before a batch sends its first step.
    if name == "press" {
        super::parse_chord(&super::key_chord(args)?)?;
        let repeat = args["repeat"].as_u64().unwrap_or(1);
        let duration = args["hold_ms"]
            .as_u64()
            .unwrap_or(0)
            .saturating_mul(repeat)
            .saturating_add(
                args["interval_ms"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_mul(repeat.saturating_sub(1)),
            );
        if repeat == 0 || duration >= 90_000 {
            return Err(
                "Press needs a positive repeat count and must fit the 90-second operation budget"
                    .into(),
            );
        }
    }
    if name == "drag" {
        super::drag::check(args)?;
    }
    if args
        .get("expected_url")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().is_empty())
    {
        return Err("Use a full URL for expected_url".into());
    }
    let target = args.get("selector").is_some() || args.get("element").is_some();
    if matches!(name, "click" | "hover")
        && !target
        && (args.get("x").is_none() || args.get("y").is_none())
    {
        return Err("Specify an element, selector or x and y".into());
    }
    if matches!(name, "fill" | "select") && !target {
        return Err("Specify element or selector".into());
    }
    if name == "media"
        && args
            .get("rate")
            .and_then(Value::as_f64)
            .is_some_and(|rate| rate != 0.0 && !(0.0625..=16.0).contains(&rate))
    {
        return Err("Use a playback rate from 0.0625 to 16".into());
    }
    if let Some(ready) = args.get("ready") {
        check_ready(args, ready)?;
        if name == "wait"
            && ["url", "selector", "text"]
                .iter()
                .any(|key| args.get(key).is_some())
        {
            return Err("Put all wait conditions inside ready".into());
        }
    }
    if matches!(name, "chart" | "chart_hover") {
        super::chart::check(name, args)?;
    }
    if matches!(name, "read" | "chart" | "chart_hover") {
        if args["ready"]["scroll"] == true
            || (args.get("timeout").is_some() && args.get("ready").is_none())
        {
            return Err("Use ready without scrolling for timed reads".into());
        }
        if let Some(fields) = args.get("report").and_then(Value::as_object) {
            for (key, selector) in fields {
                if !matches!(
                    key.as_str(),
                    "filters" | "date_range" | "currency" | "region"
                ) || blank_or_long(selector)
                {
                    return Err(
                        "Supply report selectors for filters, date_range, currency or region"
                            .into(),
                    );
                }
            }
        }
        if let Some(view) = args.get("view") {
            if !matches!(
                view.as_str(),
                Some("article" | "links" | "tables" | "sections")
            ) {
                return Err("Unknown read view".into());
            }
        }
        if args["collapsed"] == true && args["view"] != "tables" {
            return Err("Use collapsed with the tables view".into());
        }
        if args
            .get("max_matches")
            .is_some_and(|v| args.get("find").is_none() || v.as_u64().unwrap_or(0) == 0)
        {
            return Err("max_matches needs find and a positive count".into());
        }
        if let Some(query) = args.get("find").and_then(Value::as_str) {
            if query.trim_matches(['\u{200b}', '\u{ad}']).is_empty() || query.chars().count() > 256
            {
                return Err("Supply 1 to 256 characters for find".into());
            }
        }
        if let Some(context) = args.get("context") {
            if args.get("find").is_none() || context.as_u64().is_none_or(|n| n > 500) {
                return Err("Use context from 0 to 500 with find".into());
            }
        }
    }
    for key in fields().filter(|k| !k.ends_with('?')) {
        if (!step || key != "tab") && args.get(key).is_none() {
            return Err(format!("Missing {key}"));
        }
    }
    for (key, v) in args.as_object().ok_or("Expected arguments")? {
        if !step && key == "verbose" && reports_status(tool) && v.is_boolean() {
            continue;
        }
        if key == "verbose" {
            return Err("Invalid verbose, expected boolean".into());
        }
        if (step && key == "action") || (!step && key == "session" && v.is_string()) {
            continue;
        }
        if name == "cleanup" && key == "preview" {
            continue;
        }
        let valid = match kind(key) {
            "integer" => v.is_u64(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            _ => v.is_string(),
        };
        if !valid {
            return Err(format!("Invalid {key}, expected {}", kind(key)));
        }
    }
    Ok(())
}
