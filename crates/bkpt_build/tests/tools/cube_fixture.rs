// SPDX-License-Identifier: GPL-3.0-or-later

use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

fn main() {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let context = PathBuf::from(&arguments[1]);
    let config: Value =
        serde_json::from_slice(&fs::read(context.join("cube-fixture.json")).unwrap()).unwrap();
    let mode = config["mode"].as_str().unwrap_or("");
    if mode == "timeout" {
        std::thread::sleep(Duration::from_secs(60));
    }
    if mode == "failure" {
        eprintln!("fixture bundle is unavailable");
        std::process::exit(4);
    }
    if arguments.contains(&"--version".into()) && !arguments.contains(&"--resolve".into()) {
        println!(
            "cube wrapper version: {}\ncube wrapper running on: fixture",
            config["version"].as_str().unwrap_or("0.10.4")
        );
        return;
    }
    if arguments.contains(&"show".into()) {
        if arguments.contains(&"--project".into()) {
            println!("{}", config["project"]);
        } else {
            println!("{}", json!([{"name":"cmake","version":"4.0.1+st.3"}]));
        }
        return;
    }
    if mode == "malformed" {
        println!("some startup text {{}}");
        return;
    }
    let index = arguments
        .iter()
        .position(|argument| argument == "--resolve")
        .unwrap();
    let role = &arguments[index + 1];
    assert_eq!(arguments.len(), index + 3, "unexpected resolution argv");
    assert_eq!(arguments[index + 2], "--version");
    if let Some(index) = arguments.iter().position(|argument| argument == "--with") {
        assert_eq!(
            arguments[index + 1],
            "4.0.1+st.3",
            "exact version must be a separate argv value"
        );
    }
    let path = config[role].as_str().unwrap();
    let mut exported = serde_json::Map::new();
    let parent = PathBuf::from(path).parent().unwrap().to_owned();
    let path_value = std::env::join_paths(
        std::iter::once(parent).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    exported.insert("PATH".into(), json!(path_value.to_string_lossy()));
    if mode == "host-environment" {
        exported.insert("SystemRoot".into(), json!("/different"));
    }
    if mode == "duplicate" {
        exported.insert("Path".into(), json!(path_value.to_string_lossy()));
    }
    if mode == "metadata-change" {
        fs::create_dir_all(context.join(".settings")).unwrap();
        fs::write(context.join(".settings/bundles.store.json"), b"{}").unwrap();
    }
    let count_path = context.join("cube-probe-count");
    let count = fs::read_to_string(&count_path)
        .unwrap_or_default()
        .parse::<u64>()
        .unwrap_or(0)
        + 1;
    fs::write(count_path, count.to_string()).unwrap();
    let version = if mode == "resolution-change" && count > 1 {
        "4.0.1+st.4"
    } else {
        "4.0.1+st.3"
    };
    let command = if mode == "indirection" {
        json!(["cube", role, "--version"])
    } else {
        json!([path, "--version"])
    };
    println!(
        "{}",
        json!({"command":command,"bundle":{"name":role,"version":version},"exported":exported})
    );
}
