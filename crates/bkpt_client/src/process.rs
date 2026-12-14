// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{operations, *};
use std::{
    collections::BTreeMap,
    path::PathBuf,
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

pub struct ProcessOptions {
    /// Resolve the real executable in the application tool resolver first.
    pub program: PathBuf,
    pub working_directory: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub client: Options,
    pub cleanup_timeout: Duration,
}

pub struct ProcessExit {
    pub cleanup: Result<Reply<bkpt_protocol::results::Cleanup>>,
    pub exit_code: Option<i32>,
    pub forced: bool,
    pub stderr_tail: String,
}

/// Owns exactly one engine child. Call shutdown for reviewable cleanup; dropping
/// the owner closes stdin and grants bounded cleanup before killing a stuck child.
pub struct ProcessClient {
    connection: Option<Connection>,
    child: Option<Child>,
    stderr: Option<JoinHandle<()>>,
    tail: Arc<Mutex<Vec<u8>>>,
    cleanup_timeout: Duration,
}
impl ProcessClient {
    pub async fn spawn(options: ProcessOptions) -> Result<Self> {
        options.client.validate()?;
        if !options.program.is_absolute()
            || !options.working_directory.is_absolute()
            || options.cleanup_timeout.as_millis() == 0
            || options.cleanup_timeout > Duration::from_secs(60)
            || options
                .program
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("cmd") || s.eq_ignore_ascii_case("bat"))
        {
            return Err(Error::new("process_options", "Use resolved executable/working-directory paths and a cleanup bound of 1..60000 milliseconds", Outcome::NotSent));
        }
        let mut command = Command::new(&options.program);
        command
            .args(["engine", "--stdio"])
            .current_dir(&options.working_directory)
            .envs(options.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command
            .spawn()
            .map_err(|e| Error::new("spawn", e.to_string(), Outcome::NotSent))?;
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
                finish_child(&mut child, options.cleanup_timeout).await;
                stderr.abort();
                let _ = stderr.await;
                return Err(error);
            }
        };
        Ok(Self {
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
        let (exit_code, forced) = finish_child(&mut child, self.cleanup_timeout).await;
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
        }
    }
}
impl Drop for ProcessClient {
    fn drop(&mut self) {
        let connection = self.connection.take();
        let child = self.child.take();
        let stderr = self.stderr.take();
        if child.is_none() {
            return;
        }
        let grace = self.cleanup_timeout;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(connection) = connection {
                    connection.close().await;
                }
                if let Some(mut child) = child {
                    finish_child(&mut child, grace).await;
                }
                if let Some(stderr) = stderr {
                    stderr.abort();
                    let _ = stderr.await;
                }
            });
        } else if let Some(stderr) = stderr {
            // Child's kill_on_drop is the last-resort path after runtime teardown.
            stderr.abort();
        }
    }
}
async fn finish_child(child: &mut Child, grace: Duration) -> (Option<i32>, bool) {
    if let Ok(Ok(status)) = timeout(grace, child.wait()).await {
        return (status.code(), false);
    }
    let _ = child.start_kill();
    let status = timeout(Duration::from_secs(3), child.wait()).await;
    (
        status.ok().and_then(|r| r.ok()).and_then(|s| s.code()),
        true,
    )
}
