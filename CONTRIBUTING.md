# Contributing to BKPT Analyzed Studio

You can help by sharing a reproducible bug, improving a build instruction,
testing a board or sending a change to the editor. This is the BKPT fork of
Zed. Use this repository for Analyzed issues and pull requests.

## Report a problem

[Search existing issues](https://github.com/BKPT-Labs/BKPT-Analyzed/issues)
first. If you find the same problem, add the steps or setup that reproduce
it for you. Otherwise, choose a form.

- [Report a bug](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=10_bug_report.yml)
  for unexpected behavior in the editor, builds, debugger or trace views.
- [Report a crash or freeze](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=11_crash_report.yml)
  with the last action you took and whether the target kept running.
- [Request a feature](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=20_feature_request.yml)
  for a workflow or hardware configuration you'd like to see on the [roadmap](ROADMAP.md).

Give the Analyzed version or commit, operating system, expected result,
actual result and shortest sequence that reproduces the issue. Mention
the last working version if you know it. You can skip hardware details
for an editor-only problem.

### What helps us reproduce a hardware issue

| If the problem involves | Include what you know |
| --- | --- |
| Connecting to a target | Board and revision, exact MCU, probe model, onboard or standalone probe, firmware and driver versions, SWD or JTAG speed, reset mode and power source. |
| Multiple cores | Selected core, firmware image for each core and the order in which you attached, halted or resumed them. |
| A build or breakpoint | Build command, toolchain, optimization level, debug symbols, selected ELF and the source line or instruction involved. |
| Trace or replay | RTOS, capture method, recording duration, whether it happens live or during replay and the first affected timestamp or event. |

Public issues and attachments are visible to everyone. Crop screenshots and
review logs before posting. Remove credentials, license details, probe serial
numbers, local paths and confidential data. Recordings, ELF files and memory
dumps can contain firmware or device data. Share a minimal example you have
permission to publish. For private questions, [contact BKPT](https://bkptlabs.com/about#contact).

## Work on the editor

1. Fork this repository and create a branch from `main`. For a larger change,
   describe the proposed behavior in an issue first so we can discuss the scope.
2. Follow the [build guide](DEVELOPMENT.md#compile-and-run). The editor, CLI,
   BKPT clients and [shared ViewAlyzer views](vendor/viewalyzer/README.md)
   build from this checkout. You can work on them without a probe, Toolkit
   binaries or a separate ViewAlyzer checkout.
3. Reproduce the issue and add a focused test where possible. Exercise the
   affected workflow and check the result a user would see. For UI changes,
   check keyboard use and include before and after screenshots when useful.
4. Run the [source checks](DEVELOPMENT.md#verify-the-source-tree) relevant to
   your change. If you changed hardware behavior, distinguish simulated tests,
   recording replay and tests on a physical board.

### Changes to hardware support

Use discovered hardware identifiers and capabilities to select behavior.
Keep device-specific facts in the relevant catalog. A project label, CPU
type or display order alone cannot identify a physical core. For routing
changes, test two cores of the same type, rename their roles and reverse
their display order. Verify that each operation still reaches the right core.

## Send a pull request

Keep the change focused. Link the issue, explain why the fix works and tell
reviewers how to test it. List the checks you ran and any hardware or
platforms you couldn't test. Review the entire diff, including generated or
AI-assisted changes. Avoid committing local settings, recordings or logs.

Use the [pull request template](.github/pull_request_template.md) and include
a release note for user-visible changes. A documentation-only change can use
`- N/A`. Include your test results even when no automatic checks run.

If you intend to contribute to Zed itself, follow the
[upstream contribution guide](https://github.com/zed-industries/zed/blob/main/CONTRIBUTING.md).
