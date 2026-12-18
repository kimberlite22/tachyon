use super::{json, Job, Op, ResultValue, Value};
use std::io::{Cursor, Read};
use std::time::{Duration, Instant};

const VIEWER: &str = "chrome-extension://mhjfbmdgcfjbbpaeojofohoefgiehjai/index.html";

// The CDP accessibility trees stop at EmbeddedObject. Chromium's selectAll
// flattens page breaks to ordinary newlines and changes the user's selection.
// Load only the two Mozilla PDF.js modules, only on the request thread.
// Unmodified build/*.min.mjs (display + worker) and LICENSE from npm
// pdfjs-dist@6.5.438, sha512-vg8Pw1x+AFKy4AMDvhuWl5cOYV8d698UoEANoFFhc79hqXDnZQqnOXoxw3HG907WHOg1JYOvLhP756boddFxpA==
fn expression(args: &Value, capture: bool) -> Result<String, String> {
    let bytes = include_bytes!("../../../assets/pdfjs-6.5.438.zip");
    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes[..])).map_err(|e| e.to_string())?;
    let mut module = |path: &str| -> Result<String, String> {
        let mut source = String::new();
        archive
            .by_name(path)
            .map_err(|e| e.to_string())?
            .read_to_string(&mut source)
            .map_err(|e| e.to_string())?;
        // CDP evaluates classic scripts. Keep both sets of exports private
        // to this request in the disposable decoder.
        let (body, _) = source
            .rsplit_once("export{")
            .ok_or("Unsupported PDF.js module")?;
        Ok(body.replace("import.meta.url", "''"))
    };
    let display = module("build/pdf.min.mjs")?;
    let worker = module("build/pdf.worker.min.mjs")?;
    let search = if args["find"].is_string() {
        include_str!("find.js")
    } else {
        "null"
    };
    Ok(format!(
        "({})({args},{capture},{search},globalThis=>{{'use strict';
            ((DecompressionStream)=>{{\n{worker}\n
                ({{prepareComponents, getBlockBufferOffset}} = globalThis.guard({{
                    DecodeStream, Lexer, TimeSlotManager, PartialEvaluator, Font, PDFImage,
                    JpegStream, prepareComponents, getBlockBufferOffset, JpxImage, JpxStream,
                    Jbig2Stream, CCITTFaxStream, BrotliStream, PredictorStream, PDFFunction, Pattern
                }}));
            }})();
            {{\n{display}\n}}
        }},window.pdfBytes)",
        include_str!("pdf.js")
    ))
}

fn plugin<'a>(targets: &'a Value, root: &str) -> Option<&'a str> {
    let frames = targets["targetInfos"].as_array()?;
    let viewer = frames
        .iter()
        .find(|t| t["parentFrameId"] == root && t["url"] == VIEWER)
        .and_then(|t| t["targetId"].as_str())?;
    frames
        .iter()
        .find(|t| t["parentFrameId"] == viewer)
        .and_then(|t| t["targetId"].as_str())
}

impl Job<'_> {
    pub(super) fn pdf(&self, args: &Value, capture: bool) -> ResultValue {
        let cdp = |method, params| self.send(Op::PdfCdp(method, params));
        let tree = cdp("Page.getFrameTree", json!({}))?;
        let frame = &tree["frameTree"]["frame"];
        if frame["mimeType"] != "application/pdf" {
            return Err("This tab is not a PDF".into());
        }
        if ["selector", "element", "view", "report"]
            .iter()
            .any(|key| args.get(key).is_some())
        {
            return Err("Use page and end_page for a PDF instead of HTML options".into());
        }
        // Match the exact frame ancestry, never just the URL. Several agents
        // can have the same document open in different sessions or profiles.
        // The wrapper can report ready before Chromium creates the viewer.
        // Keep the original root and recheck ownership on every attempt.
        let root = frame["id"].as_str().ok_or("Missing PDF frame")?;
        let id = self.until(&json!({"timeout":2000}), "the PDF viewer frame", || {
            let targets = cdp("Target.getTargets", json!({"filter":[{"type":"iframe"}]}))?;
            Ok(plugin(&targets, root).map(Value::from))
        })?;
        let options = json!({
            "page":args["page"], "end_page":args["end_page"], "offset":args["offset"],
            "limit":args["limit"], "scan_limit":args["scan_limit"], "mask":args["mask"], "find":args["find"], "context":args["context"], "max_matches":args["max_matches"]
        });
        let script = expression(&options, capture)?;
        let attached = cdp(
            "Target.attachToTarget",
            json!({"targetId":id,"flatten":true}),
        )?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or("Could not attach to PDF frame")?;
        let reply = self.decode_pdf(session, script);
        // Release our own attachment even after Stop invalidates the job.
        let detached = self.send(Op::PdfDetach(session.to_owned()));
        let result = reply?;
        detached?;
        if result.is_null() {
            return Err("No PDF result from the viewer".into());
        }
        Ok(result)
    }

    fn decode_pdf(&self, session: &str, script: String) -> ResultValue {
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(8));
        self.send(Op::PdfStart(session.into(), deadline))?;
        let eval = |script| Self::eval_result(self.send(Op::PdfEval(session.into(), script))?);
        // Relay bounded ranges. Neither the full file nor a single giant
        // base64 expression needs to be buffered by the browser process.
        let mut offset = 0;
        let mut size = 0;
        loop {
            let block = format!("({})({offset},{size})", include_str!("pdf-block.js"));
            let params =
                json!({"expression":block,"awaitPromise":true,"returnByValue":true,"timeout":3000});
            let chunk = Self::eval_result(self.send(Op::OwnedEval(params, Some(session.into())))?)?;
            let total = chunk["size"].as_u64().ok_or("Missing PDF size")?;
            let length = chunk["length"].as_u64().ok_or("Missing PDF range")?;
            if total > 64 * 1024 * 1024
                || (offset > 0 && total != size)
                || length == 0
                || length > total.saturating_sub(offset)
            {
                return Err("Invalid PDF range".into());
            }
            size = total;
            let bytes = chunk["bytes"].as_str().ok_or("Missing PDF bytes")?;
            let written = eval(format!(
                "(window.pdfBytes ??= new Uint8Array({size})).subarray({offset}).setFromBase64({}).written",
                json!(bytes)
            ))?;
            if written != length {
                return Err("Incomplete PDF range".into());
            }
            offset += length;
            if offset == size {
                break;
            }
        }
        eval(script)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_documents_resolve_only_beneath_the_requested_tab() {
        let targets = json!({"targetInfos":[
            {"targetId":"other-viewer","url":VIEWER,"parentFrameId":"other"},
            {"targetId":"other-file","url":"https://site/doc","parentFrameId":"other-viewer"},
            {"targetId":"fake","url":"https://site/index.html","parentFrameId":"ours"},
            {"targetId":"real","url":VIEWER,"parentFrameId":"ours"},
            {"targetId":"ours-file","url":"https://site/doc","parentFrameId":"real"},
        ]});
        assert_eq!(plugin(&targets, "ours").unwrap(), "ours-file");
        assert!(plugin(&targets, "missing").is_none());
    }

    #[test]
    fn viewer_wait_rechecks_ownership_before_attaching() {
        use super::super::{call, Call, Dispatcher};
        use std::sync::{Arc, Mutex};

        let attempts = Arc::new(Mutex::new(0));
        let seen = attempts.clone();
        let dispatch: Dispatcher = Arc::new(move |cmd| {
            let Call::Agent(cmd) = cmd else {
                panic!("unexpected bridge call")
            };
            match cmd.op {
                Op::PdfOwner => Ok(json!({})),
                Op::Begin(_) | Op::End => Ok(json!({"generation":1})),
                Op::PdfCdp("Page.getFrameTree", _) => Ok(json!({
                    "frameTree":{"frame":{"id":"root","mimeType":"application/pdf"}}
                })),
                Op::PdfCdp("Target.getTargets", _) => {
                    let mut n = seen.lock().unwrap();
                    *n += 1;
                    if *n == 1 {
                        return Ok(json!({"targetInfos":[]}));
                    }
                    Err("ownership changed".into())
                }
                _ => panic!("must not attach or evaluate after takeover"),
            }
        });
        let args = json!({"tab":1,"session":"one","page":1});
        let reply = call("capture", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(reply["isError"], true);
        assert!(reply.to_string().contains("ownership changed"));
        assert_eq!(*attempts.lock().unwrap(), 2);
    }

    #[test]
    fn a_stalled_plugin_and_a_stalled_decoder_each_end_and_detach() {
        use super::super::{call, Call, Dispatcher};
        use std::sync::{Arc, Mutex};

        // When the decoder stops, the browser fails whichever request was
        // waiting: the plugin's byte relay or the decoder's own evaluation.
        for plugin_stalls in [true, false] {
            let detached = Arc::new(Mutex::new(Vec::new()));
            let seen = detached.clone();
            let dispatch: Dispatcher = Arc::new(move |cmd| {
                let Call::Agent(cmd) = cmd else {
                    panic!("unexpected bridge call")
                };
                match cmd.op {
                    Op::PdfOwner | Op::PdfStart(..) => Ok(json!({})),
                    Op::Begin(_) | Op::End => Ok(json!({"generation":1})),
                    Op::PdfCdp("Page.getFrameTree", _) => Ok(json!({
                        "frameTree":{"frame":{"id":"root","mimeType":"application/pdf"}}
                    })),
                    Op::PdfCdp("Target.getTargets", _) => Ok(json!({"targetInfos":[
                        {"targetId":"viewer","url":VIEWER,"parentFrameId":"root"},
                        {"targetId":"file","url":"https://site/doc","parentFrameId":"viewer"},
                    ]})),
                    Op::PdfCdp("Target.attachToTarget", _) => Ok(json!({"sessionId":"plugin"})),
                    Op::OwnedEval(_, Some(_)) if plugin_stalls => {
                        Err("PDF decoding timed out".into())
                    }
                    Op::OwnedEval(_, Some(_)) => Ok(json!({"result":{"value":{
                        "size":1,"length":1,"bytes":"JQ=="
                    }}})),
                    Op::PdfEval(..) if !plugin_stalls => Err("PDF decoding timed out".into()),
                    Op::PdfDetach(session) => {
                        seen.lock().unwrap().push(session);
                        Ok(json!({}))
                    }
                    op => panic!("unexpected {op:?}"),
                }
            });
            let args = json!({"tab":1,"session":"one","page":1});
            let reply = call("capture", &args, &Value::Null, &dispatch).unwrap();
            assert_eq!(reply["isError"], true);
            assert!(reply.to_string().contains("PDF decoding timed out"));
            assert_eq!(*detached.lock().unwrap(), ["plugin"]);
        }
    }

    #[test]
    fn pdf_pages_check_ownership_before_waking_or_restoring_the_tab() {
        use super::super::{call, Call, Dispatcher, TAKEN};
        use std::sync::Arc;

        let dispatch: Dispatcher = Arc::new(|cmd| {
            let Call::Agent(cmd) = cmd else {
                panic!("unexpected bridge call")
            };
            match cmd.op {
                Op::PdfOwner => Err(TAKEN.into()),
                op => panic!("{op:?} ran before the ownership check"),
            }
        });
        for (name, pages) in [
            ("read", json!({"page":2})),
            ("read", json!({"page":1,"end_page":3})),
            ("capture", json!({"page":2})),
        ] {
            let mut args = json!({"tab":1,"session":"one"});
            args.as_object_mut()
                .unwrap()
                .extend(pages.as_object().unwrap().clone());
            assert_eq!(
                call(name, &args, &Value::Null, &dispatch).unwrap_err(),
                TAKEN
            );
        }
    }

    #[test]
    fn bundled_modules_are_self_contained_classic_scripts() {
        let script = expression(&json!({"page":2}), true).unwrap();
        for class in [
            "DecodeStream",
            "Lexer",
            "TimeSlotManager",
            "PartialEvaluator",
            "Font",
            "PDFImage",
            "JpegStream",
            "JpxImage",
            "JpxStream",
            "Jbig2Stream",
            "CCITTFaxStream",
            "BrotliStream",
            "PredictorStream",
            "PDFFunction",
            "Pattern",
        ] {
            assert!(
                script.contains(&format!("class {class}{{"))
                    || script.contains(&format!("class {class} extends"))
            );
        }
        for hook in [
            "function prepareComponents(",
            "function getBlockBufferOffset(",
            "static parseImageProperties(",
            "_charToGlyph(",
            "charsToGlyphs(",
            "_sendImgData(",
            "static getSampleArray(",
            "static parseShading(",
            "fontLoader.clear()",
            "filterFactory.destroy()",
        ] {
            assert!(script.contains(hook), "Missing PDF.js hook {hook}");
        }
        assert!(script.contains("globalThis.pdfjsWorker="));
        assert!(script.contains("globalThis.pdfjsLib="));
        assert!(!script.contains("export{"));
        assert!(!script.contains("import.meta.url"));
    }
}
