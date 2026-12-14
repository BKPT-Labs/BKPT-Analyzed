---
name: firmware-architecture
description: Use when designing, implementing, reviewing, or refactoring embedded firmware, device drivers, RTOS tasks, interrupts, or hardware interfaces. Apply alongside software-architecture.
---

# Firmware architecture

Preserve software architecture principles while respecting hardware, timing, memory, power, and safety constraints. Do not introduce abstraction or runtime overhead without a concrete benefit.

## Boundaries and portability

- Separate application policy, hardware-independent algorithms, device drivers, and MCU/board integration as appropriate. Keep register access, pin assignments, clocks, IRQ setup, and vendor-specific APIs within their owning platform or driver modules.
- Keep device protocols independent of the MCU bus implementation when reuse or testing warrants it. Inject only the capabilities needed, using the simplest suitable mechanism (functions, context structs, interfaces, templates, or traits).
- Make driver instances, configuration, state, initialization order, and peripheral ownership explicit. Avoid hidden shared state and hardware access from unrelated modules. A driver should implement device behavior, not application policy.
- Use compile-time configuration where appropriate. Do not add heap allocation, virtual dispatch, queues, tasks, or copies without considering actual resource and latency costs.

## Execution and correctness

- Give each mutable resource a clear owner and document its execution context. Explicitly define task, ISR, DMA, and thread interactions; use appropriate synchronization and memory ordering.
- Keep ISRs bounded; defer work when latency permits. Never block in an ISR or use non-ISR-safe APIs. Do not assume volatile provides synchronization.
- Define buffer ownership, bounds, alignment, lifetime, and cache/DMA coherency where applicable. Handle timeouts, wraparound, initialization failures, and recovery explicitly.
- Account for worst-case execution time, stack, memory, and scheduling constraints proportional to the risk. Do not claim real-time guarantees without evidence.

## Verification

- Host-test portable logic, protocol handling, and state machines with controllable clocks and fake I/O as needed. Test errors, timeouts, and edge conditions.
- Verify hardware-dependent behavior on the target or in representative simulation/HIL. Host tests do not prove electrical behavior, interrupt timing, or DMA correctness.
- Run the available target build and relevant tests. Inspect resource or timing reports when affected. State what remains unverified rather than assuming the hardware works.

## Final review

Can portable logic run without the target? Who owns each peripheral and buffer? Are concurrency and timing assumptions explicit? Are hardware details contained? Is every added layer worth its cost?
