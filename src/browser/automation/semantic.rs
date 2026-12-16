use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

const SCRIPT: &str = include_str!("semantic.js");

fn isolated_world(steps: &mut Vec<Value>) {
    steps.extend([
        json!({"method":"Page.getFrameTree", "params":{}}),
        json!({"method":"Page.createIsolatedWorld", "params":{
            "frameId":{"$prev":"/frameTree/frame/id"}, "worldName":"herdr.semantic.v1"
        }}),
    ]);
}

fn evaluate(steps: &mut Vec<Value>, args: Value) {
    isolated_world(steps);
    let data = json!(args.to_string());
    steps.push(json!({"method":"Runtime.evaluate", "params":{
        "contextId":{"$prev":"/executionContextId"}, "returnByValue":true, "timeout":2000,
        "expression":format!("({SCRIPT})(JSON.parse({data}))")
    }}));
}

// Local only. The app confirms this exact canonical file before planning; the
// remote worker rejects upload altogether. Never pass the path into JavaScript.
fn upload(steps: &mut Vec<Value>, request: &Value) -> Result<()> {
    let path = string(request, "path")?;
    ensure!(
        std::path::Path::new(path).is_absolute() && !path.contains('\0'),
        "expected absolute file path"
    );
    let reference = string(request, "ref")?;
    isolated_world(steps);
    steps.extend([
        json!({"method":"Runtime.callFunctionOn", "params":{
            "executionContextId":{"$prev":"/executionContextId"}, "functionDeclaration":SCRIPT,
            "arguments":[{"value":{"op":"upload", "ref":reference}}],
            "returnByValue":false, "objectGroup":"herdr-upload"
        }}),
        json!({"method":"DOM.setFileInputFiles", "params":{
            "objectId":{"$prev":"/result/objectId"}, "files":[path]
        }}),
        json!({"method":"Runtime.releaseObjectGroup", "params":{
            "objectGroup":"herdr-upload"
        }}),
    ]);
    Ok(())
}

fn string<'a>(request: &'a Value, key: &str) -> Result<&'a str> {
    let Some(value) = request[key].as_str() else {
        bail!("expected string {key}")
    };
    ensure!(
        value.len() <= 65536 && (key == "value" || !value.is_empty()),
        "invalid {key}"
    );
    Ok(value)
}

fn number(request: &Value, key: &str) -> Result<f64> {
    let Some(value) = request[key].as_f64() else {
        bail!("expected number {key}")
    };
    ensure!(value.abs() <= 1_000_000., "{key} out of range");
    Ok(value)
}

fn mouse(steps: &mut Vec<Value>, request: &Value, op: &str) -> Result<()> {
    let target = if request.get("ref").is_some() || op == "drag" {
        Some(string(request, "ref")?)
    } else {
        None
    };
    let dest = if op == "drag" {
        Some(string(request, "to")?)
    } else {
        None
    };
    let viewport = op == "scroll" && request.get("x").is_none() && request.get("y").is_none();
    let mut dispatch = |kind: &str, reference: Option<&str>, mut params: Value| -> Result<()> {
        // Input commands return {}, so each reference event needs its own lookup.
        if reference.is_some() || viewport {
            evaluate(
                steps,
                json!({"op":"point", "ref":reference, "to":dest,
                "release":kind == "mouseReleased", "wheel":kind == "mouseWheel"}),
            );
            params["x"] = json!({"$prev":"/x"});
            params["y"] = json!({"$prev":"/y"});
        } else {
            params["x"] = json!(number(request, "x")?);
            params["y"] = json!(number(request, "y")?);
        }
        params["type"] = json!(kind);
        steps.push(json!({"method":"Input.dispatchMouseEvent", "params":params}));
        Ok(())
    };
    if op == "scroll" {
        let delta = |key: &str| {
            if request.get(key).is_some() {
                number(request, key)
            } else {
                Ok(0.)
            }
        };
        let (dx, dy) = (delta("dx")?, delta("dy")?);
        ensure!(dx != 0. || dy != 0., "expected dx or dy");
        return dispatch("mouseWheel", target, json!({"deltaX":dx,"deltaY":dy}));
    }
    dispatch("mouseMoved", target, json!({}))?;
    if op == "hover" {
        return Ok(());
    }
    for count in 1..=if op == "dblclick" { 2 } else { 1 } {
        dispatch(
            "mousePressed",
            target,
            json!({"button":"left","buttons":1,"clickCount":count}),
        )?;
        if dest.is_some() {
            dispatch("mouseMoved", dest, json!({"button":"left","buttons":1}))?;
        }
        dispatch(
            "mouseReleased",
            dest.or(target),
            json!({"button":"left","buttons":0,"clickCount":count}),
        )?;
    }
    Ok(())
}

fn press(steps: &mut Vec<Value>, key: &str) -> Result<()> {
    let mut modifiers = 0;
    let mut key = key;
    while let Some((modifier, rest)) = key.split_once('+').filter(|_| key != "+") {
        modifiers |= match modifier.to_ascii_lowercase().as_str() {
            "alt" => 1,
            "ctrl" | "control" => 2,
            "meta" => 4,
            "shift" => 8,
            _ => bail!("unsupported modifier"),
        };
        key = rest;
    }
    if modifiers & 6 != 0 {
        ensure!(
            !matches!(
                key.to_ascii_lowercase().as_str(),
                "c" | "x" | "v" | "insert"
            ),
            "Clipboard shortcuts unavailable"
        );
    }
    ensure!(
        modifiers & 8 == 0 || !matches!(key, "Insert" | "Delete"),
        "Clipboard shortcuts unavailable"
    );
    let key = if key == "Space" { " " } else { key };
    let (code, text) = match key {
        "Backspace" => (8, ""),
        "Tab" => (9, ""),
        "Enter" => (13, "\r"),
        "Escape" => (27, ""),
        " " => (32, " "),
        "PageUp" => (33, ""),
        "PageDown" => (34, ""),
        "End" => (35, ""),
        "Home" => (36, ""),
        "ArrowLeft" => (37, ""),
        "ArrowUp" => (38, ""),
        "ArrowRight" => (39, ""),
        "ArrowDown" => (40, ""),
        "Delete" => (46, ""),
        _ if key.chars().count() == 1 => {
            (key.chars().next().unwrap().to_ascii_uppercase() as u32, key)
        }
        _ => bail!("unsupported key"),
    };
    for kind in ["keyDown", "keyUp"] {
        steps.push(json!({"method":"Input.dispatchKeyEvent", "params":{
            "type":kind, "key":key, "windowsVirtualKeyCode":code, "modifiers":modifiers,
            "text":if kind == "keyDown" && modifiers & 7 == 0 {text} else {""}
        }}));
    }
    Ok(())
}

pub(super) fn plan(request: &Value) -> Result<Value> {
    let mut steps = Vec::new();
    let op = string(request, "op")?;
    match op {
        "snapshot" => evaluate(
            &mut steps,
            json!({"op":op, "annotate":request["annotate"] == true}),
        ),
        "click" | "dblclick" | "hover" | "scroll" | "drag" => mouse(&mut steps, request, op)?,
        "inspect" | "styles" | "text" | "html" | "bounds" | "visible" | "highlight" | "fill"
        | "type" | "press" | "focus" | "select" | "check" => {
            let mut args = json!({"op":op});
            if request.get("ref").is_some() || !matches!(op, "press" | "type") {
                args["ref"] = json!(string(request, "ref")?);
            }
            if op == "select" {
                args["value"] = json!(string(request, "value")?);
            }
            if op == "check" {
                ensure!(
                    request.get("checked").is_none() || request["checked"].is_boolean(),
                    "expected boolean checked"
                );
                args["checked"] = json!(request["checked"] != false);
            }
            if args.get("ref").is_some() {
                evaluate(&mut steps, args);
            }
            if op == "press" {
                press(&mut steps, string(request, "key")?)?;
            }
            if matches!(op, "fill" | "type") {
                let text = string(request, "value")?;
                if op == "fill" && text.is_empty() {
                    press(&mut steps, "Backspace")?;
                } else {
                    steps.push(json!({"method":"Input.insertText", "params":{"text":text}}));
                }
            }
        }
        "upload" => upload(&mut steps, request)?,
        _ => bail!("unsupported semantic operation"),
    }
    Ok(Value::Array(steps))
}

#[cfg(test)]
mod tests {
    use super::plan;
    use serde_json::json;

    #[test]
    fn shortcuts_do_not_type_or_dispatch_clipboard_chords() {
        let plan_steps = plan(&json!({"op":"press","key":"Ctrl+a"})).unwrap();
        assert_eq!(plan_steps[0]["params"]["modifiers"], 2);
        assert_eq!(plan_steps[0]["params"]["text"], "");
        assert!(plan(&json!({"op":"press","key":"Ctrl+v"})).is_err());
    }

    #[test]
    fn snapshot_uses_main_frame_isolated_context() {
        let steps = plan(&json!({"op":"snapshot"})).unwrap();
        assert_eq!(steps[0]["method"], "Page.getFrameTree");
        assert_eq!(steps[1]["method"], "Page.createIsolatedWorld");
        assert_eq!(
            steps[1]["params"]["frameId"]["$prev"],
            "/frameTree/frame/id"
        );
        assert_eq!(steps[2]["method"], "Runtime.evaluate");
        assert_eq!(
            steps[2]["params"]["contextId"]["$prev"],
            "/executionContextId"
        );
        assert_eq!(steps[2]["params"]["returnByValue"], true);
    }

    #[test]
    fn does_not_interpret_user_data_as_steps_or_code() {
        let value = r#"');alert(1);//"#;
        let steps = plan(&json!({"op":"fill", "ref":"field", "value":value})).unwrap();
        assert!(
            !steps[2]["params"]["expression"]
                .as_str()
                .unwrap()
                .contains(value)
        );
        assert_eq!(
            steps[3],
            json!({"method":"Input.insertText", "params":{"text":value}})
        );
        for request in [
            json!({"op":"click","ref":{"$prev":"/x"},"x":1,"y":2}),
            json!({"op":"hover","x":0,"y":{"$prev":"/y"}}),
            json!({"op":"drag","ref":"source"}),
            json!({"op":"upload","ref":"file","path":"relative"}),
            json!({"op":"eval","value":"alert(1)"}),
        ] {
            assert!(plan(&request).is_err());
        }
    }

    #[test]
    fn reference_mouse_events_each_follow_a_point_lookup() {
        let steps = plan(&json!({"op":"dblclick","ref":"btn"})).unwrap();
        let steps = steps.as_array().unwrap();
        let mut counts = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            if step["method"] != "Input.dispatchMouseEvent" {
                continue;
            }
            assert_eq!(steps[index - 1]["method"], "Runtime.evaluate");
            assert_eq!(step["params"]["x"], json!({"$prev":"/x"}));
            if step["params"]["type"] == "mouseReleased" {
                counts.push(step["params"]["clickCount"].clone());
            }
        }
        assert_eq!(counts, vec![json!(1), json!(2)]);
    }

    #[test]
    fn upload_path_goes_only_to_native_file_step() {
        let path = std::env::current_dir().unwrap().join("approved.txt");
        let steps = plan(&json!({"op":"upload","ref":"file","path":path})).unwrap();
        assert_eq!(steps[2]["method"], "Runtime.callFunctionOn");
        assert!(!steps[2].to_string().contains("approved.txt"));
        assert_eq!(
            steps[3],
            json!({"method":"DOM.setFileInputFiles","params":{
                "objectId":{"$prev":"/result/objectId"},"files":[path]
            }})
        );
        assert_eq!(steps[4]["method"], "Runtime.releaseObjectGroup");
    }
}
