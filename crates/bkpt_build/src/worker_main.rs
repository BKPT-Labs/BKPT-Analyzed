// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    bkpt_build::execution::dispatch_worker_mode();
    std::process::exit(bkpt_build::execution::worker_main());
}
