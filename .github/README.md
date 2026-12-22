# BKPT Analyzed Studio

Debug embedded firmware in the same workspace where you write it. Stop at a
breakpoint, compare C source with disassembly and follow the task switches
that led to a fault. With a recording, you can revisit the session after
disconnecting the board.

**[Download Community Edition](https://bkptlabs.com/analyzed#download)** ·
[Watch the demo](https://bkptlabs.com/analyzed#demo) ·
[Roadmap](../ROADMAP.md) ·
[Report an issue](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new/choose)

Community Edition is available for Windows, macOS and Linux.
**STM32 microcontrollers** have the most extensive support today.
Generic Arm support is in development.

## Open a firmware project

1. Open the project folder and review its scripts before trusting it.
2. In **Setup > Build**, choose **Run task** to run a command. To keep a command
   in the project, choose **Create tasks.json**. Studio saves tasks in
   `.bkpt/tasks.json` and also reads existing Zed and supported VS Code tasks.
   For a CMake project, select a preset when available.
3. In **Setup > Tools**, configure the external programs you use. If Studio
   cannot find ViewAlyzer, select its executable here.
4. In **Setup > Debug**, check the probe, target core and ELF file. For a
   multicore project, verify which firmware image belongs to each core
   before starting a session.

## What you need

| Task | Components |
| --- | --- |
| Edit and build firmware | Analyzed and your project's build tools, toolchain and SDK |
| Debug a physical target with BKPT | BKPT Toolkit, a compatible probe and the target board |
| Capture or replay a ViewAlyzer recording | The ViewAlyzer recording engine and a supported capture setup or saved recording |
| Build Analyzed itself | This repository and the [build prerequisites](../DEVELOPMENT.md#prerequisites) |

## Build from source

Toolkit and the ViewAlyzer engine run as separate programs. You can build
the editor and CLI without their binaries or access to other BKPT repositories.
This repository includes the BKPT clients and all four
[ViewAlyzer view crates and their artwork](../vendor/viewalyzer/README.md).

After installing the prerequisites, run this command from the repository
root. Use `python3` if your system requires it.

```sh
python build_app.py build --locked -p zed --bin bkpt-analyzed-studio -p cli --bin cli
```

The [build guide](../DEVELOPMENT.md#compile-and-run) explains how to run
Studio, check dependencies and package the editor.

To rebuild a published version, expand **Source files** on the
[download page](https://bkptlabs.com/analyzed#download) and choose the
**source** archive for your platform. The **extras** ZIP contains additional
third-party sources. You don't need it to compile the editor.

## Contribute

[Report a bug, crash or feature request](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new/choose)
or [contribute a change](../CONTRIBUTING.md). If a problem involves hardware,
include the MCU or development kit, the probe model and whether the probe
is onboard or standalone. Remove sensitive details from logs and screenshots.

## Project and licensing

BKPT, Inc. maintains Analyzed independently. The project started as a fork of
[Zed v1.31.0](https://github.com/zed-industries/zed/tree/d62d34e7670e83f6972ce583a54530bab66e8d9e).

BKPT's editor code is available under [GPL-3.0-or-later](../LICENSE-GPL).
Upstream files retain their notices, including [Apache-2.0](../LICENSE-APACHE)
where marked. The editor's GPL rights are independent of subscriptions to
separately licensed services.
