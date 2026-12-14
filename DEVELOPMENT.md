# Build BKPT Analyzed Studio

These instructions build the Studio editor and CLI from this source tree.
Run the commands from the repository root. The build downloads dependencies
on first use. No sibling BKPT checkout is needed for the commands below.

## Prerequisites

Install Git, Python 3.11 or newer, rustup and the platform dependencies for
[Windows](docs/src/development/windows.md), [macOS](docs/src/development/macos.md)
or [Linux](docs/src/development/linux.md). Use a checkout that preserves
symbolic links. On Windows, enable symbolic link support before checkout.

The [toolchain file](rust-toolchain.toml) pins Rust and its components.
On Windows the tested configuration uses Visual Studio 2022 with MSVC 14.44,
Windows SDK 10.0.26100.0 and clang-cl 23.1.4. The build script uses
`vswhere` to find Visual Studio. You can also set `BKPT_VCVARS` to the path
of the Visual Studio environment batch file.

## Compile and run

Use `python3` in place of `python` if needed.

```sh
python build_app.py help build
python build_app.py build --locked -p zed --bin bkpt-analyzed-studio -p cli --bin cli
python build_app.py run --locked -p zed --bin bkpt-analyzed-studio -- /absolute/path/to/project
```

Replace the last argument with the path to your project. Selecting the
packages explicitly skips staging external tools. The default output folder
is `target/<os>-<machine>/debug`. If you set `CARGO_TARGET_DIR`, look under
its `debug` directory instead. To build optimized binaries, add `--release`
to the build command. Run the editor from the source root so it can find
its development assets.

## Verify the source tree

```sh
cargo metadata --locked --no-deps --format-version 1 | python script/check-bkpt-boundary.py
python -B script/test_build_app.py
python -B script/test_studio_sources.py
```

Cargo uses the four [ViewAlyzer crates and their artwork](vendor/viewalyzer/README.md)
in this tree. The dependency check validates their paths, licenses and allowed
dependencies. Test fixtures use temporary local Git repositories.

## Packaging

The editor and CLI build does not include the separate Toolkit or ViewAlyzer
services. Configure installed tools in **Setup > Tools**. Some debugging and
recording features require those services.

The [Windows packaging script](script/package-bkpt-windows.py) builds an
installer and portable ZIP. Run `python build_app.py dist --help` for options.
Packaging currently requires Windows x64, Inno Setup 6.5 or newer and
additional release inputs checked by [studio_sources.py](studio_sources.py).
A standalone source checkout is sufficient for the editor build above.
