// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use bkpt_client::{connect, Options};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn negotiated(operations: Vec<Value>) -> Capabilities {
    let (ours, peer) = tokio::io::duplex(p::MAX_MESSAGE_BYTES * 2);
    let (read, write) = tokio::io::split(ours);
    let connecting = tokio::spawn(connect(read, write, Options::default()));
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    let mut hello = p::hello();
    hello["future_metadata"] = json!({"additive":true});
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    write.write_all(format!("{}\n", json!({"id":init["id"],"ok":true,"result":{"initialized":true,"capabilities":operations}})).as_bytes()).await.unwrap();
    let connection = connecting.await.unwrap().unwrap();
    let caps = connection.client.capabilities().clone();
    connection.close().await;
    caps
}

#[tokio::test]
async fn current_contract_negotiates_architectures_boards_and_additive_operations() {
    let mut operations = p::operations();
    let mut future = operations[0].clone();
    future["name"] = json!("future.inspect");
    future["future_metadata"] = json!(true);
    operations.push(future);
    let caps = negotiated(operations).await;
    assert!(caps.supports("future.inspect"));
    for arch in ["cortex-m", "riscv"] {
        require_choice(&caps, "session.open", &["arch"], arch).unwrap();
    }
    let probe = p::ProbeConfig {
        kind: p::ProbeKind::Ftdi,
        serial: "base-serial".into(),
        location: None,
        interface: None,
        protocol: None,
        jtag_chain: None,
        device: None,
        jlink_dir: None,
        speed_khz: None,
        board: Some("fpga-board".into()),
    };
    require_probe(&caps, "session.open", &probe).unwrap();
    require_probe(&caps, "target.scan", &probe).unwrap();
    assert!(
        require_choice(&caps, "session.open", &["probe", "kind"], "cmsis-dap")
            .unwrap_err()
            .contains("cmsis-dap")
    );
}

#[tokio::test]
async fn incompatible_required_architecture_is_refused_before_open() {
    let mut operations = p::operations();
    for op in &mut operations {
        if op["name"] == "session.open" {
            op["arguments"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("arch");
        }
    }
    let caps = negotiated(operations).await;
    let reason = require_choice(&caps, "session.open", &["arch"], "riscv").unwrap_err();
    assert!(reason.contains("arch='riscv'"));
    assert!(reason.contains("update the Toolkit executable"));
}

#[tokio::test]
async fn instruction_recording_requires_the_advertised_config_field() {
    let config: p::DebugConfig = serde_json::from_value(json!({
        "config_schema_version":1,"mode":"attach","on_attach":"halt","after":"run",
        "probe":{"kind":"stlink","serial":"fixture"},"cores":[{"id":"default","cpuid":0x411fc271u32}],
        "recording":{"directory":"recordings","instruction_trace":true}
    })).unwrap();
    require_open(&negotiated(p::operations()).await, &config).unwrap();
    fn remove_field(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.remove("instruction_trace");
                for value in object.values_mut() { remove_field(value); }
            }
            Value::Array(values) => for value in values { remove_field(value); },
            _ => {}
        }
    }
    let mut operations = p::operations();
    for operation in &mut operations { remove_field(operation); }
    let caps = negotiated(operations).await;
    assert!(require_open(&caps, &config).unwrap_err().contains("Setup > Tools > BKPT Tools > Override Toolkit paths"));
    let mut opted_out = config;
    opted_out.recording.as_mut().unwrap().instruction_trace = false;
    require_open(&caps, &opted_out).unwrap();
}

#[tokio::test]
async fn target_refusals_are_core_scoped_and_ntrace_unknown_stays_unknown() {
    let mut state = crate::tests::state().await;
    let mut status = crate::tests::status(0);
    status.result.arch = p::Arch::Riscv;
    status.result.capabilities.report = serde_json::from_value(json!({"target":{},"cores":[{
        "core_id":"ap0", "features":{
            "inspection":{"state":"unsupported","code":"access_denied","reason":"Hart is locked","evidence":"native_readiness","operations":["registers.read","run.step"]},
            "etm":{"state":"unknown","code":"discovery_pending","reason":"N-Trace encoder has not been observed","evidence":"unobserved","operations":["etm.discover"]}
        }
    }]})).unwrap();
    state.status(status).unwrap();
    assert_eq!(state.snapshot().architecture.as_deref(), Some("riscv"));
    let reason = state
        .require_operation(&"control".into(), "registers.read")
        .unwrap_err();
    assert!(reason.contains("Hart is locked (access_denied)"));
    state
        .require_operation(&"worker".into(), "registers.read")
        .unwrap();
    state
        .require_operation(&"control".into(), "etm.discover")
        .unwrap();
    assert!(
        !state
            .control_availability(&"control".into(), &crate::RunAction::StepOver)
            .enabled
    );
    assert!(
        state
            .control_availability(&"worker".into(), &crate::RunAction::StepOver)
            .enabled
    );
    let snapshot = state.snapshot();
    assert_eq!(
        snapshot.target_capabilities.unwrap().cores[0].features["etm"].state,
        p::capabilities::Support::Unknown
    );
    state.new_transport(negotiated(p::operations()).await);
    assert!(state.view.target_capabilities.is_none());
    assert!(state.view.architecture.is_none());
}

#[test]
fn wide_addresses_are_rejected_without_truncation() {
    address_range("memory.read", 0xffff_ffff, 1).unwrap();
    let reason = address_range("memory.read", 0x1_0000_1234, 16).unwrap_err();
    assert!(reason.contains("0x100001234"));
    assert!(reason.contains("32-bit"));
    assert!(address_range("memory.read", u64::MAX, 16).is_err());
    assert!(address_range("memory.read", 0xffff_fff0, 32).is_err());
}
