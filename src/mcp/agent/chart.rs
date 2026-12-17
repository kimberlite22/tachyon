use super::{json, Job, Op, ResultValue, Value};

impl Job<'_> {
    pub(super) fn chart(&self, name: &str, args: &Value) -> ResultValue {
        if args.get("ready").is_some() {
            self.wait_for_view(args, None)
                .map_err(|_| "Requested chart content did not settle")?;
        }
        let hover = name == "chart_hover";
        let project = if hover {
            include_str!("chart-hover.js")
        } else {
            include_str!("chart-points.js")
        };
        let report = if args.get("report").is_some() {
            include_str!("report.js")
        } else {
            "null"
        };
        let expression = format!("({})({args},{project},{report})", include_str!("chart.js"));
        // Never grant transient activation to the site's hover handlers.
        let params = json!({
            "expression":expression, "returnByValue":true, "awaitPromise":true,
            "userGesture":false, "timeout":10000
        });
        Self::eval_result(if hover {
            self.send(Op::OwnedEval(params, None))?
        } else {
            self.cdp("Runtime.evaluate", params)?
        })
    }
}

pub(super) fn check(name: &str, args: &Value) -> Result<(), String> {
    if args.get("selector").is_some() == args.get("element").is_some() {
        return Err("Choose one chart by selector or element".into());
    }
    for key in [
        "selector",
        "element",
        "plot",
        "x_ticks",
        "y_ticks",
        "points",
        "tooltip",
        "tooltip_x",
    ] {
        if args.get(key).is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 512)
        }) {
            return Err(format!("Invalid chart {key}"));
        }
    }
    if name == "chart_hover" {
        let fraction = |v: &Value| v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n));
        if args.get("y").is_some_and(|v| !fraction(v)) {
            return Err("Use y from 0 to 1".into());
        }
        let valid = match (
            args.get("count"),
            args.get("positions"),
            args.get("x_values"),
        ) {
            (Some(n), None, None) => n.as_u64().is_some_and(|n| (1..=32).contains(&n)),
            (None, Some(list), None) => list
                .as_array()
                .is_some_and(|xs| (1..=32).contains(&xs.len()) && xs.iter().all(fraction)),
            (None, None, Some(list)) => list.as_array().is_some_and(|xs| {
                (1..=32).contains(&xs.len())
                    && xs.iter().all(|v| {
                        v.is_number()
                            || v.as_str()
                                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 160)
                    })
            }),
            _ => false,
        };
        if !valid {
            return Err(
                "Choose 1 to 32 samples using count, positions (0 to 1) or x_values".into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn chart_requests_require_one_target_and_a_bounded_sample_plan() {
        for name in ["chart", "chart_hover"] {
            assert!(!catalog::batchable(name));
            for bad in [
                json!({"tab":1}),
                json!({"tab":1,"selector":"#panel","element":"x"}),
                json!({"tab":1,"selector":" "}),
                json!({"tab":1,"selector":"#plot","report":{"filters":""}}),
                json!({"tab":1,"selector":"#plot","ready":{"selector":"#plot","scroll":true}}),
            ] {
                assert!(catalog::validate(name, &bad).is_err());
            }
        }
        assert!(
            catalog::validate("chart", &json!({"tab":1,"element":"a-2","points":"path"})).is_ok()
        );
        for mut plan in [
            json!({}),
            json!({"count":0}),
            json!({"count":33}),
            json!({"count":1,"positions":[0]}),
            json!({"positions":[1.1]}),
            json!({"positions":[]}),
            json!({"positions":[0],"y":-1}),
            json!({"x_values":[null]}),
            json!({"x_values":[" "]}),
            json!({"x_values":vec![1;33]}),
        ] {
            plan["tab"] = json!(1);
            plan["selector"] = json!("svg");
            assert!(catalog::validate("chart_hover", &plan).is_err());
        }
    }

    #[test]
    fn chart_hover_uses_one_unprivileged_script_only_in_an_untouched_owned_tab() {
        for (mine, important) in [(false, false), (true, true), (true, false)] {
            let dispatch: Dispatcher = Arc::new(move |call| {
                let Call::Agent(cmd) = call else { panic!() };
                match cmd.op {
                    Op::Begin(_) | Op::End => Ok(json!({"mine":mine,"important":important})),
                    Op::OwnedEval(params, None) if mine && !important => {
                        assert_eq!(params["userGesture"], false);
                        let script = params["expression"].as_str().unwrap();
                        assert!(script.contains("actual_x"));
                        assert!(!script.contains("scrollIntoView"));
                        Ok(json!({"result":{"value":{"samples":[]}}}))
                    }
                    _ => panic!("unexpected chart input"),
                }
            });
            let args = json!({"tab":1,"session":"a","selector":"svg","x_values":[1,"0:10"]});
            let reply = call("chart_hover", &args, &Value::Null, &dispatch).unwrap();
            assert_eq!(reply["isError"], !mine || important);
            if mine && !important {
                assert_eq!(reply["structuredContent"]["result"]["samples"], json!([]));
            }
        }
    }

    #[test]
    fn takeover_during_readiness_rejects_the_hover_and_ends_the_job() {
        let dispatch: Dispatcher = Arc::new(move |call| {
            let Call::Agent(cmd) = call else { panic!() };
            match cmd.op {
                Op::Begin(_) => Ok(json!({"mine":true, "important":false})),
                Op::Status => Ok(json!({"loaded":true})),
                Op::Cdp(_, params) => {
                    assert!(!params["expression"]
                        .as_str()
                        .unwrap()
                        .contains("dispatchEvent"));
                    Ok(json!({"result":{"value":{"matched":true}}}))
                }
                Op::OwnedEval(_, None) => Err("Tim used the tab".into()),
                Op::End => Ok(json!({"important":true})),
                _ => panic!(),
            }
        });
        let args =
            json!({"tab":1,"session":"a","selector":"svg","count":1,"ready":{"text":"Views"}});
        let reply = call("chart_hover", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(reply["isError"], true);
        let info: Value =
            serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(info["important"], true);
        assert_eq!(info["tool_errors"], json!(["Tim used the tab"]));
    }

    #[test]
    fn chart_snapshot_waits_for_report_and_injects_no_hover_code() {
        let waited = Mutex::new(false);
        let dispatch: Dispatcher = Arc::new(move |call| {
            let Call::Agent(cmd) = call else { panic!() };
            match cmd.op {
                Op::Begin(_) | Op::Status | Op::End => Ok(json!({"loaded":true})),
                Op::Cdp(method, params) if method == "Runtime.evaluate" => {
                    let script = params["expression"].as_str().unwrap();
                    if script.contains("currency_markers") {
                        assert!(*waited.lock().unwrap());
                        assert!(!script.contains("dispatchEvent"));
                        Ok(json!({"result":{"value":{"heading":"Chart"}}}))
                    } else {
                        *waited.lock().unwrap() = true;
                        Ok(json!({"result":{"value":{"matched":true}}}))
                    }
                }
                _ => panic!(),
            }
        });
        let args = json!({"tab":1,"session":"a","selector":"#panel","report":{"date_range":"#dates"},"ready":{"absent":"loading"}});
        let reply = call("chart", &args, &Value::Null, &dispatch).unwrap();
        assert_eq!(reply["structuredContent"]["result"]["heading"], "Chart");
    }
}
