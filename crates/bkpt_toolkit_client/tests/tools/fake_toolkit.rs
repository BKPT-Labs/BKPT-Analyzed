// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io::{self, Write as _},
    time::Duration,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments == ["echo-design", "--design", "-"] {
        io::copy(&mut io::stdin().lock(), &mut io::stdout().lock())?;
        return Ok(());
    }
    if arguments == ["reject-design", "--design", "-"] {
        eprintln!("unsupported design option");
        std::process::exit(2);
    }
    if arguments != ["--version"] {
        std::process::exit(9);
    }
    let executable = std::env::current_exe()?;
    let mode = executable
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if mode.starts_with("slow") {
        std::fs::write(executable.with_extension("started"), b"started")?;
        std::thread::sleep(Duration::from_secs(4));
        std::fs::write(executable.with_extension("finished"), b"finished")?;
    } else if mode.starts_with("large-stderr") {
        io::stderr().write_all(&vec![b'x'; 16384])?;
        std::thread::sleep(Duration::from_secs(4));
    } else if mode.starts_with("large") {
        io::stdout().write_all(&vec![b'x'; 16384])?;
        std::thread::sleep(Duration::from_secs(4));
    } else if mode.starts_with("failure") {
        eprintln!("fixture error");
        std::process::exit(7);
    } else if mode.starts_with("wrong") {
        println!("another-tool 1.0");
        return Ok(());
    }
    println!("bkpt 0.1.0");
    Ok(())
}
