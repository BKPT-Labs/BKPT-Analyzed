---
name: system-architecture
description: Use when designing, extending or reviewing a system above the code, meaning which modules a product needs, hardware and firmware together, how they connect and what each must do. Apply before software-architecture and firmware-architecture, and with bkpt-system-design when suggesting on the System Graph.
---

# System architecture

Design the smallest system that meets the need, and make every module's job and every interface explicit before anything is built. A system design is a set of decisions the engineer owns: propose, give the reason, and leave the choice to them.

## Understand the need first

- Before suggesting structure, know what the system is for in one sentence, what it senses and what it acts on, who or what uses it, and what happens if it fails.
- Ask for the limits that shape everything else: power source and budget, environment, size and cost, required response times, safety or regulatory duties, and what already exists (boards, parts, code) and may not change.
- Ask a few questions at a time, the ones whose answers would change the structure. When the engineer wants to move on, state your assumptions plainly and continue, and mark each as an assumption in the intent it affects.
- Never present an assumption or a guess as a fact about their system.

## Decompose from the outside in

- Start with the system as one box and what it touches: every input, output, supply and user. Then split it into a few modules at one level, and open a module further only when its inside matters to the question.
- Give each module one job, named for what it does, not for a part. If its intent needs "and", consider two modules. If two modules always change together, consider one.
- Keep a level readable: roughly three to seven modules. More than that usually means a missing layer.
- Separate what is decided from what is open. Do not choose parts, vendors, pins or protocols the engineer has not chosen. When a choice matters, name the options and what each costs.
- Decide what belongs in hardware, in firmware and in the mechanical or outside world, and say why where it is not obvious.

## Interfaces are the design

- Every connection states its direction and what it carries: power, an electrical signal, data or a physical quantity. Write the contract in its intent: levels or units, range, rate or timing, protocol, and which side drives.
- Name a point for its role (Level in), not for a pin or a net.
- Supplies, grounds, clocks, resets and the debug connection are interfaces too. No module is left without its supply path, and anything that must be programmed or debugged has a way in.
- Keep interfaces narrow: few points, each with one clear meaning. A module that needs to know another's insides has the wrong boundary.
- Where a signal crosses a voltage domain, a clock domain, an isolation barrier or a boundary of trust, say so on the connection.

## Make it observable and testable

- For each module, say how the engineer would see it working: a point that can be probed, a status it reports or a trace it emits. Suggest probe points on the signals that would explain a failure.
- Prefer a structure where modules can be exercised one at a time: a stimulus going in and an observable result coming out.
- State how the whole system is checked against the need, not only its parts.

## Think about failure early

- For each module and each outside input, one line: what the system does when it fails, is missing or is out of range. Put the required behaviour in the intent of the module that must react.
- Any output that can damage, injure or waste (actuators, heaters, high voltage, radio, stored energy) needs a defined safe state and something independent enough to force it.
- Name single points of failure. Do not add redundancy on your own: say what it would cost and let the engineer decide.
- Give start-up, shut-down, loss of power and loss of communication the same attention as normal operation.

## Keep it as simple as the need

- Add nothing the need does not require. When you add something the engineer did not ask for (a supply, a protection stage, a second sensor), say that you added it and why, so it is easy to discard.
- Prefer reusing what exists to designing something new. Prefer a decision that can be changed later to one that cannot, and flag the ones that cannot.
- Record each decision where it lives: the reason for an element in one line, what it must do in its intent with numbers and units where they exist, and open questions written as open.

## Hand over to the next level

When a module becomes firmware or software, apply `firmware-architecture` and `software-architecture` to its inside. On Studio's System Graph, suggest with `bkpt-system-design`: modules, points and connections as ghosts, the contract in each intent, the reason in each `why`.

## Final review

Is the need stated, with its limits? Does every module have one job, and every connection a direction and a contract? Is everything powered, reachable for debug and observable? Is there an answer for each failure that matters? Did anything appear that the need does not require? Which decisions are still open, and does the engineer know?
