# BKPT Analyzed roadmap

[Download Community Edition](https://bkptlabs.com/analyzed#download) ·
[Watch the demo](https://bkptlabs.com/analyzed#demo) ·
[Suggest a feature](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=20_feature_request.yml)

## Where we are today

Analyzed brings firmware editing, build tasks, hardware debugging and trace
views into one IDE. For example, you can stop in a FreeRTOS task, compare
the source with the disassembly and inspect the surrounding task activity
on the timeline. Hardware debugging uses BKPT Toolkit. Capture and replay
use ViewAlyzer. The available trace data depends on the target, probe and
recording setup.

## In progress

**Broader Arm support.** STM32 microcontrollers have the most extensive
support today. We're working on generic Arm support across vendors. If a
board doesn't work as expected, [report the issue](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=10_bug_report.yml)
with the exact MCU, board, probe and connection settings. For multicore
targets, tell us which core and firmware image you selected.

## What's next

| Area | What we're planning |
| --- | --- |
| Vendor and protocol tracing | Correlate activity in Bluetooth Low Energy, USB, Ethernet and neural network stacks with firmware execution. |
| Vendor tools | Run Arm CMSIS-Toolbox, STM32Cube CLI and ESP-IDF workflows from the IDE. |
| Agent isolation | Run agent commands and builds in a separate workspace with controlled file and network access. Keep credentials and probes out of that workspace. |
| AI governance | Let teams control which sources an agent can read, where requests go and which actions need approval. Record the decisions for review. |

Vendor-specific tracing and tooling depend on vendor participation or
sponsorship. Priorities can change. The [product roadmap](https://bkptlabs.com/roadmap#analyzed)
covers the proposed controls in more detail.

## Help set priorities

[Describe a workflow](https://github.com/BKPT-Labs/BKPT-Analyzed/issues/new?template=20_feature_request.yml)
you want to use. A concrete example with your current workaround and a way
to tell whether the improvement works helps us evaluate a request.
