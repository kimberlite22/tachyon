use super::{json, string, text, Duration, Instant, Job, Op, ResultValue, Value};

impl Job<'_> {
    /// Starts loading the requested images and reports loaded and missing ones
    /// separately. Page-side waits are event driven and bounded per call.
    pub(super) fn images(&self, args: &Value) -> ResultValue {
        let token = super::super::generate_token();
        let end = Instant::now()
            + Duration::from_millis(args["timeout"].as_u64().unwrap_or(10000).min(60000));
        let mut start = args.clone();
        start["token"] = json!(token);
        // Every page step that may scroll is an owned evaluation, so it runs only
        // while the UI thread still finds this session's untouched tab. When it is
        // refused, the same step runs again without scrolling.
        let mut scroll = args["scroll"] != false;
        start["scroll"] = json!(scroll);
        start["scroll_requested"] = json!(scroll);
        if !scroll || self.owned_page("images_start", &start)?.is_none() {
            scroll = false;
            start["scroll"] = json!(false);
            self.page("images_start", &start)?;
        }
        let scrolled = scroll;
        let pass = self.image_steps(&token, end, &mut scroll);
        // Always end the pass, also after a failed step. Scroll positions go
        // back only while Tim still has not used the tab.
        let mut finish = json!({"token":token,"restore":scrolled});
        let owned = if scrolled {
            self.owned_page("images_finish", &finish)
        } else {
            Ok(None)
        };
        let report = match owned {
            Ok(Some(report)) => Ok(report),
            Ok(None) => {
                finish["restore"] = json!(false);
                self.page("images_finish", &finish)
            }
            Err(e) => Err(e),
        };
        pass.and(report)
    }

    fn image_steps(&self, token: &str, end: Instant, scroll: &mut bool) -> Result<(), String> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            // Short steps while scrolling, so a takeover is seen within two seconds.
            let most = Duration::from_secs(if *scroll { 2 } else { 8 });
            let mut step = json!({"token":token,"budget":left.min(most).as_millis() as u64,
                "scroll":*scroll});
            let mut done = if *scroll {
                self.owned_page("images_step", &step)?
            } else {
                None
            };
            if done.is_none() {
                *scroll = false;
                step["scroll"] = json!(false);
                done = Some(self.page("images_step", &step)?);
            }
            if done.is_some_and(|step| step["done"] == true) {
                return Ok(());
            }
        }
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
            queue_timeout_ms: None,
            unblock: None,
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
        // Fitting the picture restyles the page, so only while nobody else uses the tab.
        let max = args["max_size"].as_u64().unwrap_or(1600);
        let mut info = self
            .owned_eval(&format!("({})({max})", include_str!("image.js")))?
            .ok_or("Tim switched to the inspection tab, so it was left as it is.")?;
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
