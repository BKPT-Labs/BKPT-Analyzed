// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use bkpt_build::cmake::{CLIENT_QUERY_FILE, Membership, Snapshot};
use std::{fs, io::Read as _, path::Path, process::Command};

#[allow(
    clippy::disallowed_methods,
    reason = "This opt-in fixture test runs off the UI thread and invokes only its own disposable build"
)]
fn run(command: &mut Command) -> Result<()> {
    let output = command.output().context("Cannot run fixture build tool")?;
    ensure!(
        output.status.success(),
        "Fixture build failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "Requires explicit BKPT_TEST_CMAKE, BKPT_TEST_NINJA and BKPT_TEST_ARM_GCC; builds disposable synthetic images, never accesses hardware"]
fn inspect_real_dual_image_cmake_build_without_changing_source() -> Result<()> {
    let cmake =
        std::env::var_os("BKPT_TEST_CMAKE").context("Set BKPT_TEST_CMAKE to CMake 3.31+")?;
    let ninja = std::env::var_os("BKPT_TEST_NINJA").context("Set BKPT_TEST_NINJA")?;
    let compiler = std::env::var_os("BKPT_TEST_ARM_GCC").context("Set BKPT_TEST_ARM_GCC")?;
    let temporary = tempfile::Builder::new()
        .prefix("bkpt dual image ")
        .tempdir()?;
    let source = temporary.path().join("source");
    let build = temporary.path().join("build");
    fs::create_dir_all(&source)?;
    let cmake_source = r#"# SPDX-License-Identifier: GPL-3.0-or-later
cmake_minimum_required(VERSION 3.31)
project(DualImageFixture LANGUAGES C)
add_library(common STATIC common.c)
target_compile_options(common PRIVATE -mcpu=cortex-m4 -mthumb)
foreach(core IN ITEMS cm4 cm7)
  add_executable(${core} ${core}.c common.h)
  target_link_libraries(${core} PRIVATE common)
  target_compile_options(${core} PRIVATE -mcpu=cortex-m4 -mthumb)
  target_link_options(${core} PRIVATE -nostdlib -Wl,-e,main)
  set_target_properties(${core} PROPERTIES SUFFIX .elf)
endforeach()
target_compile_options(cm7 PRIVATE -mcpu=cortex-m7)
add_dependencies(cm7 cm4)
"#;
    let inputs = [
        ("CMakeLists.txt", cmake_source),
        (
            "cm4.c",
            "// SPDX-License-Identifier: GPL-3.0-or-later\n#include \"common.h\"\nint main(void) { return shared(); }\n",
        ),
        (
            "cm7.c",
            "// SPDX-License-Identifier: GPL-3.0-or-later\n#include \"common.h\"\nint main(void) { return shared() + 1; }\n",
        ),
        (
            "common.h",
            "// SPDX-License-Identifier: GPL-3.0-or-later\nint shared(void);\n",
        ),
        (
            "common.c",
            "// SPDX-License-Identifier: GPL-3.0-or-later\nint shared(void) { return 7; }\n",
        ),
        (
            "excluded.c",
            "// SPDX-License-Identifier: GPL-3.0-or-later\n#error excluded file must not compile\n",
        ),
    ];
    for (name, contents) in inputs {
        fs::write(source.join(name), contents)?;
    }
    let query = build.join(CLIENT_QUERY_FILE);
    fs::create_dir_all(query.parent().context("query parent")?)?;
    fs::write(query, [])?;
    run(Command::new(&cmake)
        .arg("-S")
        .arg(&source)
        .arg("-B")
        .arg(&build)
        .args([
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Factory",
            "-DCMAKE_SYSTEM_NAME=Generic",
            "-DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY",
        ])
        .arg(format!(
            "-DCMAKE_C_COMPILER={}",
            Path::new(&compiler).to_string_lossy().replace('\\', "/")
        ))
        .arg(format!(
            "-DCMAKE_MAKE_PROGRAM={}",
            Path::new(&ninja).to_string_lossy().replace('\\', "/")
        )))?;
    run(Command::new(&cmake)
        .arg("--build")
        .arg(&build)
        .args(["--target", "cm7"]))?;
    let reply_root = fs::canonicalize(build.join(".cmake/api/v1/reply"))?;
    let indices = fs::read_dir(&reply_root)?
        .filter_map(|entry| match entry {
            Ok(entry) if entry.file_name().to_string_lossy().starts_with("index-") => {
                Some(Ok(entry.path()))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        indices.len() == 1,
        "Fresh fixture must have exactly one index"
    );
    let index = fs::read(indices.first().context("CMake index")?)?;
    let snapshot = Snapshot::read(&index, "Factory", |name, limit| {
        let path = fs::canonicalize(reply_root.join(name))?;
        ensure!(
            path.starts_with(&reply_root),
            "Reply escaped build directory"
        );
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= limit, "Reply exceeded budget");
        Ok(bytes)
    })?;
    let (control, _) = snapshot.executable_artifact("cm7")?;
    let (acquisition, _) = snapshot.executable_artifact("cm4")?;
    ensure!(
        control.artifacts.len() == 1 && acquisition.artifacts.len() == 1,
        "Expected two explicit ELF artifacts"
    );
    for target in [control, acquisition] {
        let artifact = target.artifacts.first().context("artifact")?;
        let path = Path::new(&snapshot.build_root).join(&artifact.path);
        ensure!(
            fs::metadata(&path)?.len() > 0,
            "Missing built artifact {}",
            path.display()
        );
    }
    assert_eq!(
        snapshot.membership(&control.id, "cm7.c")?,
        Membership::Compiled
    );
    assert_eq!(
        snapshot.membership(&control.id, "common.c")?,
        Membership::NotListed
    );
    assert_eq!(
        snapshot.membership(&control.id, "cm4.c")?,
        Membership::NotListed
    );
    assert_eq!(
        snapshot.membership(&control.id, "common.h")?,
        Membership::Listed
    );
    assert_eq!(
        snapshot.membership(&control.id, "excluded.c")?,
        Membership::NotListed
    );
    for (name, contents) in inputs {
        assert_eq!(fs::read(source.join(name))?, contents.as_bytes());
    }
    assert_eq!(fs::read_dir(&source)?.count(), inputs.len());
    Ok(())
}
