---
name: software-architecture
description: Use when designing, implementing, extending, reviewing, or refactoring software. Preserve modularity, simplicity, testability, and clear dependency boundaries.
---

# Software architecture

Optimize for the next change, not just the current task. Prefer the simplest design that preserves the system's invariants and boundaries.

## Design rules

- Understand the existing architecture and conventions before modifying it. Reuse existing capabilities before creating new ones.
- Group code by cohesive responsibility and reason for change. Prefer deep modules: small public interfaces hiding substantial implementation detail.
- Keep dependencies explicit, directed, and acyclic between architectural modules. Depend on stable contracts across boundaries when substitution or isolation is needed.
- Separate business logic from I/O, persistence, frameworks, and orchestration. Keep state, resource ownership, and lifetimes explicit. Avoid hidden mutable global state.
- Prefer composition and concrete implementations. Extract abstractions when they resolve actual duplication, isolate volatility, or provide a necessary test seam. Do not build speculative frameworks or generic managers.
- Keep interfaces narrow, intentional, and difficult to misuse. Define inputs, outputs, errors, and invariants. Do not expose private representation or require callers to coordinate internal details.
- Localize changes. A new implementation or feature should not require unrelated modules to change. Avoid duplicating logic, but do not merge unrelated concepts merely because their code looks similar.

## Implementation and verification

- For architectural changes, identify affected modules, ownership, dependency direction, and test seams before coding. For routine changes, skip formal planning.
- Test observable behavior through stable interfaces, including failures and boundary cases. Isolate nondeterministic or external dependencies when useful. Avoid tests coupled to private implementation details.
- Preserve existing behavior during refactoring. Run relevant tests, builds, and static checks; report anything not verified.
- For new or changed architectural boundaries, verify actual source/build dependencies against the intended design. Use existing automated dependency checks; add lightweight enforcement for important, recurring constraints when justified. Do not mistake a hand-drawn diagram for evidence.

## Final review

Can a caller use this without knowing its internals? Can it be tested in isolation where appropriate? Is ownership clear? Is the change localized? Did any dependency cycle or unnecessary abstraction appear? If so, simplify before finishing.
