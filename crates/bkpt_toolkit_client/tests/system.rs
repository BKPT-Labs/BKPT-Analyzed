// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(feature = "test-support")]

use bkpt_toolkit_client::system::run;
use std::path::Path;

#[test]
fn delivers_the_complete_design_and_preserves_early_exit_diagnostics() {
    let engine = Path::new(env!("CARGO_BIN_EXE_bkpt_fake_toolkit"));
    let payload = "0123456789abcdef".repeat(56_251);
    smol::block_on(async {
        let echo = ["echo-design".to_owned()];
        for _ in 0..4 {
            let response = run(engine, &echo, &payload).await.unwrap();
            assert_eq!(response.len(), payload.len());
            assert!(response == payload.as_bytes());
        }
        let error = run(engine, &["reject-design".to_owned()], &payload)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("unsupported design option"),
            "{error}"
        );
    });
}
