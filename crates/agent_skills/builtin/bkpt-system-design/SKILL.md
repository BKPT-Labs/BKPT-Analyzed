---
name: bkpt-system-design
description: Design a system forward with the engineer in Studio's System Graph edit mode. Suggest modules, points, connections and intent as ghost batches the engineer keeps or discards; plan files and build only when asked.
---

# Design a system with the engineer

Use this skill when the engineer describes a system to design, or when a message carries a line that begins "System Graph edit mode:". Design suggests what should exist, as ghosts the engineer keeps or discards. Mapping records what already exists from its sources as evidence proposals; for that, use `bkpt-system-graph`.

This skill is how to put suggestions on the graph. For what to suggest and what to ask first, apply `system-architecture`.

## Where things stand

1. Read the line that begins "System Graph edit mode:": the design, the open layer and the open suggestion batches, marked yours or another chat's. Read the line that begins "Engineer's System Graph edits:" for what the engineer did since you were last told, in order.
2. With neither line and no graph, call `bkpt_system` `overview`. When no design is open, offer to start one: the engineer presses **Start a design** in System Graph. Do not write a design file to start one.
3. After a context compaction, or when unsure what you suggested, call `draft_list`, then `draft_read` with `batch` for each of yours.

## Suggest in one batch

4. Brainstorm into one ghost batch with `draft_put`: modules each with an intent, their points, connections between points, and intent changes, each item with a one-line `why`. Name items of the batch by `ref` and what the graph holds by occurrence path. Leave `base` out so Studio fills it.
5. Read the reply. Fix an item whose state is `invalid` and put the batch again with a higher revision.
6. When the engineer responds, revise the same batch: the same `id`, a higher `revision`, every item it should still hold. Open another batch only for a separate idea the engineer may keep on its own. At most 4 batches are open on a graph, 64 items and 256 KiB each.

A small batch:

```json
{"id": "pump-1", "revision": 1, "summary": "Drive the pump from the controller.",
 "items": [
  {"kind": "module", "ref": "driver", "why": "The motor needs a driver stage", "parent": {"occurrence": "root"},
   "label": "Motor driver", "intent": "Switches the pump motor from a 3.3 V logic input.",
   "points": [{"ref": "driver-in", "label": "Logic in"}]},
  {"kind": "connection", "ref": "drive", "why": "The controller enables the driver",
   "from": {"occurrence": "root/controller", "contact": "out"}, "to": {"ref": "driver-in"}, "meaning": "wire"}]}
```

## Draw a diagram when asked

A `diagram` item shows a state machine or a flow of code that exists. It is the one item that is about what is there already.

- Suggest one only when the engineer asks, such as "draw the state machine in this file". Never add one on your own.
- Read the file first. Every state and every transition gets `at`: the file relative to the project folder and the line you read it at. Leave out what the code does not have.
- `subject` is the module that the file is linked to. A diagram of a file that is not linked is `preview_only`: say which file the engineer has to link to keep it.
- Before you draw, say in one line what the diagram will be called and on which module it goes, such as: I will draw "Charging" on the Charger module.
- After `draft_put`, the reply lists `diagrams`, each with the `label`, `module` and `layer` that the graph shows. Tell the engineer the name and the place in those words, and that it is in the **Diagrams** list at the top of the System Graph. One with `not_drawn` is not in the graph, for the reason given there. Fix it and put the batch again before you tell the engineer about it.
- When a state is `invalid`, its reason names the state or transition and what is wrong with it. Fix that and put the batch again with a higher revision.
- When a file of an open diagram changed, read it again. The same diagram sent again still counts as drawn from the file before: correct what changed, or say in `why` that you read it again.
- To draw a kept diagram again after its file changed, give its id as `replaces`.
- A diagram holds at most 64 states or steps and 128 transitions. For more, draw one part and say what you left out.

```json
{"id": "charging-1", "revision": 1, "summary": "The states of charging.",
 "items": [
  {"kind": "diagram", "ref": "states", "why": "How charging starts and stops", "subject": {"occurrence": "root/charger"},
   "diagram_kind": "state", "label": "Charging",
   "nodes": [{"id": "idle", "label": "Idle", "role": "initial", "at": {"path": "src/charge.c", "line": 12}},
             {"id": "fault", "label": "Fault", "at": {"path": "src/charge.c", "line": 31}}],
   "edges": [{"id": "trip", "from": "idle", "to": "fault", "label": "over current", "at": {"path": "src/charge.c", "line": 20}}]}]}
```

## What is saved

7. Nothing you put is saved. Never say an element is saved, kept or planned until the edits line says the engineer kept it.
8. After a Keep, the edits line names each kept ref with the occurrence path it became. Refer to it by that path from then on: it is a planned element. Its batch is gone, or open at a higher revision with what was not kept.
9. Keep, Discard, Undo, Mark built and Validated are the engineer's. You have no operation for them, and you may change or clear only your own batches.
10. When a batch needs refresh, the design or links file changed under it. Read it with `draft_read`, plan its items again against the graph now, and put it with a higher revision and no `base`.

## Plan and build only when asked

11. Plan files only when the engineer asks. Build only when the engineer explicitly asks, and load the skills for that step.
12. Once code exists for a kept element, propose `implements` links with `link_add` from what you read. Leave Mark built and Validated to the engineer.

## Limits of this version

- Intent is kept only on elements added by hand. An intent item for an element recorded in the design file is drawn as a preview and cannot be kept; say so when you suggest one.
- A kept diagram is part of the picture in Studio, saved in the view file. `bkpt-system` and the design queries do not see it.
- Queries leave planned elements out unless you pass `planned: true`. Suggestions are never in query answers; read them with `draft_read`.
