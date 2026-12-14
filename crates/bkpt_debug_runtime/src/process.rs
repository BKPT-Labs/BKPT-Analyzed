// SPDX-License-Identifier: GPL-3.0-or-later
use crate::process_scope::ProcessScope;
use bkpt_client::protocol as bkpt_protocol;
use bkpt_client::{operations, *};
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    task::JoinHandle,
    time::timeout,
};

pub struct ProcessExit {
    pub cleanup: Result<Reply<bkpt_protocol::results::Cleanup>>,
    pub exit_code: Option<i32>,
    pub forced: bool,
    pub stderr_tail: String,
    pub processes_released: bool,
}

/// Owns one engine and its OS-contained process tree. Always await shutdown for
/// target cleanup; dropping the owner terminates only that owned tree.
pub struct ProcessClient {
    scope: ProcessScope,
    connection: Option<Connection>,
    child: Option<Child>,
    stderr: Option<JoinHandle<()>>,
    tail: Arc<Mutex<Vec<u8>>>,
    cleanup_timeout: Duration,
}
impl ProcessClient {
    pub async fn spawn(options: ProcessOptions) -> Result<Self> {
        if !options.program.is_absolute()
            || !options.working_directory.is_absolute()
            || options.cleanup_timeout.as_millis() == 0
            || options.cleanup_timeout > Duration::from_secs(60)
            || options
                .program
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("cmd") || s.eq_ignore_ascii_case("bat"))
        {
            return Err(error("process_options", "Use resolved executable/working-directory paths and a cleanup bound of 1..60000 milliseconds", Outcome::NotSent));
        }
        let mut command = Command::new(&options.program);
        command
            .args(["engine", "--stdio"])
            .current_dir(&options.working_directory)
            .envs(options.environment)
            // The engine's licence helper reads ViewAlyzer's state directory. A host
            // that redirects that directory for an embedded view (BKPT Studio) must
            // not redirect the engine's licence lookup with it.
            .env_remove("VIEWALYZER_STATE_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut scope = ProcessScope::new(&mut command)
            .map_err(|e| error("process_scope", e.to_string(), Outcome::NotSent))?;
        let mut child = command
            .spawn()
            .map_err(|e| error("spawn", e.to_string(), Outcome::NotSent))?;
        if let Err(e) = scope.attach(&child) {
            let _ = child.kill().await;
            return Err(error("process_scope", e.to_string(), Outcome::NotSent));
        }
        let input = child.stdin.take().expect("piped stdin");
        let output = child.stdout.take().expect("piped stdout");
        let mut errors = child.stderr.take().expect("piped stderr");
        let tail = Arc::new(Mutex::new(Vec::new()));
        let sink = tail.clone();
        let stderr = tokio::spawn(async move {
            let mut bytes = [0; 4096];
            while let Ok(count) = errors.read(&mut bytes).await {
                if count == 0 {
                    break;
                }
                let mut tail = sink.lock().unwrap();
                tail.extend_from_slice(&bytes[..count]);
                let discard = tail.len().saturating_sub(16_384);
                tail.drain(..discard);
            }
        });
        let connection = match connect(output, input, options.client).await {
            Ok(connection) => connection,
            Err(error) => {
                scope.finish(&mut child, options.cleanup_timeout).await;
                stderr.abort();
                let _ = stderr.await;
                return Err(error);
            }
        };
        Ok(Self {
            scope,
            connection: Some(connection),
            child: Some(child),
            stderr: Some(stderr),
            tail,
            cleanup_timeout: options.cleanup_timeout,
        })
    }
    pub fn connection(&self) -> &Connection {
        self.connection.as_ref().expect("owned connection")
    }
    pub fn connection_mut(&mut self) -> &mut Connection {
        self.connection.as_mut().expect("owned connection")
    }
    pub fn stderr_tail(&self) -> String {
        String::from_utf8_lossy(&self.tail.lock().unwrap()).into_owned()
    }
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    pub async fn shutdown(mut self) -> ProcessExit {
        let connection = self.connection.take().expect("owned connection");
        let cleanup = connection
            .client
            .call::<operations::EngineExit>(
                bkpt_protocol::operations::Close { after: None },
                CallOptions {
                    timeout_ms: Some(self.cleanup_timeout.as_millis() as u64),
                    ..Default::default()
                },
            )
            .await;
        connection.close().await;
        let mut child = self.child.take().expect("owned child");
        let (exit_code, forced, processes_released) =
            self.scope.finish(&mut child, self.cleanup_timeout).await;
        if let Some(mut stderr) = self.stderr.take() {
            if timeout(Duration::from_secs(1), &mut stderr).await.is_err() {
                stderr.abort();
                let _ = stderr.await;
            }
        }
        ProcessExit {
            cleanup,
            exit_code,
            forced,
            stderr_tail: self.stderr_tail(),
            processes_released,
        }
    }
}
impl Drop for ProcessClient {
    fn drop(&mut self) {
        // The scope is released before Child. Its job/group cannot outlive the
        // owner even if the async runtime is shutting down or cleanup times out.
        if let Some(stderr) = self.stderr.take() {
            stderr.abort();
        }
    }
}
fn error(code: &str, message: impl Into<String>, outcome: Outcome) -> Error {
    Error {
        code: code.into(),
        message: message.into(),
        outcome,
        remote: None,
    }
}
