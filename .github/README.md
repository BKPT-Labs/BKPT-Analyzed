# BKPT Analyzed Studio

BKPT Analyzed Studio is an embedded development environment built on
[Zed](https://github.com/zed-industries/zed). Edit firmware, run your existing
build commands, debug the target and inspect recordings in one workspace.

## Open a firmware project

1. Open the project folder and review its scripts before trusting it.
2. In **Setup > Build**, choose **Run task** to run a command. To keep a command
   in the project, choose **Create tasks.json**. Studio saves tasks in
   `.bkpt/tasks.json` and also reads existing Zed and supported VS Code tasks.
3. For a CMake project, select a preset when available. For a project built by
   a script, keep using that script. Choose the resulting ELF in **Setup > Debug**
   if Studio cannot identify it automatically.
4. Use **Setup > Tools** to configure external executables. Hardware debugging
   and recording analysis require the appropriate tools and services.

## Build from source

Follow the [editor and CLI build guide](../DEVELOPMENT.md). This is a fork
maintained by BKPT. The upstream base is
[Zed v1.31.0](https://github.com/zed-industries/zed/tree/d62d34e7670e83f6972ce583a54530bab66e8d9e).
The [upstream README](../README.md) describes Zed and links to Zed's own downloads.

Studio includes the [ViewAlyzer view sources and artwork](../vendor/viewalyzer/README.md).
BKPT Toolkit and the ViewAlyzer recording engine run as separate programs.

## Licensing

BKPT's editor code is available under [GPL-3.0-or-later](../LICENSE-GPL).
Upstream files retain their notices, including [Apache-2.0](../LICENSE-APACHE)
where marked. The editor's GPL rights are independent of subscriptions to
separately licensed services.
