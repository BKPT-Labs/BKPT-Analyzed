# Build BKPT Analyzed Studio

These instructions build the Studio editor and CLI from this source tree.
Run the commands from the repository root. The build downloads dependencies
on first use. No sibling BKPT checkout is needed for the commands below.

## Prerequisites

Install Git, Python 3.11 or newer, rustup and the platform dependencies for
[Windows](docs/src/development/windows.md), [macOS](docs/src/development/macos.md)
or [Linux](docs/src/development/linux.md). Use a checkout that preserves
symbolic links. On Windows, enable symbolic link support before checkout.
Use short paths for the source, build directory and Cargo home. A Git
dependency includes deep test fixtures that can exceed Windows path limits.
If necessary, set `$env:CARGO_HOME = 'C:\cargo'` before fetching dependencies.
Keep rustup and the installed build tools on PATH.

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

The editor and CLI build independently of Toolkit and ViewAlyzer. A Windows
installer may offer ViewAlyzer as a separate, optional setup. Studio detects
compatible registered installations. Enable ViewAlyzer under **Views**.
An explicit project path in **Setup > Tools** takes precedence over an IDE
path, which takes precedence over discovery. Removing Studio leaves ViewAlyzer
installed. Editor-only rebuilds and portable ZIPs omit the additional installer.

The editor does not require a proprietary agreement. If a Windows installer
offers Toolkit, choose **Editor only** or skip Toolkit on its license page
to continue without it. ViewAlyzer has its own setup and terms. Canceling
that step leaves Studio installed. A portable archive ending in `-editor.zip`
contains the editor and CLI without either optional product.

### Unsigned Windows x64 installer and portable ZIP

Install Inno Setup 6.5 or newer and run
`cargo install cargo-about --version 0.8.2 --locked`. The first build
downloads public Cargo dependencies and the pinned Microsoft Console package.
Use `python build_app.py doctor` to check the compiler, SDK, CMake, license
generator and installer compiler.

For a source download, compare its SHA-256 with the published digest
before building. Keep the original archive beside the extracted directory.
For example, in PowerShell, starting in the download folder:

```powershell
$archive = (Get-Item .\BKPT-Analyzed-Studio-*-source.tar.gz).FullName
Get-FileHash -Algorithm SHA256 -LiteralPath $archive
tar -xzf $archive
Set-Location BKPT-Analyzed-Studio
python build_app.py dist --editor-only --source-archive $archive
```

Use the exact filename if you have multiple downloads. If Windows cannot
create the license links, enable Developer Mode and extract into a fresh
directory. Full copies of the referenced license texts also work. The
packager checks the extracted files against the archive, reads the commit
ID from its Git archive header and preserves the original archive.

From a clean Git checkout, including a detached release commit, run
`python build_app.py dist --editor-only`. Commit any local modifications
first. Neither standalone route needs private repositories, signing
credentials or a GitHub remote.

Windows packages default to a local candidate with its own settings.
To rebuild the stable edition, add `--stable` to either command. This
uses the same install location and profile as the distributed stable app.
Installing an unsigned rebuild there can replace a signed installation.
Use the default candidate for side-by-side testing. The stable installation
uses `%LOCALAPPDATA%\Programs\BKPT-Analyzed-Studio`, with settings in
`%APPDATA%\BKPT-Analyzed-Studio` and local data and logs in
`%LOCALAPPDATA%\BKPT-Analyzed-Studio`. Uninstalling preserves these profiles.

Both routes default to the release profile. Add `--profile release-fast`
to reduce optimization time. Look under `dist/win/current` for the unsigned
installer, portable ZIP, matching source archive, BUILD-INFO.json and
SHA256SUMS. The ZIP contains SOURCE.txt with the revision and archive digest.
Run `python build_app.py dist --help` for more options. Signed packages
and builds that include Toolkit use the separate release workspace.
