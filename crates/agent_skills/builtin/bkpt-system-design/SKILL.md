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
- Queries leave planned elements out unless you pass `planned: true`. Suggestions are never in query answers; read them with `draft_read`.
