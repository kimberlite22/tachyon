use super::{json, string, text, Duration, Instant, Job, Op, ResultValue, Value};

impl Job<'_> {
    /// Starts loading the requested images and reports loaded and missing ones
    /// separately. Page-side waits are event driven and bounded per call.
    pub(super) fn images(&self, args: &Value) -> ResultValue {
        let token = super::super::generate_token();
        let end = Instant::now()
            + Duration::from_millis(args["timeout"].as_u64().unwrap_or(10000).min(60000));
        // Scrolling moves the view, so it is decided again right before each
        // step. Tabs where it is not allowed never pay for the extra check.
        let scrolling = args["scroll"] != false && self.untouched()?;
        let mut start = args.clone();
        start["token"] = json!(token);
        start["scroll"] = json!(scrolling);
        self.page("images_start", &start)?;
        let pass = (|| -> Result<(), String> {
            let mut scroll = scrolling;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(());
                }
                scroll = scroll && self.untouched()?;
                let most = Duration::from_secs(if scroll { 2 } else { 8 });
                let budget = left.min(most).as_millis() as u64;
                let step = self.page(
                    "images_step",
                    &json!({"token":token,"budget":budget,"scroll":scroll}),
                )?;
                if step["done"] == true {
                    return Ok(());
                }
            }
        })();
        // Always end the pass, also after a failed step. Scroll positions go
        // back only while Tim still has not used the tab.
        let restore = scrolling && self.untouched().unwrap_or(false);
        let report = self.page("images_finish", &json!({"token":token,"restore":restore}));
        pass.and(report)
    }

    /// Inspects one public image URL in a private background tab of its own,
    /// without the personal profile or the page that listed it, then closes it.
    pub(super) fn image(&mut self, args: &Value) -> ResultValue {
        let opened = self.send(Op::Open {
            url: string(args, "url")?.into(),
            activate: false,
            muted: true,
            private: true,
            canvas: None,
        })?;
        let tab = opened["tab"]
            .as_u64()
            .ok_or("Could not open a tab for the image")?;
        self.tab = Some(tab);
        let inspected = match self.send(Op::Begin("image".into())) {
            Ok(start) => {
                self.generation = start["generation"].as_u64();
                let picture = self.picture(args);
                let _ = self.send(Op::End);
                picture
            }
            Err(e) => Err(e),
        };
        // A tab Tim switched to in the meantime stays open for him.
        let closed = self.send(Op::Close).is_ok_and(|c| c["closed"] == true);
        match inspected {
            Ok((mut info, image)) => {
                if !closed {
                    info["tab_left_open"] = json!(tab);
                }
                Ok(json!({"isError":false,"content":[text(info), image]}))
            }
            Err(e) if closed => Err(e),
            Err(e) => Err(format!("{e} Tab {tab} was left open.")),
        }
    }

    fn picture(&self, args: &Value) -> Result<(Value, Value), String> {
        self.ready(args)
            .map_err(|e| format!("Could not load the image: {e}"))?;
        // Fitting the picture restyles the page, so check again right before.
        if !self.untouched()? {
            return Err("Tim switched to the inspection tab, so it was left as it is.".into());
        }
        let max = args["max_size"].as_u64().unwrap_or(1600);
        let mut info = self.eval(&format!("({})({max})", include_str!("image.js")))?;
        let kind = info["type"].as_str().unwrap_or_default().to_owned();
        if let Some(status) = info["http_status"].as_u64().filter(|s| *s >= 400) {
            return Err(format!("HTTP {status} for this URL: {info}"));
        }
        let Some(clip) = info
            .as_object_mut()
            .and_then(|fields| fields.remove("clip"))
        else {
            let what = if info["broken"] == true {
                "The image could not be decoded"
            } else {
                "Not an image"
            };
            return Err(format!("{what}: {info}"));
        };
        // Photos stay small as JPEG. Keep sharp edges and transparency lossless.
        let png = matches!(
            kind.as_str(),
            "image/png"
                | "image/gif"
                | "image/svg+xml"
                | "image/bmp"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
        );
        let mut params = json!({"format":if png {"png"} else {"jpeg"},"fromSurface":true,
            "captureBeyondViewport":true,"clip":clip});
        if !png {
            params["quality"] = json!(90);
        }
        let shot = self.cdp("Page.captureScreenshot", params)?;
        let data = shot["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("No frame was available")?;
        let mime = if png { "image/png" } else { "image/jpeg" };
        Ok((info, json!({"type":"image","mimeType":mime,"data":data})))
    }
}
