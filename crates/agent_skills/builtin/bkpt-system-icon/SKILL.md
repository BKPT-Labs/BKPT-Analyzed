---
name: bkpt-system-icon
description: Draw a layer icon for the BKPT Studio System Graph as a bkpt.system-icon.v1 JSON file in the graph's icons folder, with a preview SVG, in the same minimal style as the built-in icons.
---

## What a layer icon is

System Graph draws every layer as a slanted plane, stacked like sheets. A layer icon is the small line drawing that sits on that plane in the Layer stack and in "Layers inside". You draw it flat, seen from the top, on a 24 by 24 grid. Studio lays it on the plane itself, so every icon gets the same slant, line weight and theme color. Never draw the plane outline and never apply the slant yourself in the icon file.

## The file

Save one JSON file per icon:

```json
{
  "schema": "bkpt.system-icon.v1",
  "name": "Power",
  "strokes": [[[13, 4], [8, 13], [12, 13], [11, 20], [16, 11], [12, 11], [13, 4]]],
  "loops": [],
  "rings": [],
  "dots": []
}
```

- `schema`: always `bkpt.system-icon.v1`.
- `name`: the name shown in the Icon menu, short and in title case.
- `strokes`: open polylines. Each is a list of `[x, y]` points, at least two.
- `loops`: closed outlines. Each is a list of at least three `[x, y]` points; Studio joins the last point back to the first, so do not repeat the first point.
- `rings`: circles as `[cx, cy, r]`. Studio draws them with short segments, so they appear as ellipses on the plane.
- `dots`: small filled marks as `[x, y]`.

There are no colors, widths or fills in the file. Studio ignores fields it does not know, but do not add any.

## Grid, margin and orientation

- Coordinates are numbers from 0 to 24. `[0, 0]` is the top-left of the flat drawing, x grows to the right and y grows downward.
- Keep everything inside 3 to 21 on both axes, rings included (centre plus or minus radius).
- On the plane, the flat drawing is turned: its top edge lands on the upper-right edge of the diamond, its left edge on the upper-left edge, and its top-left corner on the top corner. Prefer shapes that read from any side.

## Style

- Three to eight shapes.
- Straight segments and rings only. No text, no letters or digits, no shading.
- One idea per icon.
- Big, simple forms that still read at 40 pixels wide.
- Centred on the grid.
- Match the built-in icons: power, battery, clock, processor, memory, storage, fpga, sensor, radio, motor, connector, usb, network, display, controls, led, debug, drone and camera.

## Limits Studio enforces

- The file is at most 8 KiB.
- At most 24 shapes in total (keep to eight for the style).
- At most 48 points in one stroke or loop.
- A ring's radius is above 0 and the ring stays inside the grid.
- Every number is finite and from 0 to 24.

## Where to save it

Save it as `icons/<kebab-case-name>.icon.json` in the folder that holds the graph and its view file. The request names that `icons` folder. Create the folder if it does not exist. Use a short kebab-case name such as `water-pump.icon.json`, and do not overwrite an existing icon unless the user asks.

## Check before you report

1. Parse the JSON you wrote.
2. Check that `schema` is exactly `bkpt.system-icon.v1`.
3. Count the shapes (strokes, loops, rings and dots together): three to eight.
4. Check every stroke has at least two points, every loop at least three, and none more than 48.
5. Check every coordinate, and every ring's centre plus and minus its radius, lies from 3 to 21.
6. Check the file is under 8 KiB.

Fix and check again until everything passes.

## Show a preview without Studio

Write `<name>.preview.svg` beside the icon. Map each point with x' = 48 + (x - y) * 1.8 and y' = 6 + (x + y) * 0.9. Use `viewBox="0 0 96 56"`. Draw the plane as a diamond with corners (48,6) (91.2,27.6) (48,49.2) (4.8,27.6), then every stroke and loop as a polyline or polygon through the mapped points, rings as polylines through about 24 mapped points on the circle, and dots as small circles at the mapped point. Use stroke only (`fill="none"`, one stroke color, `stroke-width="1"`), except the dots. The preview file is only for the user to look at; Studio draws from the JSON.

## How the user picks it

Tell the user: open System Graph, select the layer, find Icon in the side panel, choose "Reload icons folder", then choose the new icon from the same menu.
