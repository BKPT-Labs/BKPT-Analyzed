// SPDX-License-Identifier: GPL-3.0-or-later

mod process_scope;
mod version;
pub use version::{read_bounded, version_output};
pub use process_scope::ProcessScope;
use std::{io, process::Stdio, time::Duration};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

/// Fields drop in declaration order: terminate the owned scope before Tokio can
/// reap the leader and allow its process-group ID to be reused.
pub struct GatedChild {
    scope: ProcessScope,
    child: Child,
}

impl GatedChild {
    /// Only launch an application-owned worker that waits for stdin before it
    /// can create children. Never pass arbitrary tool commands to this method.
    pub async fn spawn(mut command: Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut scope = ProcessScope::new(&mut command)?;
        let mut child = command.spawn()?;
        if let Err(error) = scope.attach(&child) {
            child.kill().await?;
            return Err(error);
        }
        Ok(Self { scope, child })
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }
    pub fn exited(&self) -> io::Result<bool> {
        self.scope.exited(&self.child)
    }

    /// Consuming cleanup cannot turn an earlier failed termination into a later
    /// success. On Unix, release covers the process group, not escaped daemons.
    pub async fn finish(mut self, grace: Duration) -> (Option<i32>, bool, bool) {
        self.scope.finish(&mut self.child, grace).await
    }
}
