// SPDX-License-Identifier: GPL-3.0-or-later
use serde_json::json;
use std::io::{BufRead as _, Write as _};
fn main() {
    let path = std::env::current_exe().expect("test executable");
    let mode = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut asked = 0;
    let coverage =
        || serde_json::to_value(bkpt_protocol::code::Coverage::default()).expect("coverage");
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("input");
        let request: serde_json::Value = serde_json::from_str(&line).expect("request");
        if mode == "closed" {
            return;
        }
        let id = if mode == "wrong-id" {
            json!(9999)
        } else {
            request["id"].clone()
        };
        let protocol = if mode == "wrong-protocol" {
            999
        } else {
            bkpt_protocol::code::CODE_PROTOCOL_VERSION
        };
        let mut response = json!({"id":id,"protocol":protocol,"revision":0,"result":{"kind":"hello","version":"test"},"error":null});
        if mode == "together" {
            response["result"]["commands"] = json!(["something_new", "reload_many"]);
        }
        let command = &request["command"];
        let refused = |path: &serde_json::Value| path == "away.c" || path == "huge.c";
        match command["op"].as_str() {
            Some("reload_many") if mode == "together" => {
                let paths = command["paths"].as_array().expect("paths");
                asked += 1;
                response["revision"] = json!(asked);
                response["result"] = json!({"kind":"reloaded","coverage":coverage(),"refused":[]});
                if paths.iter().any(|path| path == "huge.c") {
                    response["result"] = json!(null);
                    response["error"] = json!("Graph limit reached");
                } else {
                    let refused = paths.iter().filter(|path| refused(path));
                    let refused: Vec<_> = refused
                        .map(|path| json!({"path":path,"reason":"No"}))
                        .collect();
                    response["result"]["refused"] = json!(refused);
                }
            }
            Some("reload") => {
                asked += 1;
                response["revision"] = json!(asked);
                response["result"] = json!({"kind":"status","coverage":coverage()});
                if refused(&command["path"]) {
                    response["result"] = json!(null);
                    response["error"] = json!("No");
                }
            }
            _ => {}
        }
        println!("{response}");
        std::io::stdout().flush().expect("flush");
    }
}
