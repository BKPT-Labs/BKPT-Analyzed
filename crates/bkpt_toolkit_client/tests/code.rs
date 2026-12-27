// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(feature = "test-support")]
use bkpt_protocol::code::{Command, Output};
use bkpt_toolkit_client::code::CodeClient;

fn executable(mode: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory
        .path()
        .join(format!("{mode}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_bkpt_fake_code"), &executable).unwrap();
    (directory, executable)
}
#[test]
fn handshake_and_sequential_requests_use_the_same_child() {
    let (_directory, path) = executable("valid");
    smol::block_on(async {
        let mut client = CodeClient::start(&path).await.unwrap();
        assert!(matches!(
            client.request(Command::Hello).await.unwrap().result,
            Some(Output::Hello { .. })
        ));
    });
}
#[test]
fn rejects_wrong_protocol_wrong_id_and_closed_streams() {
    for mode in ["wrong-id", "wrong-protocol", "closed"] {
        let (_directory, path) = executable(mode);
        let error = smol::block_on(CodeClient::start(&path))
            .err()
            .unwrap_or_else(|| panic!("Accepted {mode}"));
        let message = format!("{error:#}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        if mode == "wrong-protocol" {
            assert!(
                message.contains(&format!(
                    "app requires {}, service reports",
                    bkpt_protocol::code::CODE_PROTOCOL_VERSION
                )),
                "{message}"
            );
        }
    }
}

#[test]
fn oversized_local_request_does_not_poison_live_client_and_stop_releases_process() {
    let (_directory, path) = executable("valid");
    smol::block_on(async {
        let mut client = CodeClient::start(&path).await.unwrap();
        let preview = CodeClient::preview(&path).await.unwrap();
        preview.stop().await.unwrap();
        assert!(
            client
                .request(Command::Update {
                    path: "a.c".into(),
                    version: 1,
                    text: Some("\u{1}".repeat(bkpt_protocol::code::MAX_SOURCE_BYTES))
                })
                .await
                .is_err()
        );
        assert!(client.healthy());
        assert!(matches!(
            client.request(Command::Hello).await.unwrap().result,
            Some(Output::Hello { .. })
        ));
        client.stop().await.unwrap();
        std::fs::remove_file(path).unwrap();
    });
}

#[test]
fn files_are_reloaded_together_when_the_service_can_and_else_one_by_one() {
    let paths = || ["a.c", "away.c", "b.c"].map(str::to_owned).to_vec();
    for (mode, requests) in [("together", 1), ("valid", 3)] {
        let (_directory, path) = executable(mode);
        smol::block_on(async {
            let mut client = CodeClient::start(&path).await.unwrap();
            let reloaded = client.reload(paths(), 1).await.unwrap();
            assert_eq!(reloaded.revision, requests, "{mode}");
            assert!(reloaded.coverage.is_some());
            let refused: Vec<_> = reloaded
                .refused
                .iter()
                .map(|file| (file.path.as_str(), file.reason.as_str()))
                .collect();
            assert_eq!(refused, [("away.c", "No")], "{mode}");
        });
    }
    let (_directory, path) = executable("together");
    smol::block_on(async {
        let mut client = CodeClient::start(&path).await.unwrap();
        let reloaded = client
            .reload(vec!["a.c".into(), "huge.c".into()], 1)
            .await
            .unwrap();
        let refused: Vec<_> = reloaded
            .refused
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            refused,
            ["huge.c"],
            "it does not cost the other one its place"
        );
        assert_eq!(reloaded.revision, 3, "both, and then each");
        assert!(reloaded.coverage.is_some() && client.healthy());
    });
}
