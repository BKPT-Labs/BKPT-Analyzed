// SPDX-License-Identifier: GPL-3.0-or-later
use serde_json::json;
use std::io::{BufRead as _, Write as _};
fn main() {
    let path = std::env::current_exe().expect("test executable");
    let mode = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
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
        let response = json!({"id":id,"protocol":protocol,"revision":0,"result":{"kind":"hello","version":"test"},"error":null});
        println!("{response}");
        std::io::stdout().flush().expect("flush");
    }
}
