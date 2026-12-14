// SPDX-License-Identifier: GPL-3.0-or-later
//! An OS-owned boundary around a gated worker and its descendants.
//! Never enumerate or terminate processes by name, probe serial, or a stale PID.
use std::{io, time::Duration};
use tokio::process::{Child, Command};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "OS lifecycle fixtures run in dedicated test subprocesses"
)]
mod tests;

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::*,
    };

    pub(super) struct Scope(HANDLE);
    // A job handle is kernel-owned, independent of the thread that created it.
    unsafe impl Send for Scope {}
    // Shared references only query the kernel handle; termination needs &mut self.
    unsafe impl Sync for Scope {}
    impl Scope {
        pub fn new(_: &mut Command) -> io::Result<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let scope = Self(handle);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as _,
                    std::mem::size_of_val(&limits) as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(scope)
            }
        }
        pub fn attach(&mut self, child: &Child) -> io::Result<()> {
            // Only the engine handshake has started. No session/discovery request
            // can spawn helpers until this assignment succeeds.
            let handle = child
                .raw_handle()
                .ok_or_else(|| io::Error::other("Engine already exited"))?;
            if unsafe { AssignProcessToJobObject(self.0, handle as _) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        pub fn terminate(&mut self) -> io::Result<()> {
            if unsafe { TerminateJobObject(self.0, 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        pub fn empty(&self) -> io::Result<bool> {
            unsafe {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                if QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as _,
                    std::mem::size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(info.ActiveProcesses == 0)
            }
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    pub(super) struct Scope(Option<libc::pid_t>);
    impl Scope {
        pub fn new(command: &mut Command) -> io::Result<Self> {
            // A separate session also prevents a tool from suspending itself on
            // the IDE's controlling terminal while attempting interactive input.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            Ok(Self(None))
        }
        pub fn attach(&mut self, child: &Child) -> io::Result<()> {
            self.0 = child.id().map(|pid| pid as libc::pid_t);
            self.0
                .ok_or_else(|| io::Error::other("Engine already exited"))?;
            Ok(())
        }
        pub fn terminate(&mut self) -> io::Result<()> {
            if let Some(pid) = self.0.take() {
                if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
                    let error = io::Error::last_os_error();
                    // Darwin skips zombies when signalling a group and returns
                    // EPERM if none remain eligible. Keep the leader unreaped
                    // while verifying the group; a real denial must still fail.
                    #[cfg(target_os = "macos")]
                    if error.raw_os_error() == Some(libc::EPERM) && macos::only_zombies(pid)? {
                        return Ok(());
                    }
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        return Err(error);
                    }
                }
            }
            Ok(())
        }
        pub fn empty(&self) -> io::Result<bool> {
            Ok(self.0.is_none())
        }
        pub fn exited(&self) -> io::Result<bool> {
            let Some(pid) = self.0 else {
                return Ok(true);
            };
            // Observe without reaping: the owned leader's PID remains reserved
            // until the group is terminated, so PID reuse cannot hit a new owner.
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                if libc::waitid(
                    libc::P_PID,
                    pid as _,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(info.si_pid() != 0)
            }
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            if let Err(error) = self.terminate() {
                log::error!("Cannot terminate owned process group: {error}");
            }
        }
    }
}

pub struct ProcessScope(platform::Scope);
impl ProcessScope {
    pub fn new(command: &mut Command) -> io::Result<Self> {
        platform::Scope::new(command).map(Self)
    }
    pub fn attach(&mut self, child: &Child) -> io::Result<()> {
        self.0.attach(child)
    }
    pub fn exited(&self, child: &Child) -> io::Result<bool> {
        #[cfg(unix)]
        {
            let _ = child;
            self.0.exited()
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
                System::Threading::WaitForSingleObject,
            };
            let handle = child
                .raw_handle()
                .ok_or_else(|| io::Error::other("Worker has no process handle"))?;
            match unsafe { WaitForSingleObject(handle as _, 0) } {
                WAIT_FAILED => Err(io::Error::last_os_error()),
                WAIT_OBJECT_0 => Ok(true),
                _ => Ok(false),
            }
        }
    }
    pub async fn finish(
        &mut self,
        child: &mut Child,
        grace: Duration,
    ) -> (Option<i32>, bool, bool) {
        #[cfg(windows)]
        let (status, forced, terminated) = {
            let status = tokio::time::timeout(grace, child.wait())
                .await
                .ok()
                .and_then(Result::ok);
            let forced = status.is_none();
            let terminated = self.0.terminate().is_ok();
            let status = match status {
                Some(status) => Some(status),
                None => tokio::time::timeout(Duration::from_secs(3), child.wait())
                    .await
                    .ok()
                    .and_then(Result::ok),
            };
            (status, forced, terminated)
        };
        #[cfg(unix)]
        let (status, forced, terminated) = {
            let exited = tokio::time::timeout(grace, async {
                loop {
                    if self.0.exited()? {
                        return Ok::<_, io::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .is_ok_and(|result| result.is_ok());
            // Kill helpers while the leader is still reserved, then reap it.
            // Retain termination failure in the report; never retry a group ID
            // after reaping its leader because that ID could have been reused.
            let terminated = self.0.terminate().is_ok();
            if !terminated {
                if let Err(error) = child.start_kill() {
                    log::error!("Cannot terminate owned worker: {error}");
                }
            }
            let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
                .await
                .ok()
                .and_then(Result::ok);
            (status, !exited, terminated)
        };
        let released = terminated
            && status.is_some()
            && tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if self.0.empty()? {
                        return Ok::<_, io::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .is_ok_and(|result| result.is_ok());
        (status.and_then(|s| s.code()), forced, released)
    }
}
