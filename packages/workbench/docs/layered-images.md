# Layered images

A layered image is a JSON file that describes a canvas and the layers on it:
photos, colours, text and shapes. Workbench draws it into a flat image, or
shows it [on the canvas](#see-it-on-the-canvas) as a page. The file stays
editable, so changing a title or swapping a photo means changing one layer
and drawing it again.

Use it for covers, banners, social cards and other pictures you revise often.
One file can also hold
[several artboards](#keep-several-artboards-in-one-file), such as a cover in
each of its sizes. When it has to travel with its photos and fonts, keep it as
[a folder or one archive file](#keep-it-in-a-folder-or-send-it-as-one-file).
Workbench can [change its layers](#change-layers) for you, and
[undo](#undo-redo-and-compare-versions) what it changed. A layered image can
also list [the files it ships](#export-the-files-a-layered-image-ships), so
one command writes them all.

## Draw your first cover

Save this as `covers/night-drive.json`, next to a photo named `road.jpg`:

```json
{
  "canvas": { "width": 1200, "height": 1200, "colour": "#101820" },
  "layers": [
    {
      "id": "photo",
      "opacity": 0.8,
      "image": { "file": "road.jpg", "width": 1200, "height": 1200 }
    },
    {
      "id": "band",
      "y": 840,
      "blend": "multiply",
      "shape": {
        "rectangle": { "width": 1200, "height": 360 },
        "colour": "#1b3a6b"
      }
    },
    {
      "id": "title",
      "x": 600,
      "y": 1000,
      "anchor": "center",
      "text": {
        "content": "Night drive",
        "font": "Helvetica Neue",
        "weight": 700,
        "size": 140,
        "colour": "#ffffff"
      }
    }
  ]
}
```

Then draw it:

```sh
workbench image compose covers/night-drive.json --out covers/night-drive.png
```

Agents use the `image_compose` tool with the same file. The result shows a
preview, the box of each layer in canvas pixels, and notes about things to
check, such as text that runs past the canvas edge.

To revise the cover, edit the file, or [change its layers](#change-layers)
with a command, and run `image compose` again with `--replace`.

## See it on the canvas

A layered image can also be a page of your project, shown on the
[canvas](canvas.md) beside your HTML pages. Workbench then draws it for you:
the artboard follows the file as you save it and stays sharp however far you
zoom in. A page like this is called a layered image page.

1. Give the file a name that ends in `.design.json`, such as
   `covers/night-drive.design.json`. The ending is how Workbench tells a
   layered image from any other JSON file. A
   [folder or an archive](#keep-it-in-a-folder-or-send-it-as-one-file) named
   `night-drive.design` or `night-drive.design.zip` is a page the same way.
2. List it as a page in `workbench.yaml`:

   ```yaml
   collections:
     - name: Covers
       icon: image
       items:
         - label: Night drive
           src: covers/night-drive.design.json
   ```

3. Select **Night drive** in the sidebar.

The artboard appears at the size of the file's `canvas`, 1200 × 1200 here.
On the canvas, one unit of the file is one CSS pixel at 100% zoom, the same
measure as an HTML page's artboard. A file with several artboards shows
[each of them as an artboard](#show-a-file-with-several-artboards).

What to expect:

- **Zoom.** Workbench draws the part of the image you are looking at, at the
  zoom you are looking at it. Text and shapes stay sharp at every level. A
  photo shows its own pixels, so it softens only once you zoom past what the
  photo file holds.
- **Saving.** Save the file, or a photo or font it names, and the artboard
  updates. What was drawn stays in place until the new drawing arrives.
- **Mistakes.** If the file can't be drawn, the artboard's label says why,
  naming the layer at fault as `image compose` does. Fix the file and the
  image comes back.
- **Size.** A layered image is its own size, so the size switcher is
  unavailable while its page shows, and the page's `sizes` are not used. To
  change the artboard, change `canvas.width` and `canvas.height`, or the
  artboard's `width` and `height` in a file with pages.
- **Colour.** The canvas shows sRGB. A file in
  [Display P3](#work-in-display-p3) is shown with its colours brought to
  sRGB; the pictures you save from it keep Display P3.
- **Files.** On the canvas, the photos and fonts the file names must be
  inside the project folder: a name that leads out of it, such as
  `../photo.png` from the project's top folder, is refused. Workbench goes by
  the name as written, so a link inside the project is followed.
  `image compose` and `image pack` read files wherever they are.

Limits of a layered image page:

- An artboard is at most 8,192 units on a side. `image compose` still draws a
  larger file.
- You [select layers](#select-layers-on-the-canvas) on it, and change them in
  the file or with `image layer edit`: nothing is dragged or edited on the
  canvas.
- It takes no annotations. `scenarios` listed for it in `workbench.yaml`
  don't change what it shows, and a file with pages lists
  [its own pages](#show-a-file-with-several-artboards) in their place.
- The page tools for agents, such as `page_screenshot`, render HTML pages in
  a browser and refuse a layered image page. For its picture, use
  `image_compose` with the same file; the refusal names it, with the
  artboard when the page shows one of several.
- A [design-system export](design-system-export.md) has no reference
  screenshot of it.

**Open on its own**, in the top bar, opens the page's picture as a PNG, drawn
from the file as it is at that moment.

### Show a file with several artboards

A file with [pages](#keep-several-artboards-in-one-file) shows one of its
pages at a time, with every artboard of that page on the canvas. Take the
campaign file from that section, listed as a page:

```yaml
- label: Launch
  src: covers/launch.design.json
```

Select **Launch** in the sidebar. The canvas shows **Square post** and
**Link preview** together, each at its own `width` and `height`, in the
order the file writes them. Artboards stand side by side while they fit in
a row 1,600 units wide, and the next one starts a row below. These two are
1,200 wide each, so **Link preview** is below **Square post**.

- **Each artboard is labelled** with the page's label and its own `name`,
  such as **Launch / Link preview**. An artboard without a name is labelled
  from its `id`. A name written over several lines is shown on one.
- **A file with several pages opens like a folder.** The sidebar lists its
  pages under **Launch**, by `name`, as it lists an HTML page's
  [scenarios](configuration.md#scenarios). Select one to see its artboards.
  Selecting **Launch** itself shows the first page. A file with one page has
  nothing to choose, so the sidebar shows only the page.
- **Saving redraws what changed.** An edit to one artboard redraws that
  artboard and leaves the others as they are. When you add, remove, rename,
  resize or reorder an artboard, the sidebar and the canvas follow the file
  a moment after the save. The artboards that are still on the page stay,
  with the layers selected on them, in the file's new order.
- **Renaming a page.** A page's new `name` shows in the sidebar a moment
  after the save, and on its artboards' labels the next time you select the
  page. When you change the `id` of the page that is showing, the canvas
  goes to the file's first page.
- **A problem in one artboard stays there.** An artboard that names a
  missing photo, or is over 8,192 on a side, says so on its label while the
  page's other artboards are drawn. A mistake in the file itself, such as
  two layers with one id, shows on every artboard until it is fixed.
- **Open on its own** opens the picture of the first artboard of the page
  that is showing.

Two rules decide what is listed:

- **Ids that fit in an address.** A page or an artboard is listed when its
  `id` is kebab-case, such as `link-preview`: lowercase letters and digits,
  in words joined by hyphens, starting with a letter, and at most 100
  characters. The [problems list](configuration.md#how-problems-are-reported)
  names the ones that are left out. `image compose` and the other image
  commands take any id, so you can give such an artboard a new `id` with
  [`set`, or a page with `set-page`](#the-artboard-and-page-operations).
- **32 artboards to a page.** The canvas shows the first 32 artboards of a
  page that it can list, and the problems list names a page that has more.
  Move the others to a page of their own with `reorder`.

A page without artboards is not listed. A file with no artboard the canvas
can list is shown as a file with one `canvas` is: its first artboard alone.

Agents name an artboard of the file as they name any page's: `view_set`
takes the file's page as the target's `scenario` and the artboard as its
`artboard`. `config_show` with the page lists both.

```sh
workbench config show --page covers/launch.design.json --json
workbench view set covers/launch.design.json --scenario launch --artboard wide
```

`view set` replaces the selected artboard with that one, at the artboard's
own size. The sidebar then goes to the artboard's page, and the page's other
artboards open beside it, with the one you named still selected. When the
canvas already shows that artboard, `view set` selects it where it is.
Without `--artboard` it shows the page's first artboard, and
without `--scenario` the file's first page. An artboard is named together
with the page that has it, unless that is the first page.

### Select layers on the canvas

Selecting a layer is how you and an agent point at the same thing. Select
the badge on the canvas and ask for "this" to be moved; or have the agent
select what it is about to change, so you see it before it does.

To select a layer yourself, select the page's artboard, then click the layer.
An outline in the accent colour shows what is selected.

| To | Do this |
| --- | --- |
| Select a layer | Click it |
| Add a layer to the selection, or take it out | Shift + click it |
| Select nothing | Click a part of the artboard with no layer, or press Escape |

- A click selects the topmost layer under the pointer, inside any group it
  is in. It goes by the layer's box, as
  [`image layer list --at`](#list-an-artboards-layers) does, so a click just
  outside a circle's edge still selects the circle.
- A click passes over [locked layers](#locked-layers) and the layers of a
  locked group, and selects what is under them.
- A hidden layer can be selected by an agent and shows no outline.
- The selection follows the file. After an edit the outline moves with its
  layer, and a layer that was removed leaves the selection.
- One artboard holds up to 100 selected layers.

**Copy reference** and the view agents read name the selected layers, so an
agent asked about "the selected layer" knows which one you mean:

```sh
workbench view show --json
```

```json
{
  "id": "board-1",
  "target": { "page": "covers/night-drive.design.json" },
  "image": {
    "file": "/Users/dev/Code/acme/example-app/covers/night-drive.design.json",
    "selected": [{ "id": "badge", "kind": "shape", "name": "Badge" }]
  }
}
```

That is one artboard of the result, shortened. `image.file` is the file to
give `image layer show`, `image layer edit` and the other image commands,
and `image.selected` lists the layers in the order they were selected, each
with its `id`, its `kind` and its `name` when it has one. `selected` is empty
when nothing is selected, and `file` is left out while the page's space is
not running.

An agent selects layers with `view_set` and `layers`, or on the command line
with `--layer`, once for each:

```sh
workbench view set covers/night-drive.design.json --layer badge --layer title
```

The canvas shows the page with exactly those layers selected, in that order.
An agent can name any layer of the artboard, including a group, a hidden
layer and a locked one. An id the artboard doesn't have fails with
`invalid_target` and names the id, and the page is then shown with nothing
selected. The canvas reads the file again a moment after each save, so a
layer added an instant ago may not be there yet.
`view set` without `--layer` also shows the page with nothing
selected, so pass the layers every time you want them selected. If it
answers `manager_upgrade_required`, an earlier version of Workbench is still
running for the project: run `workbench manager stop` and try again.

The selection belongs to the canvas you are looking at. It is not saved in
the file, and it starts empty when the canvas is reloaded.

In a file with [several artboards](#show-a-file-with-several-artboards),
each artboard on the canvas has a selection of its own layers. Its `target`
names the `artboard`, with the `scenario` unless that is the file's first
page, and its `image` names the `artboard` to give the image commands beside
the `file`:

```json
{
  "id": "board-2",
  "target": { "page": "covers/launch.design.json", "artboard": "wide" },
  "image": {
    "file": "/Users/dev/Code/acme/example-app/covers/launch.design.json",
    "artboard": "wide",
    "selected": [{ "id": "wide-photo", "kind": "image" }]
  }
}
```

To select layers of one artboard, name it:

```sh
workbench view set covers/launch.design.json --artboard wide --layer wide-photo
```

## Layers

`layers` runs from bottom to top: a later layer covers an earlier one. Move an
entry in the list to change the order.

Each layer has an `id` of its own and exactly one of `image`, `colour`, `text`,
`shape` or `layers` (a group). These fields place it and mix it with the
layers below:

| Field | Meaning | Default |
| --- | --- | --- |
| `x`, `y` | Where the layer goes, in canvas pixels from the top left | `0` |
| `anchor` | The point of the layer placed at `x`, `y`: `top-left`, `top`, `top-right`, `left`, `center`, `right`, `bottom-left`, `bottom`, `bottom-right` | `top-left` |
| `scale` | Size multiplier, from the anchor | `1` |
| `rotate` | Degrees clockwise about the layer's centre, any angle | `0` |
| `opacity` | From 0 to 1 | `1` |
| `blend` | How colours mix with the layers below | `normal` |
| `hidden` | `true` keeps the layer in the file without drawing it | `false` |
| `clip` | A shape, text, image or group that cuts the layer, or [fades it or cuts a hole in it](#fade-a-layer-or-cut-a-hole-in-it) | none |

`blend` takes the CSS blend modes: `normal`, `multiply`, `screen`, `overlay`,
`darken`, `lighten`, `color-dodge`, `color-burn`, `hard-light`, `soft-light`,
`difference`, `exclusion`, `hue`, `saturation`, `color` and `luminosity`.

Colours are `#rrggbb`, `#rrggbbaa` or `transparent`.

A file that says `"version": 2` at its top can also use these:

| Field | Meaning | Default |
| --- | --- | --- |
| `scale` | Two numbers, `[across, down]`, scale each side by its own amount | both sides alike |
| `skew` | `[x, y]` in degrees, each from -89 to 89. The first leans the layer sideways, the second up or down, as CSS `skew()` does. Two angles that together flatten the layer to a line, such as `[45, 45]` or `[30, 60]`, are an error | none |
| `flip` | `horizontal`, `vertical` or `both` mirrors the layer | none |
| `origin` | The point the layer rotates, skews and flips about: one of the `anchor` names, or `[across, down]` as shares of its box, so `[0, 0]` is its top left corner and `[1, 1]` its bottom right. It changes nothing on a layer that does none of the three | `center` |
| `name` | What you call the layer, up to 200 characters. The `id` stays its address | none |
| `shadow`, `inner_shadow`, `blur` | [Shadows under and inside the layer, and a blur](#add-shadows-and-blur) | none |
| `locked` | `true` marks a layer that should stay as it is. It draws like any layer, and [`image layer edit`](#locked-layers) refuses to change it until it is unlocked | `false` |
| `export` | The files [`image export`](#export-the-files-a-layered-image-ships) writes of this layer alone. It changes nothing about how the layer draws | none |

A layer is scaled first, from its anchor, then flipped, skewed and rotated
about its origin. This layer is a parallelogram that leans to the right, twice
as wide as it is tall:

```json
{
  "id": "ribbon",
  "name": "Sale ribbon",
  "x": 600,
  "y": 200,
  "anchor": "center",
  "scale": [2, 1],
  "skew": [-20, 0],
  "shape": { "rectangle": { "width": 200, "height": 200 }, "colour": "#ffcc00" }
}
```

To swing a layer round one of its corners, as a clock hand turns, name that
corner: `"origin": "bottom-left"` with `"rotate": 30`.

### Images

```json
{
  "id": "portrait",
  "x": 80,
  "y": 80,
  "image": {
    "file": "portrait.jpg",
    "steps": [{ "crop": { "x": 200, "y": 0, "width": 1600, "height": 1600 } }],
    "width": 500,
    "height": 500,
    "fit": "cover"
  }
}
```

`file` is relative to the layered image's folder. `steps` are the
[edit steps](agent-tools.md#inspect-and-edit-images) of `image_edit`, run on a
copy of the image before it is placed; the files that `mask` and `blend` steps
name resolve from the same folder. Use them to
[give one photo a look](agent-tools.md#give-a-photo-a-look), such as a duotone,
blur or film grain, without changing the other layers. Steps run before the
photo is scaled into its box, so start with a `resize` step to the box's size
when a blur or grain should have an exact size on the canvas.

To put a person in front of the title, add the photo twice: once below the
title, and once above it with a
[`cut_out` step](agent-tools.md#cut-out-a-subject).

Without `width` and `height` the image has its own size, and with one of them
it keeps its ratio. With both, `fit` decides: `cover` fills the box and cuts
what is outside, `contain` shows the whole image inside it, and `stretch`
changes its ratio. The original file never changes.

### Colour

```json
{ "id": "tint", "blend": "color", "opacity": 0.6, "colour": "#1b3a6b" }
```

A colour layer fills the whole canvas, or its artboard. To place a block of
colour, use a rectangle.

### Text

| Field | Meaning | Default |
| --- | --- | --- |
| `content` | The words; `\n` starts a new line | required |
| `font` | A font family's name | required |
| `size` | Pixels per em, at least 1 | required |
| `weight` | 1 to 1000, usually 100 to 900 | `400` |
| `italic` | `true` for italic | `false` |
| `colour` | One fill of one colour | black |
| `fill` | What fills the letters: a colour, a gradient or a list of them, as for [a shape](#fills-and-strokes) | the `colour` |
| `stroke` | A line along the letters' edges, `{ "colour": "#000000", "width": 4 }`, or [a list of them](#fills-and-strokes) | none |
| `width` | The width lines wrap at | no wrapping |
| `align` | `left`, `center` or `right` | `left` |
| `line_height` | A multiple of `size`, from 0.1 to 10 | `1.2` |
| `letter_spacing` | Extra space between characters, in ems | `0` |

Workbench uses the fonts installed on your computer. To give the same result
on every computer, keep the font files with the cover and list them in
`fonts`. They replace installed fonts of the same name:

```json
{
  "canvas": { "width": 1200, "height": 630 },
  "fonts": ["fonts/AcmeSans-Bold.ttf"],
  "layers": []
}
```

A font that can't be found is an error, never a silent substitute. When a font
lacks the weight, Workbench uses its nearest one, and when it lacks some
characters, Workbench draws them in another font. The notes say so in both
cases. Characters without an outline, such as colour emoji, are not drawn and
are noted too.

### Shapes

A shape is one figure with a `colour`, a `stroke` or both:

```json
[
  { "id": "card", "x": 40, "y": 40, "shape": { "rectangle": { "width": 400, "height": 240, "radius": 24 }, "colour": "#ffffff" } },
  { "id": "ring", "x": 600, "y": 600, "anchor": "center", "shape": { "ellipse": { "width": 300, "height": 300 }, "stroke": { "colour": "#ffcc00", "width": 12 } } },
  { "id": "wave", "y": 900, "shape": { "path": "M0 60 Q300 0 600 60 T1200 60 V300 H0 Z", "colour": "#1b3a6b" } }
]
```

| Figure | Fields | Draws |
| --- | --- | --- |
| `rectangle` | `width`, `height`, `radius` | A box, with rounded corners when you give a `radius` |
| `ellipse` | `width`, `height`, and `start`, `sweep`, `inner` for a part of it | An ellipse, a slice of one or a ring |
| `path` | SVG path data | Any outline |
| `line` | `to` | A straight line |
| `polygon` | `width`, `height`, `sides`, `radius` | A triangle, a hexagon and so on |
| `star` | `width`, `height`, `points`, `inner`, `radius` | A star |

A shape has exactly one of them. A `path` and a `line` keep their own
coordinates, offset by `x` and `y`, unless you give an `anchor`.
[Fills and strokes](#fills-and-strokes) has gradients, several fills, and
dashed, inside and outside lines.

A `rectangle`, an `ellipse` and a `path` work in every file. The rest of
this section needs `"version": 2` at the top of the file.

#### Round each corner

`radius` is one number for all four corners, or four numbers: top left, top
right, bottom right and bottom left.

```json
{ "id": "tab", "shape": { "rectangle": { "width": 240, "height": 64, "radius": [16, 16, 0, 0] }, "colour": "#1b3a6b" } }
```

The tab has round corners at the top and square ones at the bottom. Radii
that are too large for a side shrink together until they fit, as in CSS.

#### Slices and rings

An ellipse takes three more fields. Angles are in degrees, clockwise from
the top, like a clock.

| Field | Meaning | Default |
| --- | --- | --- |
| `start` | Where the arc starts, from -360 to 360 | `0`, the top |
| `sweep` | How far round it goes, from -360 to 360 and not 0. Above 0 is clockwise | `360`, all the way round |
| `inner` | The hole in the middle, as a share of the ellipse's size, from 0 to less than 1 | `0`, no hole |

```json
[
  { "id": "slice", "x": 40, "y": 40,
    "shape": { "ellipse": { "width": 200, "height": 200, "sweep": 90 }, "colour": "#ffcc00" } },
  { "id": "ring", "x": 280, "y": 40,
    "shape": { "ellipse": { "width": 200, "height": 200, "inner": 0.7 }, "colour": "#1b3a6b" } },
  { "id": "progress", "x": 280, "y": 40,
    "shape": { "ellipse": { "width": 200, "height": 200, "inner": 0.7, "sweep": 270 }, "colour": "#ffcc00" } }
]
```

The slice is the quarter from 12 o'clock to 3 o'clock. The ring is a circle
with a hole seven tenths of its size. The last layer lies over the ring and
covers three quarters of it, from 12 o'clock round to 9 o'clock.

A slice keeps the box of its whole ellipse. So it turns about the ellipse's
middle, and `anchor`, `origin` and gradients go by the whole ellipse.

A stroke's dashes start on the rim at `start` and follow the arc first.

#### Lines

A `line` runs from the layer's `x`, `y` to `to`, which is `[across, down]`
from there. It has no inside to fill, so give it a `stroke`. Without one it
draws nothing, and the notes say so.

```json
{ "id": "rule", "x": 40, "y": 300,
  "shape": { "line": { "to": [400, 0] }, "stroke": { "colour": "#ffffff", "width": 2, "cap": "round" } } }
```

With an `anchor`, that point of the box around the line's two ends goes to
`x`, `y` instead.

#### Polygons and stars

| Field | Meaning | Default |
| --- | --- | --- |
| `width`, `height` | The box the figure fills | required |
| `sides` | A polygon's sides, 3 to 100 | required |
| `points` | A star's points, 3 to 100 | required |
| `inner` | How far out the corners between a star's points lie, as a share of the way out to the points: above 0, at most 1 | `0.382` |
| `radius` | Rounds every corner | `0` |

```json
[
  { "id": "play", "x": 40, "y": 40, "rotate": 90,
    "shape": { "polygon": { "width": 48, "height": 42, "sides": 3, "radius": 4 }, "colour": "#ffffff" } },
  { "id": "badge", "x": 120, "y": 40,
    "shape": { "polygon": { "width": 96, "height": 96, "sides": 6 }, "colour": "#1b3a6b" } },
  { "id": "rating", "x": 240, "y": 40,
    "shape": { "star": { "width": 48, "height": 48, "points": 5 }, "colour": "#ffcc00" } },
  { "id": "burst", "x": 320, "y": 40,
    "shape": { "star": { "width": 96, "height": 96, "points": 16, "inner": 0.8 }, "colour": "#ffcc00" } }
]
```

The first corner of a polygon and the first point of a star are in the
middle of the top. Turn the layer with `rotate` to point it elsewhere, as
the play button does.

The figure fills its box: its outermost corners lie on the box's sides. A
triangle 48 wide and 42 tall has its point at the top and its base along
the bottom. A small `inner` makes a star with thin points, and one near 1
makes a burst with many shallow ones.

A `radius` too large for a corner is as large as the corner's shorter side
allows.

#### Change a figure with an edit

[`set`](#the-operations) changes a figure's fields by name, so one number
is enough: `{"shape": {"star": {"points": 6}}}` keeps the star's size.
[`resize`](#the-operations) sets the `width` and `height` of a rectangle, an
ellipse, a polygon and a star.

To turn one figure into another, take the old one away in the same
operation:

```json
{"set": {"layer": "badge", "properties": {"shape": {"ellipse": null, "polygon": {"width": 96, "height": 96, "sides": 6}}}}}
```

### Fills and strokes

A shape and a text are painted the same way: fills first, then strokes over
them. `colour` is one fill of one colour. For a gradient, several fills or
several strokes, write `fill` and `stroke` in a file that says
`"version": 2`:

```json
{
  "version": 2,
  "canvas": { "width": 1200, "height": 630, "colour": "#101820" },
  "layers": [
    { "id": "sky",
      "shape": { "rectangle": { "width": 1200, "height": 630 },
        "fill": { "linear": { "stops": ["#1b3a6b", "#101820"] } } } },
    { "id": "sun", "x": 900, "y": 200, "anchor": "center",
      "shape": { "ellipse": { "width": 320, "height": 320 },
        "fill": { "radial": { "stops": ["#ffcc00", "#ffcc0000"] } } } },
    { "id": "card", "x": 80, "y": 330,
      "shape": { "rectangle": { "width": 520, "height": 220, "radius": 24 },
        "fill": [
          "#ffffff",
          { "linear": { "from": "left", "to": "right", "stops": ["#ffcc0060", "#ffcc0000"] } }
        ],
        "stroke": { "colour": "#ffcc00", "width": 4, "align": "inside" } } }
  ]
}
```

The sky runs from blue at the top to the canvas's colour at the bottom. The
sun fades out from its centre. The card is white with a yellow tint laid
over its left side, and a line just inside its edge.

#### Paints

A paint is what a fill or a stroke is painted with. Write it as:

- a colour: `"#ffcc00"`, or `"#ffcc0080"` with alpha;
- or an object with exactly one of `colour`, `linear`, `radial` and `conic`,
  and an `opacity` from 0 to 1 when you want one:
  `{ "colour": "#ffcc00", "opacity": 0.5 }`.

`fill` is one paint, or a list of up to 16, drawn bottom to top. Write
`colour` or `fill`, never both. A shape or a text with neither a fill nor a
stroke is filled black, and `"fill": []` keeps the layer's box and paints
nothing.

#### Gradients

A gradient lies on the layer's own box, so it follows the layer when it
moves, scales or turns. Its points are written like an `origin`: one of the
nine anchor names, or `[across, down]` as shares of the box, where `[0, 0]`
is the top left corner and `[1, 1]` the bottom right.

| Gradient | Fields | Default |
| --- | --- | --- |
| `linear` | `from` and `to`, the two points the colours run between | `top` to `bottom` |
| `radial` | `at`, the centre, and `radius`, how far out the last colour lies: a share of the box's width across and of its height down | `center` and `0.5` |
| `conic` | `at`, the centre, and `angle`, where the first colour lies, in degrees clockwise from straight up | `center` and `0` |

Each has `stops`, a list of 2 to 256 colours, evenly spaced. To place them
yourself, write every stop with its offset from 0 to 1:

```json
{ "linear": { "from": "left", "to": "right", "stops": [
  { "colour": "#1b3a6b", "offset": 0 },
  { "colour": "#ffcc00", "offset": 0.7 },
  { "colour": "#ffffff", "offset": 1 }
] } }
```

Offsets never go back, and two stops at the same offset make a hard edge.
Give every stop an offset, or none. The first and the last colour carry on
past their stops.

A linear and a radial gradient stretch with the box. Between two opposite
corners, one colour runs along the other diagonal, and a radial gradient in
a wide box is a wide ellipse. A conic gradient keeps true angles.

A linear gradient needs two different points, and a `radius` is at least
`0.0001`. For one flat colour, write a colour.

To fade a colour out, end on the same colour without alpha: `"#ffcc00"` to
`"#ffcc0000"`. `transparent` is black without alpha, so a gradient towards
it turns grey on the way.

#### Strokes

A stroke is a paint with a `width`:

| Field | Meaning | Default |
| --- | --- | --- |
| `width` | The line's width | required |
| `colour`, `linear`, `radial`, `conic`, `opacity` | The line's paint, as for a fill | one of the four is required |
| `align` | `center` puts half the line on each side of the edge; `inside` and `outside` put all of it on one side of a closed shape's edge | `center` |
| `cap` | How an open line and a dash end: `butt` at the end, `round` with a half circle past it, `square` half the width past it | `butt` |
| `join` | How the line turns a corner: `miter` to a point, `round`, or `bevel` cut straight | `miter`, and `round` for text |
| `miter_limit` | How long a corner's point may get, in half widths, before the corner is cut off instead: 1 to 100 | `4` |
| `dash` | The lengths of a line and of the gap after it, repeated along the edge: `[12, 6]`, or up to 32 lengths in pairs | a solid line |
| `dash_offset` | How far into its `dash` the line starts | `0` |

`stroke` is one stroke, or a list of up to 16, drawn bottom to top over the
fills:

```json
[
  { "id": "dotted", "x": 80, "y": 80,
    "shape": { "path": "M0 0 H400",
      "stroke": { "colour": "#ffffff", "width": 6, "dash": [0, 14], "cap": "round" } } },
  { "id": "badge", "x": 700, "y": 40,
    "shape": { "ellipse": { "width": 160, "height": 160 }, "fill": "#1b3a6b",
      "stroke": [
        { "colour": "#ffffff", "width": 10, "align": "outside" },
        { "colour": "#ffcc00", "width": 4, "align": "outside" }
      ] } }
]
```

The first layer is a dotted line: a dash of no length with round ends is a
dot, here one every 14 pixels. The badge has a yellow line around it and a
white ring around that, because the wider white line is drawn first.

A few things to know:

- **`inside` and `outside` need a closed shape.** A rectangle, an ellipse,
  a polygon, a star, text and a path whose every part ends in `Z` have an
  inside. On a `line`, or a path left open, the stroke is drawn along it,
  half on each side, and the notes say so.
- **A dot needs round or square ends.** With the default `butt` cap a dash
  of no length draws nothing. When every dash of a stroke is like that, the
  notes say so.
- **A `cap` is for ends.** The line around a closed shape has none, so its
  `cap` only shows when it is dashed.
- **A path takes up to a million dashes.** Past that the line is not drawn.
  Use longer dashes, or a shorter path.

#### Change a fill or a stroke with an edit

[`set`](#the-operations) changes fields by name and replaces a list whole.
So:

- To move a layer from `colour` to `fill`, take `colour` away in the same
  operation:
  `{"set": {"layer": "card", "properties": {"shape": {"colour": null, "fill": ["#ffffff", "#ffcc0040"]}}}}`.
- To change one of several fills or strokes, give the whole list again.
- A single stroke written as an object takes one field at a time:
  `{"shape": {"stroke": {"width": 6}}}` keeps its colour.

### Groups

A group moves, scales, rotates, fades or hides its layers together:

```json
{
  "id": "badge",
  "x": 1000,
  "y": 200,
  "rotate": -12,
  "layers": [
    { "id": "badge-disc", "anchor": "center", "shape": { "ellipse": { "width": 220, "height": 220 }, "colour": "#ffcc00" } },
    { "id": "badge-text", "anchor": "center", "text": { "content": "New", "font": "Helvetica Neue", "size": 64 } }
  ]
}
```

Layers inside count `x` and `y` from the group's, and the group scales,
rotates, skews and flips about that point. A group has no box of its own, so
it takes no `anchor` and no `origin`.

## Clip a photo to a shape or to text

`clip` is a layer that decides where another one shows. It is placed beside
the layer it cuts, so both use the same coordinates:

```json
{
  "id": "photo-in-title",
  "image": { "file": "road.jpg", "width": 1200, "height": 1200 },
  "clip": {
    "x": 600,
    "y": 600,
    "anchor": "center",
    "text": { "content": "DRIVE", "font": "Helvetica Neue", "weight": 900, "size": 360 }
  }
}
```

The photo shows where the clip is opaque and fades where it is partly
transparent. A clip can be a shape, text, an image with transparency or a
group, and needs no `id`. Set its `hidden` to `true` to see the whole layer.

### Fade a layer or cut a hole in it

A clip can say how it shapes its layer, with two fields of its own. Both
need `"version": 2` at the top of the file.

| Field | Meaning | Default |
| --- | --- | --- |
| `mask` | `alpha` shows the layer where the clip is opaque, whatever its colours. `luminance` shows it where the clip is light: all of it under white, none under black, half under mid grey | `alpha` |
| `inverted` | `true` swaps the two: the layer shows where the clip would hide it | `false` |

A `luminance` clip with a [gradient](#gradients) fades a layer
out. This photo is whole at the top and gone at the bottom, since a linear
gradient runs from the top down:

```json
{
  "id": "photo",
  "image": { "file": "road.jpg", "width": 1200, "height": 800 },
  "clip": {
    "mask": "luminance",
    "shape": {
      "rectangle": { "width": 1200, "height": 800 },
      "fill": { "linear": { "stops": ["#ffffff", "#000000"] } }
    }
  }
}
```

Where a `luminance` clip draws nothing, the layer is hidden, as under
black. A clip that is partly transparent counts as darker by that much.

An `inverted` clip cuts its shape out of the layer. This dims the whole
artboard except a round spot:

```json
{
  "id": "dim",
  "colour": "#000000",
  "opacity": 0.6,
  "clip": {
    "inverted": true,
    "x": 600, "y": 400, "anchor": "center",
    "shape": { "ellipse": { "width": 300, "height": 300 } }
  }
}
```

Only a clip takes `mask` and `inverted`. To change them later, use
[`set`](#the-operations) on the layer with `clip` among the properties:
`{"clip": {"inverted": true}}`.

## Add shadows and blur

A layer can cast shadows, take shadows inside its edge and be blurred. The
three fields need `"version": 2` at the top of the file:

| Field | Meaning |
| --- | --- |
| `shadow` | A shadow under the layer, in the shape of what the layer draws. One shadow, or a list of up to 8, bottom to top |
| `inner_shadow` | A shadow on the layer, from its edges in. One shadow, or a list of up to 8, bottom to top |
| `blur` | `{ "radius": 6 }` softens the layer and its shadows. The radius is from 0 to 500 and counts as in CSS `blur()` |

```json
{
  "version": 2,
  "canvas": { "width": 1200, "height": 630, "colour": "#f4f1ea" },
  "layers": [
    { "id": "card", "x": 340, "y": 175,
      "shadow": [
        { "y": 24, "blur": 48, "spread": -8, "colour": "#10182040" },
        { "y": 2, "blur": 4, "colour": "#10182030" }
      ],
      "shape": { "rectangle": { "width": 520, "height": 280, "radius": 24 }, "colour": "#ffffff" } },
    { "id": "well", "x": 380, "y": 215,
      "inner_shadow": { "y": 3, "blur": 8, "colour": "#10182050" },
      "shape": { "rectangle": { "width": 440, "height": 72, "radius": 12 }, "colour": "#ebe7dd" } },
    { "id": "glow", "x": 1040, "y": 120, "anchor": "center", "blur": { "radius": 40 },
      "shape": { "ellipse": { "width": 240, "height": 240 }, "colour": "#ffcc00" } }
  ]
}
```

The card floats: a wide soft shadow lies below it and a tight one along its
edge. The well looks pressed into the card, since its shadow lies inside its
top edge. The glow is a yellow disc blurred into a soft spot.

### What a shadow says

Every field of a shadow is optional, so `"shadow": {}` is a shadow:

| Field | Meaning | Default |
| --- | --- | --- |
| `x`, `y` | How far right and down the shadow lies from what casts it | `0` |
| `blur` | How wide the shadow's soft edge is, from 0 to 1,000, as in CSS `box-shadow` | `0`, a hard edge |
| `spread` | Grows the shadow by that much on every side before it is softened. Below zero shrinks it | `0` |
| `colour` | The shadow's colour | `#00000040`, black at a quarter |

A shadow under a layer is cast by everything the layer draws: text casts
its letters, a photo with a [cut-out subject](agent-tools.md#cut-out-a-subject)
casts the subject, and a group casts one shadow of all its layers together.
A shadow inside a layer is cast by what the layer leaves clear, so it
darkens the layer from its edges in. A layer that is partly clear all over,
such as a fill of `#ffffff80`, takes some of the shadow all over. To keep the
shadow at the edges of a see-through layer, give the layer a solid colour and
fade it with `opacity`.

### How shadows and blur follow a layer

- **They are in the layer's own units.** A shadow and a blur scale, turn,
  lean and flip with the layer and with the groups it is in. A layer at
  `"scale": 2` casts its shadow twice as far and twice as soft. A layer with
  `"rotate": 90` casts a shadow with `"y": 24` to its left. To turn a layer
  and still have its shadow fall straight down, put the layer in a group and
  give the shadow to the group. A shadow's softness and its `spread` are the
  same in every direction, so a layer stretched more one way than the other
  has them in between the two.
- **The layer is drawn first, then its shadows, then the blur, then its
  clip.** A blur softens the shadows with the layer. A `clip` cuts the
  shadow along with the layer; for a shadow in the shape of a clipped layer,
  put the layer in a group and give the shadow to the group. `opacity` and
  `blend` apply to the layer and its shadows as one.
- **A shadow shows through a layer that is partly clear**, as it does under
  CSS `drop-shadow()`.
- **A clip with a `blur` has a soft edge.** That is how you feather a
  layer's edges:
  `"clip": { "blur": { "radius": 12 }, "shape": { "ellipse": { "width": 400, "height": 400 } } }`.
- **A layer's `blur` is not the image's `blur` step.** The
  [step](agent-tools.md#blur-sharpen-and-add-grain) softens a photo inside
  its box and leaves the box's edge sharp. The layer's softens all the layer
  draws, its edge included, at the size it has on the artboard.
- **What lies off the artboard still casts its shadow onto it.**
- **A colour layer takes none of the three.** It fills the whole artboard
  and has no edge; use a rectangle of the artboard's size.
- **`spread` keeps corners as they are.** It moves every edge out by the
  same amount without rounding corners further, so a square grown by its
  spread stays a square. Under a layer that is turned, the edges of its box
  move by the same amount and the shadow's corners are cut a little, which
  shows on a hard shadow with a large spread. A circle in a turned layer
  grows by a little less than `spread`.

A layer's box stays the same with a shadow or a blur:
[`image layer list` and `show`](#find-and-look-at-layers) report the box
without them, and `--at` finds a layer by that box, not in its shadow. A
layer [drawn alone](#draw-one-layer-or-one-part-larger) or
[exported](#what-each-file-shows) has its shadows and its blur in the
picture.

### Change a shadow with an edit

[`set`](#the-operations) changes fields by name and replaces a list whole:

- A single shadow written as an object takes one field at a time:
  `{"set": {"layer": "card", "properties": {"shadow": {"blur": 32}}}}` keeps
  its offset and colour.
- To change one of several shadows, give the whole list again.
- `{"shadow": null}` takes the shadows away, and `{"blur": null}` the blur.

## Keep several artboards in one file

A campaign is rarely one picture: the same cover goes out square, wide and
tall. A file that says `"version": 2` can hold them all as `pages` of
artboards, in place of one `canvas` and its `layers`:

```json
{
  "version": 2,
  "fonts": ["fonts/AcmeSans-Bold.ttf"],
  "pages": [
    {
      "id": "launch",
      "name": "Launch campaign",
      "artboards": [
        {
          "id": "square",
          "name": "Square post",
          "width": 1200,
          "height": 1200,
          "colour": "#101820",
          "layers": [
            { "id": "square-photo", "image": { "file": "road.jpg", "width": 1200, "height": 1200 } }
          ]
        },
        {
          "id": "wide",
          "name": "Link preview",
          "width": 1200,
          "height": 630,
          "colour": "#101820",
          "layers": [
            { "id": "wide-photo", "image": { "file": "road.jpg", "width": 1200, "height": 630 } }
          ]
        }
      ]
    }
  ]
}
```

- A **page** groups artboards that belong together. It has an `id`, an
  optional `name` and its `artboards`.
- An **artboard** is a canvas of its own: an `id`, an optional `name`, a
  `width`, a `height`, an optional `colour` and its `layers`, bottom to top.
  Its layers count `x` and `y` from its top left corner. It can also list
  the files it is [exported](#export-the-files-a-layered-image-ships) as.
- Every page, artboard and layer in the file has an `id` no other has, so
  one id always means one thing. A page's and an artboard's `id` and `name`
  are at most 200 characters each.
- `fonts` belongs to the whole file, as before.

A file has either a `canvas` with `layers` or `pages`, never both.

`image compose` draws one artboard at a time: the first, or the one you name.

```sh
workbench image compose covers/launch.design.json --artboard wide --out public/covers/
```

Workbench writes `public/covers/launch-wide.png`. Saved into a folder, each
artboard's files carry its id after the file's name, so drawing `square` into
the same folder adds `launch-square.png` beside it. Agents pass `artboard` to
`image_compose` the same way.

The result names the artboard it drew and the page it is on. It also lists
the file's first 16 artboards with their pages and sizes, and says how many
the file has, so you can see what else there is to draw.
[`image artboard list`](#list-the-artboards) lists them all.
An id the file does not have is refused with the ids it does have.

You do not have to write artboards and pages by hand:
[`image artboard edit`](#change-artboards-and-pages) adds, copies, resizes
and reorders them, and turns a file with one `canvas` into one with pages.

[On the canvas](#show-a-file-with-several-artboards), a file with pages shows
one page at a time, with every artboard of that page.

## Work in Display P3

Colours in a layered image are sRGB unless the file says otherwise. A file
that says `"version": 2` can name a wider space:

```json
{
  "version": 2,
  "colour_space": "display-p3",
  "canvas": { "width": 1200, "height": 630, "colour": "#ff3b30" },
  "layers": []
}
```

`colour_space` is `srgb` or `display-p3`. With `display-p3`:

- every colour of a canvas, an artboard, a shape and a text, such as
  `#ff3b30`, is a Display P3 colour, which can be more vivid than any sRGB
  colour;
- photos are converted to Display P3 as they are placed, whatever profile
  they carry. A photo's own `steps` run before that, so a colour a step
  takes, such as a `pad` colour, is a colour of the photo's profile;
- the pictures you save keep those colours and carry the Display P3 profile,
  as PNG, JPEG, TIFF and lossless WebP. Lossy WebP, AVIF, GIF, ICO, BMP and a
  PNG with a palette hold no profile, so Workbench saves those in sRGB and
  the output's notes say so. A colour outside sRGB becomes the nearest sRGB
  colour there.

The result of `image compose` names the colour space when it is not sRGB.

## Save the picture

`--out` (`out` for MCP) names the file to write; without it nothing is saved
in your project. Existing files are kept unless you add `--replace`. The
picture is a PNG at the canvas's size, or the artboard's; use `--outputs` for
other formats and sizes, as with
[`image edit`](agent-tools.md#inspect-and-edit-images):

```sh
workbench image compose covers/night-drive.json \
  --outputs '[{"format":"webp","width":600,"densities":[1,2]}]' \
  --out public/covers/
```

In a folder, the files are named after the layered image: `night-drive.webp`
and `night-drive@2x.webp` here. The name is the same whether the layered
image is kept as `night-drive.json`, `night-drive.design.json`, a folder or
an archive. An artboard of a file with pages adds its id:
`launch-wide.webp`. `--name` gives the files another name in every case.

An artboard's id goes into the name as it is when it has only letters,
digits, `-`, `_` and `.`. Any other character is written as `~` and its code
in hexadecimal, so the artboard `wide/2:1` is saved as
`launch-wide~2f2~3a1.webp` and two artboards never share a file. Give a
`--name` when you want a plainer one, or when two ids differ only by capital
letters, which macOS and Windows take for one file name.

The result lists the boxes of the first 16 layers, each with its `name` when
it has one. Name others with `--layers title,badge-text`, or
[list every layer](#list-an-artboards-layers).

## Export the files a layered image ships

`image compose` draws what one command asks for. When a layered image is the
source of files you ship, such as an icon at three sizes or a cover in every
format a site needs, write those files into the layered image itself as
**export settings**. `image export` then writes all of them in one go, and
anyone who runs it gets the same files.

A file with export settings says `"version": 2`. An artboard and a layer
each take `export`, a list with one entry for each file:

```json
{
  "version": 2,
  "pages": [
    {
      "id": "brand",
      "artboards": [
        {
          "id": "icons",
          "width": 96,
          "height": 48,
          "layers": [
            {
              "id": "logo",
              "x": 8,
              "y": 8,
              "shape": { "ellipse": { "width": 32, "height": 32 }, "colour": "#1b3a6b" },
              "export": [
                { "format": "png" },
                { "format": "png", "scale": 2 },
                { "format": "webp", "width": 256, "quality": 90 }
              ]
            }
          ]
        }
      ]
    }
  ]
}
```

Save it as `brand.design.json`, then write the files:

```sh
workbench image export brand.design.json --out public/brand/
```

Workbench writes `logo.png` (32 × 32), `logo@2x.png` (64 × 64) and
`logo-256w.webp` (256 × 256) into `public/brand/`, creating the folder when
it is missing, and lists each file with its size.

### What a setting says

| Field | Meaning | Default |
| --- | --- | --- |
| `format` | `png`, `jpeg`, `webp`, `avif`, `gif`, `ico`, `tiff` or `bmp` | required |
| `scale` | The file's pixels for each pixel of the artboard, from 1/64 to 64 | `1` |
| `width`, `height` | One side of the file in pixels, from 1 to 16,384; the other side keeps the shape | none |
| `name` | The file's name, in place of the layer's or artboard's id | the id |
| `suffix` | What follows the name | `@2x` for a scale other than 1, `-640w` for a width, `-480h` for a height |
| `quality` | 0 to 100, for JPEG, lossy WebP and AVIF | 85, 80 and 70 |
| `lossless` | `true` writes WebP without loss | `false` |
| `colours` | A PNG palette of 2 to 256 colours, for a smaller file | full colour |
| `effort` | 0 to 6, for PNG and AVIF: more effort, smaller file, more time | the format's own |
| `background` | The colour behind transparency in a JPEG | `#ffffff` |

A setting gives `scale`, `width` or `height`, never two of them. Layers are
drawn at the file's size, so a `scale` of 4 is as sharp as the shapes are,
not an enlarged picture.

A `name` and a `suffix` are plain text for a file name: no `/` or `\`, and
none of `: * ? " < > |`, so the same file can be written on macOS, Linux and
Windows. The format gives the extension.

### What each file shows

- **An artboard's setting** writes the whole artboard, with its colour, as
  `image compose` draws it.
- **A layer's setting** writes that layer alone on a transparent ground,
  cut to what it draws: a 32 × 32 logo gives a 32 × 32 file at a scale of 1,
  wherever it sits on its artboard. A `stroke` counts for what lies outside
  the shape: the same logo with a line 4 wide around it gives a 36 × 36
  file, since half of a centred line is outside, a 40 × 40 file when the
  line is `outside`, and a 32 × 32 file when it is `inside`. A
  [shadow or a blur](#add-shadows-and-blur) counts too: the file is as
  large as the layer with its shadows, as far as their soft edges can
  reach, so it can have a clear margin. The layer
  keeps its own clip, opacity, transforms, shadows and blur and those of
  its groups. A
  clip cuts the file to its own edges too, with two exceptions: under an
  [`inverted`](#fade-a-layer-or-cut-a-hole-in-it) clip the file keeps the
  layer's whole box, and under a `luminance` clip it keeps the clip's box,
  dark parts included, so either can have clear edges. A
  group is written with everything in it.
- A **hidden** layer with settings is still written. That is how you keep
  the states of an icon in one file and ship each of them.

Only the part of a layer that lies on its artboard is written. A layer that
lies wholly off its artboard has nothing to write: the export stops with an
error that names the layer, and writes no file. Move the layer onto the
artboard or take its settings off.

### How the files are named

A layer's file is named after its `id` and an artboard's after its own. A
file written as one `canvas` has no artboard id, so its canvas is named
after the file: `night-drive.png` for `night-drive.design.json`. A setting's
`name` replaces that, and its suffix follows.

An id goes into a name as it is when it has only letters, digits, `-`, `_`
and `.`; any other character is written as `~` and its code in hexadecimal,
as when [saving a picture](#save-the-picture).

Two settings that would write the same file are an error that names both,
before anything is written. That happens when two layers share a `name`, or
when names differ only by capital letters. Give one of them a `name` or a
`suffix` of its own.

Windows keeps a few names for its devices and cannot hold a file called by
one: `con`, `prn`, `aux`, `nul`, and `com` or `lpt` followed by one digit,
in capitals or not, whatever comes after the first dot. An export that would
write such a file, `aux.png` for a layer with the id `aux`, is an error on
every system, so the files can be checked out everywhere. Give that setting
a `name` or a `suffix`: `aux@2x.png` and `aux-icon.png` are fine.

### Write some of the files, or see them first

```sh
# Only one artboard's files, its layers' included
workbench image export brand.design.json --out public/brand/ --artboard icons

# Only these layers' files, and those of the layers inside them
workbench image export brand.design.json --out public/brand/ --layer logo --layer wordmark

# List the files without writing or drawing any
workbench image export brand.design.json --out public/brand/ --dry-run
```

`--dry-run` lists each file with the layer or artboard and the setting that
writes it. It also tells you about a clash of names, and about files that
are already there. It does not draw, so it gives no sizes. Without `--out`
it lists the names alone.

Files that exist are kept unless you add `--replace`. An export draws every
file before it puts any in the folder: when a file cannot be drawn, or the
command is stopped or runs out of time while drawing, the folder is left as
it was. Putting the files in place is the last step. If that fails part of
the way, for example because the disk fills, the error lists the files that
were written and those that were not. Files from an earlier export that the
layered image no longer names are not removed.

Agents use the `image_export` tool with `file`, `out`, `artboard`, `layers`,
`dryRun`, `replace` and `ifRevision`. `ifRevision` takes the `revision` an
earlier result gave and refuses to export a file that changed since, with
`document_changed`. The result lists the first 100 files and says how many
there are; one call writes up to 1,000.

A layered image without export settings is not an error: the result has no
files and a note that says how to add a setting.

### Add a setting with a command

[`image layer edit`](#change-layers) sets a layer's `export` like any other
property. It replaces the layer's whole list, and `null` takes it off:

```sh
workbench image layer edit brand.design.json --operations '[
  {"set": {"layer": "logo", "properties": {"export": [
    {"format": "png"},
    {"format": "png", "scale": 3}
  ]}}}
]'
```

[`image artboard edit`](#change-artboards-and-pages) sets an artboard's
`export` the same way, with `artboard` in place of `layer`. In a file with
one `canvas`, leave `artboard` out: the settings are written inside
`canvas`.

## Find and look at layers

A file with several artboards and many layers is long to read, and it says
where a layer is written, not where it ends up on the picture. Four commands
answer both without drawing anything, and `image compose` can draw only the
part you want to look at. None of them changes the file; `image compose`
saves a picture only with `--out`.

Agents use the tools of the same words: `image_page_list`,
`image_artboard_list`, `image_layer_list`, `image_layer_show` and
`image_compose`, with each flag as an argument of its name.

Every result names the file's `revision`, a long code that changes whenever
the file's JSON does. Two results with the same revision describe the same
version of the file.

If one of these answers `manager_upgrade_required`, an earlier version of
Workbench is still running for the project. Run `workbench manager stop` and
try again.

### List the artboards

```sh
workbench image artboard list covers/launch.design.json
```

For the [campaign file above](#keep-several-artboards-in-one-file), the
table reads:

```text
  Artboard  Name          Page                      Size         Colour   Layers
  square    Square post   launch (Launch campaign)  1200 × 1200  #101820  1
  wide      Link preview  launch (Launch campaign)  1200 × 630   #101820  1
```

**Layers** counts every layer of the artboard, those inside groups and clips
included. `--page launch` lists one page's artboards. A file written as one
`canvas` is one artboard without an id.

This command reads only the JSON, so it works outside a project and for a
file whose photos are missing. It still checks the JSON as the other
commands do: a file they refuse, such as one that gives two layers the same
id, is refused here with the same message.

### List the pages

```sh
workbench image page list covers/launch.design.json
```

```text
  Page    Name             Artboards
  launch  Launch campaign  2
```

**Artboards** counts the artboards on the page, which can be none: a page
you have just added is listed here and has nothing for `artboard list` to
show. A file written as one `canvas` has no pages. Like `artboard list`,
this command reads only the JSON.

### List an artboard's layers

```sh
workbench image layer list covers/night-drive.json
```

The result has a row for each layer, bottom to top, as the file has them: a
layer, then its clip, then the layers inside it. In the terminal a layer
inside a group is set in under it. Each row has the layer's `id`, its `name`
when it has one, its kind (`image`, `colour`, `text`, `shape` or `group`)
and the box it is drawn in, in the artboard's pixels. A layer that is not
drawn, such as a hidden one, has no box. The notes say when a layer is
hidden or locked, how many layers a group holds, and which layer a clip
clips. A clip written without an id is listed as `(clip)` and has no box;
give a clip an id to measure it or draw it alone.

In a file with pages, `--artboard wide` chooses the artboard. Without it the
first is listed, or the one that holds the group `--inside` names.

Narrow the list with:

| Flag | Lists only |
| --- | --- |
| `--inside card` | The layers in the group `card`, at any depth |
| `--levels 1` | That many levels, from the artboard or from `--inside`: 1 is its own layers alone |
| `--kind text` | Layers of one kind |
| `--name title` | Layers whose id or name holds that text, whatever its case |
| `--where text.font=Inter` | Layers that write that value for that property. Repeat the flag for more properties, each once |
| `--at 600,1000` | The layers at that point of the artboard, the topmost first |

For example, the shapes of the first cover:

```sh
workbench image layer list covers/night-drive.json --kind shape
```

```text
  Layer  Kind   At      Size
  band   shape  0, 840  1200 × 360
```

`--where` compares what the file writes. The property is written as its
names joined by dots, such as `shape.stroke.width`, with a number for a place
in a list. The value is read as JSON when it is JSON, so `hidden=true` and
`opacity=0.5` are a boolean and a number, and as text otherwise. `name=null`
finds the layers that leave a property out. A default is not filled in:
`opacity=1` finds only the layers that write an opacity of 1.

`--at` goes by the layers' boxes, inside the boxes of the clips over them, a
clip's outline included. It lists a layer wherever its box is, even at a spot
the layer leaves clear, such as outside a circle's edge or inside the hole
an [`inverted`](#fade-a-layer-or-cut-a-hole-in-it) clip cuts, which does
not narrow its layer's box. A [shadow](#add-shadows-and-blur) is not part
of a layer's box, so a spot in a shadow past the box lists no layer. A
group is listed
anywhere in the box around the layers it shows, between them too, after
those layers. Clips are not listed: a clip shapes another layer and shows
nothing itself.

A long list comes 50 rows at a time (`--limit`, up to 100). The command for
the following rows is printed after the table as `Next:`; with `--json`, pass
`nextCursor` back as `--cursor`. If the file changes in between, the cursor
is refused and you list again.

### Show a layer

```sh
workbench image layer show covers/night-drive.json band
```

After the file and its revision, the result has a section for each layer:

```text
band
  Kind    shape
  Place   layer 1 of the artboard
  Box     1200 × 360 at 0, 840
  Insets  left 0, top 840, right 0, bottom 0
  Property  Written
  id        band
  y         840
  blend     multiply
  shape     {"rectangle":{"width":1200,"height":360},"colour":"#1b3a6b"}
```

- **Place** counts from 0 at the bottom of the artboard or of the group the
  layer is in.
- **Insets** are the distances from the artboard's edges to the box. One is
  below zero where the layer reaches past that edge.
- The table is the layer as the file writes it, without the layers inside a
  group, which you show by their own ids. A property the layer leaves out is
  not listed. Text longer than 4,096 characters is cut, and the result says
  so.

Name up to 64 layers of one artboard to show them together. One result
carries up to 256 KiB of layers: when the ones you name write more, such as
many long paths, the command fails with `limit_exceeded` and says how many
fit, and you name fewer at a time. Add `--to` with another layer's id to
measure each against it:

```sh
workbench image layer show covers/night-drive.json title --to band
```

The result then has **Apart from band** with a distance `across` and one
`down`. Above zero is the gap between the two boxes. Zero means they touch.
Below zero they overlap that way, by how far one would have to move to clear
the other.

### Draw one layer, or one part, larger

`image compose` draws the whole artboard unless you ask for less:

```sh
workbench image compose covers/night-drive.json --layer title --scale 2 --out review/
```

- `--layer` draws one layer alone, over nothing, where it lies on the
  artboard. A group is drawn with its layers, and a hidden layer is shown.
  The layer keeps its own clip, opacity, shadows and blur and those of the
  groups it is in.
  The picture is the part of the artboard the layer covers, to the edge of
  its shapes and of any line around them and as far as its
  [shadows and blur](#add-shadows-and-blur) can reach, within its clip.
  Under an
  [`inverted`](#fade-a-layer-or-cut-a-hole-in-it) clip that is the layer's
  whole box. A layer that
  covers nothing there, such as an empty group or a layer that lies wholly
  off the artboard, is refused. In a folder its
  file adds `+` and the layer's id: `review/night-drive+title.png` here, or
  `launch-wide+wide-photo.png` for a layer of the artboard `wide`.
- `--region 0,840,600,360` draws that part of the artboard, with every layer
  in it: `x,y,width,height` in the artboard's pixels.
- `--scale` sets how many pixels of the picture each pixel of the artboard
  gets, from 1/64 to 64. Text and shapes are drawn at that size, so they
  stay sharp. A region of 600 × 360 at `--scale 2` is a picture of
  1200 × 720.
- `--marks` outlines and numbers the box of each listed layer on the
  preview, and the layer's row shows its number. A layer whose box is
  outside the picture gets no number. With `--layer`, the clips that shape
  the layer are listed and numbered with it. The saved files are never
  marked.

`--layer` and `--region` go together to draw part of one layer. In a file
with pages you don't need `--artboard` with `--layer`: the layer's id says
which artboard it is on.

## Change layers

You can always change a layered image by editing its JSON. `image layer edit`
does it for you: you name layers by id and say what to do with them, and it
works out the JSON, checks that the result is still a layered image, writes
the file and shows the artboard before and after.

```sh
workbench image layer edit covers/night-drive.json --operations '[
  {"move": {"layer": "band", "by": [0, -40]}},
  {"set": {"layer": "band", "properties": {"shape": {"colour": "#6b1b3a"}}}}
]'
```

This moves the band of the [first cover](#draw-your-first-cover) 40 pixels up
and changes its colour. The result says that the file was written, gives its
new `revision` and the path of a picture with the artboard before and after,
side by side, then lists each layer that changed:

```text
  Layer  Change   Kind   At      Size        What changed
  band   changed  shape  0, 800  1200 × 360  y, shape, was 1200 × 360 at 0, 840
```

**What changed** names the properties the layer now writes differently, then
where the layer was: the box it had, the group it was in and its place there,
each only when it changed.

Agents use the `image_layer_edit` tool with `file` and `operations`, and get
the picture with the result.

### How an edit works

- **Operations run in order, and all of them or none.** Each one sees what
  those before it did, so you can add a layer and then move it. If one is
  refused, the message starts with its number, and the file is left exactly
  as it was.
- **One artboard at a time.** In a file with pages, the edit is for the
  artboard `--artboard` names. Without it, it is for the artboard that holds
  the first layer your operations name, so you rarely need the flag.
- **Distances are the artboard's pixels.** `"by": [10, 0]` moves a layer's
  box 10 pixels to the right on the picture, also when the layer is inside a
  group that is scaled or rotated. Workbench works out what the layer's `x`
  and `y` have to be. This holds for `move`, `align` and `distribute`.
  `add`, `set` and `resize` write what the file writes, so inside a group
  their numbers are in the group's own units.
- **The file is rewritten as indented JSON.** Fields keep their order, and a
  field an operation adds goes after the ones the layer had. The first edit
  of a file you laid out by hand changes its line breaks.
- **A file or a folder.** To edit an archive,
  [unpack it](#unpack-an-archive-into-a-folder), edit the folder and pack it
  again.
- **The file has to be writable.** A read-only file is left as it is and
  the edit fails. A file that is a symbolic link is replaced by a file of
  its own, and the file the link pointed to stays as it was.
- **If a call ends without a result,** for example because the connection
  dropped, the file may still have been written. Check the file's
  `revision` with [`layer list`](#list-an-artboards-layers), or whether the
  edit is in [`history list`](#see-the-versions), before you run the same
  edit again: a `move` with `by` would move the layer a second time.
- **Every written edit can be taken back** with
  [`image history undo`](#undo-redo-and-compare-versions).

Up to 100 operations fit in one edit. The agent tool's schema states the
same limit, so an agent's client may report a longer list as an argument
error. `--operations` also takes `@` and a JSON or YAML file:

```yaml
# changes.yaml
- move:
    layer: band
    by:
      - 0
      - -40
- set:
    layer: band
    properties:
      shape:
        colour: "#6b1b3a"
```

```sh
workbench image layer edit covers/night-drive.json --operations @changes.yaml
```

A YAML file is read as `workbench.yaml` is, in
[blocks](configuration.md#yaml-that-the-reader-accepts): a pair such as
`[0, -40]` is written as two list items, one a line, and `{…}` is not read.
Use a JSON file to keep pairs on one line.

### See the change before it is written

`--dry-run` does everything except write the file: you get the same list of
changed layers and the same before/after picture.

```sh
workbench image layer edit covers/night-drive.json --dry-run \
  --operations '[{"align": {"layers": ["title"], "edge": "center", "to": "artboard"}}]'
```

### The operations

Each operation is written as one key, its name, with what it takes.

| Operation | Takes | What it does |
| --- | --- | --- |
| `add` | `layer`, and `into`, `above` or `below` | Adds a layer, written as in the file with an `id` of its own. It goes on top of the artboard, on top of the group `into` names, or right above or below another layer |
| `remove` | `layer` | Removes the layer, with its clip and any layers inside it |
| `reorder` | `layer`, and `to`, `above`, `below` or `into` | `to` is `front`, `back`, `forward` or `backward` among the layers it is with. `above` and `below` put it next to another layer, and `into` on top of a group, anywhere on the artboard |
| `duplicate` | `layer`, and `as` if you want to choose the copy's id | Adds a copy right above the layer. Without `as` the copy of `title` is `title-copy`, then `title-copy-2` |
| `group` | `layers`, `id`, and `name` if you want one | Puts the layers in a new group, where the topmost of them was |
| `ungroup` | `layer` | Puts a group's layers where the group was and removes the group |
| `set` | `layer`, `properties` | Changes what the layer writes. Give only what changes; `null` removes a property |
| `move` | `layer`, and `by` or `to` | `by` is a distance, `[across, down]`. `to` is where the top left corner of the layer's box goes, `[x, y]` |
| `resize` | `layer`, `width`, `height` or both | Sets the size of a rectangle, an ellipse, a polygon, a star or an image, or the width a text wraps at |
| `rotate` | `layer`, and `by` or `to` | Degrees clockwise: `by` adds to the layer's rotation, `to` sets it |
| `align` | `layers`, `edge`, and `to` if you want | Lines the layers up by one edge of their boxes: `left`, `center`, `right`, `top`, `middle` or `bottom` |
| `distribute` | `layers`, `along`, and `gap` if you want | Spaces the layers out along `horizontal` or `vertical` |

For example, this adds a badge above the band, copies it, and lines both up
with the band's left edge:

```json
[
  { "add": { "above": "band", "layer": {
      "id": "badge", "x": 900, "y": 80,
      "shape": { "ellipse": { "width": 160, "height": 160 }, "colour": "#ffcc00" } } } },
  { "duplicate": { "layer": "badge", "as": "badge-2" } },
  { "move": { "layer": "badge-2", "by": [0, 200] } },
  { "align": { "layers": ["badge", "badge-2"], "edge": "left", "to": { "layer": "band" } } }
]
```

Some details worth knowing:

- **`set` changes only what you give.** `{"shape": {"colour": "#6b1b3a"}}`
  changes a shape's colour and keeps its rectangle. A list, such as a
  `scale` of `[2, 1]`, is replaced whole. `properties` are the ones
  [`layer show`](#show-a-layer) lists. With `id` it renames the layer. It
  does not take `layers`: change the layers inside a group with operations
  of their own. Values are written as you give them, so for a long text
  that `layer show` cut short and lists under `shortened`, give the whole
  text.
- **`align` without `to`** lines the layers up with the box around them all,
  so it needs two or more. `"to": "artboard"` lines them up with the
  artboard, which also centres a single layer, and `"to": {"layer": "band"}`
  with another layer's box. That layer stays where it is, so it can be
  locked, and it cannot be inside one of the layers you are aligning.
- **`distribute` without `gap`** keeps the first and the last layer where
  they are and makes the gaps between the others equal, so it needs three
  or more. With `gap` it keeps the first and puts each next one that many
  pixels after the one before.
- **A layer keeps its place when it changes group.** `reorder` into a group,
  `group` and `ungroup` rewrite the layer's `x` and `y`, so it stays where
  it was on the artboard. A group that is scaled or rotated scales or
  rotates a layer once it is inside.
- **A clip moves with its layer.** To change the clip itself, use `set` on
  the layer with `clip` among the properties. An operation that names a clip
  is refused and names the layer to use.
- **`ungroup` takes a plain group.** A group that gives its layers an
  opacity, a clip, a scale or anything else besides a place is refused,
  because the layers would lose it. Remove that from the group first, or
  give it to the layers.
- **`resize` sets the size the layer writes.** A path and a group have none:
  scale them with `set` and `scale`. A line ends where its `to` says:
  change that with `set`. A colour layer fills its artboard; for a colour
  with a size, use a rectangle.
- **`move` with `to`, `align` and `distribute` need a layer that is drawn.**
  A hidden layer has no box. Place it with `move` and `by`, or with `set`.
- **A colour layer has no place.** It fills its artboard, so `move`, `align`
  and `distribute` refuse it. A group that shows a colour layer has the
  artboard's box wherever the group is, so `move` with `to`, `align` and
  `distribute` refuse the group too: move it with `move` and `by`, or name
  the layers inside it. Other layers can still be aligned to either.
- A file without `"version": 2` takes every operation, but not the fields
  version 2 adds: giving a layer a `name` or locking it is refused until the
  file says `"version": 2`.

### Locked layers

`"locked": true` on a layer asks tools to leave it as it is. An edit that
would move, change, reorder or remove a locked layer, or any layer inside a
locked group, fails with `layer_locked`, and so does adding a layer to a
locked group. The message names the layer that holds the lock.

To change it anyway, unlock it first, as an operation of its own:

```json
[
  { "set": { "layer": "logo", "properties": { "locked": false } } },
  { "move": { "layer": "logo", "by": [0, 12] } },
  { "set": { "layer": "logo", "properties": { "locked": true } } }
]
```

Unlocking is the only change a locked layer takes, and it has to come alone:
`{"locked": false, "x": 0}` in one `set` is refused. Write `false`: removing
the property with `null` is refused as well. A locked layer still moves with
a group around it that is not locked, and is removed with it.

A lock on a clip works the same way. While a layer's clip is locked, a `set`
on the layer that gives `clip` is refused, whether it would change the clip,
replace it or remove it. Unlock the clip first, alone:

```json
[
  { "set": { "layer": "photo", "properties": { "clip": { "locked": false } } } },
  { "set": { "layer": "photo", "properties": { "clip": { "x": 40 } } } }
]
```

A clip still moves with its layer while it is locked. When a clip is a group
with a locked layer inside, no operation reaches that layer: unlock it in
the JSON.

### Edit the version you looked at

Every result gives the file's `revision`. When you decide on a change from
what `layer list` or `layer show` told you, pass that revision along:

```sh
workbench image layer edit covers/night-drive.json \
  --if-revision 9f2c…e41a \
  --operations '[{"move": {"layer": "title", "to": [120, 900]}}]'
```

If the file has changed since, the edit fails with `document_changed` and
tells you the revision the file is at, so you look again before changing it.
An edit's own result gives the revision the file has afterwards, ready for
the next edit. Without `--if-revision` the edit applies to the file as it is.

With or without it, Workbench reads the file again right before it replaces
it, and fails with `document_changed` when something else changed the file
while the edit ran. Two Workbench commands or agents that write at the same
moment take turns, so neither writes over the other. Another program that
saves the file in the instant between that check and the replacement is
still written over, so keep layered images in version control when several
tools write them.

### What the result has

With `--json`, and for agents:

| Field | Meaning |
| --- | --- |
| `source` | The file, the `revision` the operations were applied to, the artboard's size, and its `artboard` and `page` in a file with pages |
| `revision` | The file's revision after the edit |
| `changed` | `false` when the operations leave the file as it is. Nothing is written then |
| `dryRun`, `written` | Whether you asked for a dry run, and whether the file was written |
| `document` | The file that was written and its size in bytes |
| `operations` | How many operations ran |
| `layers`, `layersTotal` | The first 64 layers that changed, and how many there are |
| `notes`, `notesTotal` | The first 16 notes about the drawing, such as a font that was not found, and how many there are |
| `comparison` | The picture of the artboard before and after, side by side, at most 1,568 pixels across |

Each of `layers` is the layer as [`layer list`](#list-an-artboards-layers)
gives it, with its box after the edit and `change`: `added`, `removed` or
`changed`. A changed layer also has `properties`, the names of what it
writes differently, and `was`, with its earlier `id`, `parent`, `index` and
`box` where they changed. A layer that only moved because its group moved is
not listed. A group that is added, copied or removed is listed once, without
the layers inside it. When one edit removes a layer and gives its id to
another, the list has both: the one that was removed, and the one that has
the id now.

The picture is missing when the artboard cannot be drawn, for example while
one of its photos is missing; a note says why, and the edit is still made. An
edit is refused when the artboard could be drawn before it and cannot after,
such as one that adds an image layer for a file that is not there.

### When an edit is refused

| Error | What happened | What to do |
| --- | --- | --- |
| `layer_locked` | An operation would change a locked layer, the layers of a locked group or a locked clip | Unlock it first, as [above](#locked-layers), or leave it |
| `document_changed` | The file is not at the revision you gave, or changed while the edit ran | List or show the layers again, then edit with the new revision |
| `invalid_arguments` | An operation names a layer the artboard lacks, a clip, a layer on another artboard, or something it cannot take; or the file is read-only | The message names the operation and what to give instead, or the file to make writable |
| `edit_invalid` | An operation is not one of the twelve, or would leave a file that is not a layered image, such as two layers with one id | Correct that operation; the message starts with its number |
| `image_unsupported` | The layered image is an archive | Unpack it, edit the folder, pack it again |
| `limit_exceeded` | More than 100 operations | Split the operations over several edits |
| `limit_exceeded` | The edit would make the file larger than a [layered image may be](#limits) | Remove layers, or shorten what they write. A file without `"version": 2` may be four times as large once it says so |
| `manager_upgrade_required` | An earlier version of Workbench is still running for the project | Run `workbench manager stop` and try again |
| `timeout` | Another Workbench command or agent was writing a layered image until this edit stopped waiting | Run the edit again |
| `history_unavailable` | Workbench could not keep a copy of the version the edit would write over, so it wrote nothing | The message says why. See [what the history keeps](#what-the-history-keeps-and-where) |

## Change artboards and pages

`image layer edit` changes the layers of one artboard. `image artboard edit`
changes the artboards themselves and the pages they are on: it adds, copies,
removes, renames, resizes and reorders them. You name artboards and pages by
id, as you name layers.

```sh
workbench image artboard edit covers/launch.design.json --operations '[
  {"resize": {"artboard": "wide", "height": 690, "anchor": "center"}},
  {"reorder": {"artboard": "wide", "before": "square"}}
]'
```

In the [campaign file](#keep-several-artboards-in-one-file), this makes the
link preview 60 pixels taller and puts it first on its page. The result says
that the file was written, gives its new `revision` and lists each artboard
that changed:

```text
  Artboard  Change   Page    Size        What changed
  wide      changed  launch  1200 × 690  height, layers, was artboard 1
```

**What changed** names what the artboard now writes differently, with
`layers` when its layers were moved, then where the artboard was: the id it
had, its place on its page counted from 0, and the page when it came from
another. Here the photo was moved 30 pixels down, so it sits where it did
from the artboard's centre.

Pages that changed are listed the same way in a second table. Agents use the
`image_artboard_edit` tool with `file` and `operations`.

An artboard edit works as [a layer edit does](#how-an-edit-works): the
operations run in order, all of them or none; `--dry-run` shows the result
without writing; `--if-revision` holds the edit to
[the version you looked at](#edit-the-version-you-looked-at); it takes a file
or a folder, not an archive; and
[`image history undo`](#undo-redo-and-compare-versions) takes it back. Up to
100 operations fit in one edit, and `--operations` takes `@` and a JSON or
YAML file. Three things differ:

- **It changes the whole file,** so there is no `--artboard`.
- **It draws nothing.** It reads only the JSON, so it runs outside a project
  and on a file whose photos are missing, and its result has no picture. To
  see an artboard afterwards, [draw it](#keep-several-artboards-in-one-file)
  or [compare the two versions](#compare-two-versions).
- **Locks do not hold artboards.** `locked` protects a layer from layer
  edits. An artboard you remove, copy or resize takes its locked layers with
  it.

### The artboard and page operations

| Operation | What you give | What it does |
| --- | --- | --- |
| `add` | `artboard`, and at most one of `page`, `before`, `after` | Adds an artboard written as [the file writes one](#keep-several-artboards-in-one-file), with an `id` of its own and any `layers`. It goes at the end of the page `page` names, right before or after the artboard `before` or `after` names, or at the end of the last page |
| `remove` | `artboard` | Removes the artboard and its layers |
| `duplicate` | `artboard`, optionally `as` | Adds a copy right after the artboard. The copy's id is `as`, or the artboard's id with `-copy`, then `-copy-2`. Its layers get new ids the same way |
| `reorder` | `artboard`, and one of `before`, `after`, `page` | Moves the artboard right before or after another one, on whichever page that one is, or to the end of a page |
| `set` | `artboard`, `properties` | Changes what the file writes for the artboard: its `id`, `name`, `width`, `height`, `colour` and `export`. A value replaces one and `null` removes it, as for [a layer's `set`](#the-operations). It does not take `layers` |
| `resize` | `artboard`, `width`, `height` or both, optionally `anchor` | Sets the size in whole pixels and keeps the layers in place, as [below](#resize-an-artboard) |
| `add-page` | `id`, optionally `name`, and at most one of `before`, `after` | Adds a page without artboards, after the last page or beside another |
| `remove-page` | `page` | Removes the page and every artboard on it |
| `duplicate-page` | `page`, optionally `as` | Adds a copy right after the page, with new ids for the page, its artboards and their layers |
| `reorder-page` | `page`, and `before` or `after` | Moves the page right before or after another one |
| `set-page` | `page`, `properties` | Changes the page's `id` and `name` |
| `paginate` | `page`, `artboard` | Turns a file with one `canvas` into a file with pages, as [below](#turn-one-canvas-into-pages) |
| `set-document` | `properties` | Changes what the file writes beside its canvas, layers and pages, such as `version`, `colour_space` and `fonts` |

When `set` or `set-page` gives a new `id`, the operations after it use that
id. Every page, artboard and layer needs an id no other has: an edit that
would give two of them the same id is refused.

To add [export settings](#export-the-files-a-layered-image-ships) to an
artboard, set its `export`:

```sh
workbench image artboard edit covers/launch.design.json --operations '[
  {"set": {"artboard": "wide", "properties": {"export": [
    {"format": "png"},
    {"format": "webp", "scale": 2}
  ]}}}
]'
```

### Resize an artboard

`resize` changes the artboard's size and leaves its picture alone. `anchor`
names the point that stays where it is against the layers, and the artboard
grows or is cut on the other sides:

| `anchor` | Where the artboard grows or is cut |
| --- | --- |
| `top-left`, the default | On the right and at the bottom. No layer is rewritten |
| `top`, `bottom` | Equally on the left and the right, and at the bottom or the top |
| `left`, `right` | Equally at the top and the bottom, and on the right or the left |
| `center` | Equally on all four sides |
| `top-right`, `bottom-left`, `bottom-right` | On the two sides away from that corner |

Workbench moves the artboard's layers to keep them in place: their `x` and
`y` count from the artboard's top left corner, which moves unless the anchor
is `top-left`. Layers inside a group move with their group. Nothing is
removed: a layer that a smaller artboard no longer shows is still in the
file.

A `width` or `height` given to `set` changes the size as `resize` from the
top left corner does.

### Turn one canvas into pages

A file with one `canvas` is one artboard without an id. `set` and `resize`
work on it without `artboard`:

```sh
workbench image artboard edit covers/night-drive.json \
  --operations '[{"resize": {"width": 1600, "anchor": "center"}}]'
```

`set-document` works on it too. Every other operation needs pages, and
`paginate` makes them: the canvas becomes an artboard with the id you give,
holding the file's layers, on a page with the id you give.

```sh
workbench image artboard edit covers/night-drive.json --operations '[
  {"paginate": {"page": "covers", "artboard": "night-drive"}},
  {"duplicate": {"artboard": "night-drive", "as": "night-drive-wide"}},
  {"resize": {"artboard": "night-drive-wide", "width": 1600, "anchor": "center"}}
]'
```

Pages need `"version": 2`. When the file does not say it yet, `paginate`
writes it, and a note in the result says so. Once a file has pages, each
artboard's saved and exported files
[carry its id](#keep-several-artboards-in-one-file), so decide the artboard's
id with the file names in mind.

### What an artboard edit's result has

With `--json`, and for agents:

| Field | Meaning |
| --- | --- |
| `source` | The file, the `form` it is kept in, the `revision` the operations were applied to, and `colourSpace` when it is not sRGB |
| `revision` | The file's revision after the edit |
| `changed`, `dryRun`, `written`, `document`, `operations` | As for [a layer edit](#what-the-result-has) |
| `artboards`, `artboardsTotal` | The first 16 artboards that changed, and how many there are |
| `pages`, `pagesTotal` | The first 16 pages that changed, and how many there are |
| `properties` | The names of what the file itself writes differently, such as `version` or `colour_space` |
| `notes`, `notesTotal` | What the edit did that you did not ask for by name, such as writing `"version": 2` |

Each of `artboards` is the artboard as
[`artboard list`](#list-the-artboards) gives it, with `index`, its place on
its page from 0, and `change`: `added`, `removed` or `changed`. A changed
artboard also has `properties`, the names of what it writes differently, and
`was`: its earlier `id` when it has a new one, its earlier `page` when it
moved to another page, and its earlier `index` when it is at another place,
which an artboard on another page always is. Renaming a page moves none of
its artboards: the page is listed with the id it had. A removed artboard is
given as it was. Each of `pages` is the page as
[`page list`](#list-the-pages) gives it, with `change`, `properties` and
`was` the same way.

The lists hold the artboards and pages your operations named or made, the
ones they copied included. An artboard that only moved one place because
another was added before it is not listed; `artboard list` gives every
artboard as it is now.

An edit whose operations leave the file as it was, such as adding an
artboard and removing it again, writes nothing and says so in `notes`.

### When an artboard edit is refused

| Error | What happened | What to do |
| --- | --- | --- |
| `invalid_arguments` | An operation names an artboard or a page the file lacks, gives two places for one artboard, names an `as` the file already has, or asks for pages in a file with one `canvas`; or the file is read-only | The message starts with the operation's number and names the ids the file has, or says to `paginate` first |
| `edit_invalid` | An operation is not one of the thirteen, or would leave a file that is not a layered image, such as two artboards with one id or an artboard less than 1 pixel wide | Correct that operation; the message starts with its number |
| `document_changed` | The file is not at the revision you gave, or changed while the edit ran | List the artboards again, then edit with the new revision |
| `image_unsupported` | The layered image is an archive, or `set-document` gives a `version` this Workbench does not read | Unpack the archive and edit the folder, or update Workbench |
| `limit_exceeded` | More than 100 operations, or an edit that makes the file larger than a [layered image may be](#limits) | Split the operations over several edits, or remove artboards |
| `timeout` | The edit took longer than the `--timeout` you gave, or another Workbench command or agent was writing a layered image until this edit stopped waiting. Nothing was written | Run the edit again, with a longer timeout when it gave one |
| `history_unavailable` | Workbench could not keep a copy of the version the edit would write over, so it wrote nothing | The message says why. See [what the history keeps](#what-the-history-keeps-and-where) |

## Undo, redo and compare versions

Before `image layer edit` or `image artboard edit` writes a layered image,
Workbench keeps a copy of the version it is about to write over, and then of
the one it wrote. You can take an edit back, make it again, and see what
differs between any two versions.

```sh
workbench image history undo covers/night-drive.json
```

This writes the version from before the last change over the file, and shows
what that changed: the same table of layers and the same side-by-side
picture an edit gives, with the file as it was on the left and as it is now
on the right.

```sh
workbench image history redo covers/night-drive.json
```

Redo writes the version you took back. Agents use `image_history_list`,
`image_history_undo`, `image_history_redo` and `image_history_compare`, with
each flag as an argument of its name.

### See the versions

```sh
workbench image history list covers/night-drive.json
```

The result says how many steps undo and redo can take, then lists the
versions:

```text
  Step     Revision      Recorded                  Made by          Size
  current  4be07a1c9d22  2027-01-01T10:42:07.512Z  edit: align      2.2 KiB
  undo 1   9f2c6e0a81b5  2027-01-01T10:40:19.004Z  edit: move, set  2.2 KiB
  undo 2   01d3f7c2a6e8  2027-01-01T10:40:19.001Z  found            2.1 KiB
```

The newest version is first. **Step** says where each one is from the file
as it is now: `current`, or how many undo or redo steps lead to it. **Made
by** is the edit that wrote the version, by the names of its operations, or
`found` for a version Workbench did not write: the file as it was before
the first edit, or as another program left it.

A long history comes 50 versions at a time (`--limit`, up to 100). The
command for the versions after those is printed after the table as `Next:`;
with `--json`, pass `nextCursor` back as `--cursor`. If a version is
recorded or a step taken in between, the cursor is refused and you list
again.

The command reads only the history, so it works outside a project. With
`--json` each version has its full `revision`.

### Go back or forward several steps

```sh
workbench image history undo covers/night-drive.json --steps 2
```

`--steps` takes a number from 1 to 100. When the history has fewer versions
that way, the command goes as far as it can and says so. With nothing to
undo or redo it writes nothing and says that too; it does not fail, so an
agent can undo until the result's `undo` is `0`.

`--dry-run` shows which version would be written and what that would change,
and leaves the file alone. `--if-revision` works as it does for
[an edit](#edit-the-version-you-looked-at): the step is taken only when the
file is still at that revision.

An edit you make after an undo replaces the versions you had taken back:
redo no longer leads to them.

### Changes made outside Workbench

The history follows the file, not only Workbench's own edits. When you
change the JSON in an editor, or check out another commit, the file is at a
version Workbench has not recorded. `history list` shows it first, marked
`found, not recorded yet`.

That change is one step like any other. Undo first keeps a copy of the file
as you left it, then writes the version before it, so redo brings your
change back. An edit keeps the same copy before it writes. Workbench never
writes over a version of the file it has no copy of: when it cannot keep
one, the command fails with `history_unavailable` and leaves the file as it
is.

### Compare two versions

```sh
workbench image history compare covers/night-drive.json
```

Without flags this compares the version one undo back with the file as it
is: what the last change did. It writes nothing. The result lists the
artboards that differ, the layers that differ on one of them, and the path
of a picture with that artboard in the older version and in the newer.

| Flag | What it compares |
| --- | --- |
| `--from` | The older version: a revision from `history list`, or the first characters of one |
| `--to` | The newer version, named the same way. Without it, the file as it is |
| `--against` | Another layered image as the older version, in place of `--from`: for example a copy of the file from an earlier commit |
| `--artboard` | The artboard to show and whose layers to list. Without it, the first artboard that differs |

```sh
workbench image history compare covers/night-drive.json \
  --from 01d3f7c2 --to 9f2c6e0a
```

To compare with a version that version control has, write that version out
and name it with `--against`. Write it beside the file, so the photos and
fonts it names are found from the same folder:

```sh
git show HEAD~3:covers/night-drive.json > covers/night-drive.before.json
workbench image history compare covers/night-drive.json \
  --against covers/night-drive.before.json
```

Delete the copy when you are done.

A layer differs when it writes anything differently, is in another group,
or comes in another order among the layers its group has in both versions.
A layer that only has another place because layers were added or removed
around it, or because its group moved, is not listed. Layers are matched by
id, so a layer whose id changed is listed as one removed and one added.

With `--json`, and for agents, the result has `from` and `to` with each
version's `revision`, `changed`, `properties` (what the file itself writes
differently outside its layers, such as `canvas` or `fonts`), `artboards`
with each one's `change`, and `layers`, `notes` and `comparison` as
[an edit's result](#what-the-result-has) has them. Undo and redo give
`properties`, `artboards`, `layers`, `notes` and `comparison` the same way.

A version from the history is drawn with the photos and fonts the layered
image has now. A file named with `--against` is drawn with its own.

Comparing reads the file itself for its photos and fonts, also when `--from`
and `--to` both name earlier versions. If the file no longer reads as a
layered image, undo first: undo writes a version back whether or not it can
be compared, and says so in a note.

### What the history keeps, and where

- **The JSON only.** Each version is a copy of the file's JSON. Photos,
  masks and fonts are not copied, so undo does not bring back a photo you
  replaced or deleted.
- **On this computer, outside your project.** The copies are in Workbench's
  own folder, private to your account: `~/.canonic-workbench/history`, or
  `%LOCALAPPDATA%\.canonic-workbench\history` on Windows, or `history` in
  the folder `CANONIC_WORKBENCH_HOME` names. Nothing is added to the
  project, and nothing of the history goes into an archive. Version control
  remains the record you share.
- **By the file's path.** A file you move or rename starts a new history. A
  link to a layered image has a history of its own, apart from the file it
  points to.
- **A file or a folder.** An archive is not edited in place, so it has no
  history.
- **Up to 100 versions and 128 MiB for one file.** The oldest versions go
  first. A history Workbench has not written to for 30 days is removed the
  next time Workbench starts a history for another file.
- **One writer at a time.** Two Workbench commands or agents that write a
  layered image at the same moment take turns. One that is still waiting
  after 30 seconds, or when its `--timeout` ends, fails with `timeout` and
  writes nothing. So does one you cancel while it waits.

An edit, an undo or a redo needs the history: each keeps a copy of the
version it writes over first. They fail with `history_unavailable`, and
leave the file as it is, in two cases:

- **Workbench cannot use that folder.** The message says what failed, such
  as a folder it may not write to.
- **A later version of Workbench wrote the file's history.** `history list`
  and `history compare` fail the same way. The message names both formats.
  Update Workbench, and restart an agent's Workbench server that was started
  before the update.

If the list of a file's versions is damaged, the next edit sets that history
aside in the same folder, under a name that ends in `.damaged-` and a
number, and starts a new one. The versions in it are JSON files you can
still open and copy back by hand.

### When a step or a comparison is refused

| Error | What happened | What to do |
| --- | --- | --- |
| `document_changed` | The file is not at the revision you gave, or it or its history changed while the step ran | Run `history list` again, then retry |
| `history_unavailable` | Workbench's folder cannot be read or written, a later version of Workbench wrote the file's history, or the copy of a version is missing or damaged | The message says which. Update Workbench when it names a later format; for a missing or damaged copy, restore the version from version control instead |
| `invalid_arguments` | `--from` or `--to` names no version, or the start of more than one; or the file is read-only | Give more of the revision, or make the file writable |
| `image_unsupported` | The layered image is an archive | Unpack it and work on the folder |
| `timeout` | Another Workbench command or agent was writing a layered image until this one stopped waiting | Run it again |
| `manager_upgrade_required` | An earlier version of Workbench is still running for the project, and `compare` needs the current one | Run `workbench manager stop` and try again. Undo and redo still write the version, with a note in place of the comparison |

## Keep it in a folder or send it as one file

A layered image is more than its JSON: it needs the photos, masks and fonts
the JSON names. Workbench reads a layered image kept in any of three forms,
and `image compose` and the canvas treat them alike:

| Form | Name | Use it when |
| --- | --- | --- |
| One file | `night-drive.design.json` | The photos and fonts already live in your project, and the file names them where they are |
| A folder | `night-drive.design` | You want the image with everything it needs in one place: its JSON as `document.json`, and its files beside it, usually in `assets/` |
| An archive | `night-drive.design.zip` | You send the image to someone, attach it or publish it: one ZIP file that holds the folder |

The file and the folder suit a project in version control. Each photo and
the JSON are files of their own, so a change to one shows as a change to
that file. The archive is that same folder in one file, and any ZIP tool
opens it.

### Pack a layered image into one file

Say `covers/night-drive.design.json` names a photo beside it and a font from
another folder:

```json
{
  "canvas": { "width": 1200, "height": 1200 },
  "fonts": ["../fonts/AcmeSans-Bold.ttf"],
  "layers": [
    { "id": "photo", "image": { "file": "road.jpg", "width": 1200, "height": 1200 } }
  ]
}
```

Pack it:

```sh
workbench image pack covers/night-drive.design.json
```

Workbench writes `covers/night-drive.design.zip` beside the file. It holds
everything the image needs:

```text
mimetype
document.json
assets/AcmeSans-Bold.ttf
road.jpg
```

- `road.jpg` was in the image's own folder, so it keeps its path.
- The font was outside it, so Workbench gathered it into `assets/`, and
  `document.json` in the archive names it there. The result lists every
  gathered file with its new name. Your original file is not changed.
- `mimetype` says what kind of archive this is.

The archive draws like the file it came from. `--replace` writes over the
picture drawn before:

```sh
workbench image compose covers/night-drive.design.zip --out covers/night-drive.png --replace
```

Packing is repeatable: the same layered image always gives the same archive,
byte for byte, on any computer. An archive that exists is kept unless you add
`--replace`. `--out` names the archive, ending in `.design.zip`, or a folder
to put it in, written with a `/` at its end. When you pack a folder, choose
a place outside it: an archive inside the folder would be packed into the
next one.

A text layer that names an installed font draws with the fonts of the
computer it is on. To send the font too, list its file in `fonts`: packing
gathers the files a layered image names, not the fonts a computer has.

### Unpack an archive into a folder

```sh
workbench image unpack covers/night-drive.design.zip
```

Workbench writes a new folder, `covers/night-drive.design`:

```text
night-drive.design/
  document.json
  road.jpg
  assets/
    AcmeSans-Bold.ttf
```

Edit `document.json` and the files beside it, and draw the folder like any
layered image:

```sh
workbench image compose covers/night-drive.design --out covers/night-drive.png --replace
```

Unpacking never writes over anything: if the folder exists, choose another
place with `--out`, a folder ending in `.design` or a folder to put it in.
It writes the whole folder or nothing.

Packing the folder again gives the archive you started from, byte for byte,
when Workbench wrote that archive. An archive made with another tool is
packed the way Workbench writes one: the same files, in different bytes.

An archive from another tool can hold names that cannot share one folder on
every computer, such as two that differ only by upper and lower case, or a
file and a folder with the same name. Workbench refuses to unpack it and
says which to rename in the archive. Where such an archive stores an
accented letter as two characters, Workbench writes the file's name with
one, and `document.json` in the folder names the file the same way.

You can make the folder by hand as well: any folder with a `document.json`
is a layered image. A ZIP file made by compressing such a folder, in Finder
for example, opens as an archive too.

### Show a folder or an archive on the canvas

List it as a page by its name, without a `/` at the end:

```yaml
- label: Night drive
  src: covers/night-drive.design
```

The artboard follows `document.json` and the files it names as you save
them. An archive is followed as one file: pack it again and the artboard
updates.

### What goes into an archive

- Every file the layered image names, including those of hidden layers. If
  one is missing, packing stops and names it.
- Everything else in a layered image's folder or archive, so notes or source
  files you keep there travel with it. A link to a file is packed as the
  file it leads to, wherever that file is; a link to a folder is not
  followed. Look through a folder before you send its archive.
- Not the files and folders whose names start with a dot, such as
  `.DS_Store`, or anything named `__MACOSX`: systems leave those behind. A
  file the image names from inside one is still packed, gathered into
  `assets/`.
- Names that work on every computer. Packing refuses a file whose name has
  one of `\ : < > " | ? *`, ends in a dot or a space, is longer than 255
  bytes, or is one Windows keeps for a device (such as `aux.png`). It
  refuses two files or folders whose names differ only by upper and lower
  case, two files whose names differ only by how an accented letter is
  stored, and a name that is both a file and a folder, such as a file called
  `assets` when files are gathered into `assets/`. It says which to rename
  and why.
- `mimetype` and `document.json` at the top, which are the archive's own. A
  folder you unpacked with a ZIP tool has a `mimetype` file, and packing
  writes its own in its place. Any other file or folder with that name is
  refused: rename it.

In the archive, `document.json` names each file by its path from the
archive's top. A gathered file is named in `assets/`. A name written a
longer way, such as `../covers/road.jpg` from inside `covers/`, becomes
`road.jpg`; that file stays where it was, so the result does not list it as
gathered. Your original file is not changed either way.

Inside an archive, a layered image names only the archive's own files. If
you write an archive with another tool and the JSON names a file outside it,
drawing it says the file is not in the archive. Run `image pack` on the
folder or the file instead: it gathers what is named.

Agents use the `image_pack` and `image_unpack` tools with the same `file`
and `out`. Only `image_pack` takes `replace`: unpacking always writes a new
folder.

## Limits

A canvas or an artboard is at most 16,384 pixels an edge and 32 megapixels;
shown [on the canvas](#see-it-on-the-canvas), at most 8,192 an edge. How
much a file holds depends on its version:

| | Version 1 | Version 2 |
| --- | --- | --- |
| Layers in the file | 200 | 10,000 |
| Groups and clips nested | 4 deep | 16 deep |
| Artboards | 1 | 1,000, on at most 100 pages |
| The file's JSON | 4 MiB | 16 MiB |

A file past a version 1 limit is refused with a message that names the
version 2 limit. Its fonts are at most 64 MiB together, and its
images follow the [limits for editing](agent-tools.md#inspect-and-edit-images).
Pictures are drawn with 8 bits per channel, in sRGB unless the file names
[Display P3](#work-in-display-p3).

A shape or a text takes up to 16 [fills and 16 strokes](#fills-and-strokes),
a gradient up to 256 stops and a dash up to 32 lengths. A
[polygon or a star](#polygons-and-stars) has up to 100 sides or points.

A layer takes up to 8 [shadows and 8 inner shadows](#add-shadows-and-blur).
Each shadow draws its layer once more, and a group's shadow draws every
layer in the group once more. A file whose shadows, nested in each other,
would draw one layer more than 1,000 times is refused with a message that
names the layer; use fewer shadows, or fewer groups with shadows inside each
other. A shadow or a blur that a layer's `scale`, or its groups', carries
further than about a million pixels is refused as well.

Faded, blended, clipped, shadowed and blurred layers are each drawn on a
surface of their own before they join the picture. A file that nests very
many of them over the same large area is refused with a message that says
so; nest fewer, or draw a smaller artboard.

One edit, of [layers](#change-layers) or of
[artboards and pages](#change-artboards-and-pages), takes up to 100
operations, and `group`, `align` and `distribute` up to 64 layers each. A
file's
[history](#what-the-history-keeps-and-where) keeps up to 100 versions and
128 MiB.

An artboard or a layer has up to 16
[export settings](#export-the-files-a-layered-image-ships). One export
writes up to 1,000 files and takes up to 64 layers to narrow it; a file with
more settings than that is exported an artboard or a few layers at a time.

An archive holds at most 4,096 files, each at most 64 MiB, and 1 GiB
together. Workbench reads ZIP archives whose files are stored or deflated,
and says what it found for one it does not read, such as an encrypted
archive.

## Format versions

`version` at the top of the file names the format it is written in. It is
optional: a file without one is version 1. When you write it, write a whole
number: `"1"`, `1.5` and `null` are errors.

| Version | What it adds |
| --- | --- |
| 1 | One `canvas` with its `layers`: images, colours, text, shapes, groups and clips |
| 2 | [`pages` of artboards](#keep-several-artboards-in-one-file), [`colour_space`](#work-in-display-p3), a layer's `name`, `locked`, `skew`, `flip`, `origin` and a `scale` for each side, [`export` settings](#export-the-files-a-layered-image-ships) on an artboard and a layer, [`fill`, several strokes](#fills-and-strokes) and a stroke's gradient, `opacity`, `align`, `cap`, `join`, `miter_limit`, `dash` and `dash_offset`, a shape's [`line`](#lines), [`polygon` and `star`](#polygons-and-stars), an ellipse's [`start`, `sweep` and `inner`](#slices-and-rings), a rectangle's [radius for each corner](#round-each-corner), a clip's [`mask` and `inverted`](#fade-a-layer-or-cut-a-hole-in-it), a layer's [`shadow`, `inner_shadow` and `blur`](#add-shadows-and-blur), and room for more layers |

Write the lowest version that covers what the file uses. A version 2 field
in a file that says version 1, or says none, is an error that names the field
and asks for `"version": 2`; add that line and the file draws. That holds
whatever the field is set to, `"locked": false` included, and a version 2
field you do not need is left out, not set to `null`. Nothing else about a
file changes when its version does: a version 1 file draws the same under
`"version": 2`.

Workbench reads every version up to its own, so a layered image you write
today keeps opening. A file with a newer version needs a newer Workbench, and
a field Workbench does not know is an error: it never draws a file it
understands only in part.
