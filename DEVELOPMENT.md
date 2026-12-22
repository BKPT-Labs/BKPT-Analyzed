# Build BKPT Analyzed Studio

These instructions build the Studio editor and CLI from this source tree.
Run the commands from the repository root. The build downloads dependencies
on first use. You can build the editor, CLI and shared views from this
checkout without installing BKPT Toolkit or the ViewAlyzer recording engine.

## Choose your source

- **Contributing a change?** Fork and clone
  [BKPT Analyzed](https://github.com/BKPT-Labs/BKPT-Analyzed) and create a
  branch from `main`. You can build directly from the checkout.
- **Rebuilding a release?** Open [Community Edition downloads](https://bkptlabs.com/analyzed#download)
  and expand **Source files**. Choose the **source** archive for your platform
  and verify it against **SHA-256**. Extract it and keep the original archive
  for packaging. The **extras** ZIP contains third-party sources for the
  distribution. You don't need it for an editor build.

## Prerequisites

Install Git, Python 3.11 or newer and rustup. Follow the prerequisite sections
in the upstream guides for
[Windows](docs/src/development/windows.md), [macOS](docs/src/development/macos.md)
or [Linux](docs/src/development/linux.md). Return here for the Analyzed build
commands.

Use a checkout that preserves symbolic links. On Windows, enable symbolic
link support before checkout.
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

### Installing capability catalogs

The full Studio package includes the host's `bkpt-fw` executable with Toolkit.
To try a local pack, enable Toolkit and open **System Graph → Catalogs →
Install from file…**. Check the source, target list and version before
confirming. The same menu lists installed packs and can remove them. Import
a new version with the same catalog ID to replace the previous one. The
Capability catalog tab appears when a project processor matches a target.

The first pack format supports capability discovery and resource allocation.
It contains no firmware tool, SDK or project foundation. Full firmware bundles
and explicit developer configurations retain precedence. To use individual
packs, start without a bundle or tool override. Standalone catalog downloads are pending.

A `.bkptcatalog` file is a ZIP archive with two regular files at its root.
Use stored or deflated entries.

* `architecture.sqlite` is the reviewed output of `bkpt-fw architecture build`.
* `manifest.json` declares integer `schema` 1, a unique route `id` using
  letters, digits, hyphens and underscores, a string `version`, the list of
  exact target IDs in `targets`, and the uncompressed database's `bytes` and
  lowercase hexadecimal `sha256`.

The checksum detects corruption. It cannot establish who published the pack.
Studio asks its bundled tool to open the database and report the targets before
activating it. Engine compatibility depends on the database builder's source
identity. Matching the CLI version alone is insufficient.

For offline integration tests, set `BKPT_CATALOG_PACK_TEST` to an absolute
fixture directory containing the native `bkpt-fw` and the two C5 versions
(`c5-capabilities-5.bkptcatalog` and `c5-capabilities-6.bkptcatalog`) and
`g5-capabilities-3.bkptcatalog`. Run
`cargo test --locked -p bkpt_firmware_client --lib bundle::catalog`.
The Studio prompt test also needs an isolated user profile with
`BKPT_CATALOG_TEST_DATA` set to the parent of Studio's data directory and
the test executable staged beside Toolkit's `resources/bins` directory.

### Unsigned Linux x86_64 AppImage

Use a Linux filesystem for Cargo output on dual-boot machines. Set
`target_dir` in the ignored `build.local.linux.json` file. The build script
chooses this file by host OS. An exported `CARGO_TARGET_DIR` takes precedence.
Run `python3 build_app.py doctor` to confirm the resolved directories.

Install binutils, squashfs-tools and cargo-about 0.8.2. The first package
build downloads the pinned AppImage runtime. Use a clean Git checkout for
the editor or supply the original tarball from outside its extracted tree.

```sh
python3 -B -m unittest script.test_bkpt_linux script.test_build_app script.test_studio_sources
python3 build_app.py dist --editor-only
# From extracted sources
python3 build_app.py dist --editor-only --source-archive ../BKPT-Analyzed-Studio-VERSION-source.tar.gz
```

The output defaults to `dist/linux/current`. Check it with
`sha256sum -c SHA256SUMS` from that directory. The package targets a desktop
with FUSE, graphics drivers and the system libraries of the build distribution.
Set the executable bit with `chmod +x` after downloading.

Use `--editor-only` when building from this repository alone. The full
AppImage also packages separately built tools from the BKPT release
workspace. GDB, toolchains and vendor SDKs stay external.

The full AppImage uses Zenity to offer the ViewAlyzer application and recording
engine separately from Toolkit. Skip either or both. Close all Studio windows
and quit Studio before running `--bkpt-setup` to review both offers or
`--bkpt-setup-viewalyzer` for ViewAlyzer alone. Use `--bkpt-terms` to save
the agreement and `--bkpt-viewalyzer` to open the independent application.
Setup installs ViewAlyzer under `$XDG_DATA_HOME/bkpt/viewalyzer` (default
`~/.local/share/bkpt/viewalyzer`). A new build offers an update. Declining
keeps the installed version. Previous copies remain available to running
processes. With all apps closed, remove only unused `install.*` directories
created by this setup. The `inspection-4` link selects the active copy.
Studio detects that registration on startup. An explicit Tools path wins.

Optional USB setup can also be opened with `--bkpt-setup-usb`. It previews
the USB and hidraw access rules for the entered vendor and product IDs.
After confirmation, polkit authorizes creation of a new file under
`/etc/udev/rules.d`. Existing files are preserved. Reconnect the probe.
To undo this change, remove only the named BKPT rule you created, reload
udev rules and reconnect the probe.

### Apple silicon disk image

Install the Xcode Metal tools and cargo-about 0.8.2. From a clean Git
checkout on Apple silicon, run the editor-only packaging command. The
macOS packager requires the stable identity even for local builds. Installing
this app can replace an existing stable installation.

```sh
python3 build_app.py dist --stable --editor-only
```

For extracted release sources, append `--source-archive` and the path to
the original source archive. Open the disk image in `dist/mac/current`
and drag the app into Applications. The app is ad hoc signed and has no
Apple notarization.

The full distribution also offers optional Toolkit and ViewAlyzer packages.
The ViewAlyzer package installs the app under `~/Applications` and registers
it at `~/Library/Application Support/bkpt/viewalyzer/inspection-4`.

#### Local macOS hardware tests

For hardware-in-the-loop testing with a matching Toolkit package, run
`python3 build_app.py hil --toolkit-package DIR`. Replace `DIR` with the
package directory and provide GDB on PATH. This optional command verifies
the package, builds `debug/BKPT Analyzed HIL.app` with automation and debug
assertions, and prints the runner's `--zed-app` argument. It also rebuilds
the debug binaries. Run `python3 build_app.py build` to restore a standard
debug build. Keep the HIL app local. The command does not install it or
start a hardware test.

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
