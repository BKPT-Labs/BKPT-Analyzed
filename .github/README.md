# Breakpoint Analyzed Studio

Breakpoint Analyzed Studio is a modern alternative to VS Code for embedded
engineers. **Your AI agent debugs firmware in the same IDE views you use.**
Watch it set a breakpoint, inspect registers and follow a task through the
RTOS timeline.

**Pass control back and forth** without disconnecting from the target.
Record the session and replay it later, even after the board is powered off.

**Bring your bench into the IDE.** Take measurements from a connected
oscilloscope and extend Analyzed with providers for logic analyzers and
other instruments.

We believe embedded developers should have free access to a fast, responsive
IDE with professional debugging and tracing tools.

Built on [Zed](https://github.com/zed-industries/zed), Analyzed brings firmware
development, hardware debugging, runtime analysis and AI-assisted engineering
together in a native, GPU-accelerated IDE written in Rust. Bring your existing
projects, build scripts and toolchains.

**[Download Community Edition](https://bkptlabs.com/analyzed#download)** ·
[Watch the demo](https://bkptlabs.com/analyzed#demo) ·
[Roadmap](../ROADMAP.md) ·
[Report an issue](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new/choose)

Community Edition is free for Windows, macOS and Linux. BKPT Toolkit and
ViewAlyzer are [separately licensed tools](#what-you-need).

[![Analyzed debugging FreeRTOS on an STM32G474 with source, disassembly, live traces and the task timeline side by side](analyzed.png)](analyzed.png)

## What you can do today

- **Debug across multiple cores.** Inspect registers and call stacks, analyze
  faults and step through source code alongside disassembly.
- **Trace RTOS activity.** Follow task switches, interrupts and timing to see
  when a task blocked and which other tasks ran while it waited.
- **Decode instruction traces.** Reconstruct execution paths with Arm ETM
  or RISC-V N-Trace on supported targets.
- **Work with a simulator.** Connect a supported simulation provider to
  debug firmware without a physical board.
- **Explore system graphs.** See how firmware, processors, peripherals and
  board connections fit together.
- **Keep the evidence.** Record a debug session and revisit stops, commands
  and trace data after you disconnect the board.

## Beyond the chatbot

An AI agent working on embedded firmware should be able to do more than
read your source code. It should be able to set a breakpoint, inspect a
peripheral, capture a trace, measure a signal and show you the evidence
behind its conclusions.

In Analyzed, you and the agent work in the same live debug session.
You can follow each step in the debugger and inspect the results yourself.
**You can take control at any time without disconnecting the probe.**

## Hardware support and roadmap

**STM32 microcontrollers** have the most extensive support today.
Generic Arm support is in development.

The [roadmap](../ROADMAP.md) includes vendor-specific tracing for USB, BLE
and Ethernet stacks, along with AI security and governance controls for
source access, model routing, approvals and audit trails.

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
