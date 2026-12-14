// SPDX-License-Identifier: GPL-3.0-or-later
use std::{io, mem::size_of, ptr::null_mut};

/// Inspect only the owned group, before its leader is reaped and its ID reusable.
pub(super) fn only_zombies(group: libc::pid_t) -> io::Result<bool> {
    let members = group_members(group)?;
    // Missing the reserved leader means this is not a complete, trusted snapshot.
    if !members.contains(&group) {
        return Ok(false);
    }
    let mut zombies = Vec::with_capacity(members.len());
    for pid in members {
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdshortinfo>() as i32;
        // A nonzero argument includes zombies in the BSD information lookup.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                1,
                &mut info as *mut _ as _,
                size,
            )
        };
        if read == 0 {
            let error = io::Error::last_os_error();
            // A helper can be reaped between the list and the lookup. The
            // leader cannot: its Child is still owned by the shutdown caller.
            if pid != group && error.raw_os_error() == Some(libc::ESRCH) {
                continue;
            }
            return Err(error);
        }
        if read != size {
            return Err(io::Error::other(
                "Incomplete process group member information",
            ));
        }
        if info.pbsi_pid != pid as u32
            || info.pbsi_pgid != group as u32
            || info.pbsi_status != libc::SZOMB
        {
            return Ok(false);
        }
        zombies.push(pid);
    }
    // A member may have forked before becoming a zombie during the lookups.
    // Accept only a complete group made up of the already verified zombies.
    Ok(group_members(group)?
        .iter()
        .all(|pid| zombies.contains(pid)))
}

fn group_members(group: libc::pid_t) -> io::Result<Vec<libc::pid_t>> {
    let capacity = unsafe { libc::proc_listpgrppids(group, null_mut(), 0) };
    if capacity <= 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes = capacity
        .checked_mul(size_of::<libc::pid_t>() as i32)
        .ok_or_else(|| io::Error::other("Process group list exceeds API capacity"))?;
    let mut members = vec![0 as libc::pid_t; capacity as usize];
    let count = unsafe { libc::proc_listpgrppids(group, members.as_mut_ptr().cast(), bytes) };
    if count <= 0 {
        return Err(io::Error::last_os_error());
    }
    if count >= capacity {
        return Err(io::Error::other("Process group list may be truncated"));
    }
    members.truncate(count as usize);
    Ok(members)
}
