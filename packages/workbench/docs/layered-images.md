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

To revise the cover, edit the file and run the command again with `--replace`.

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
measure as an HTML page's artboard. A file with
[several artboards](#keep-several-artboards-in-one-file) shows its first one.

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
  first artboard's `width` and `height` in a file with pages.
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
- It takes no annotations, and scenarios don't change what it shows.
- The page tools for agents, such as `page_screenshot`, render HTML pages in
  a browser and refuse a layered image page. For its picture, use
  `image_compose` with the same file; the refusal names it.
- A [design-system export](design-system-export.md) has no reference
  screenshot of it.

**Open on its own**, in the top bar, opens the page's picture as a PNG, drawn
from the file as it is at that moment.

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
| `clip` | A shape, text, image or group that cuts the layer | none |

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
| `locked` | `true` marks a layer that should stay as it is. It draws like any layer | `false` |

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
| `colour` | The fill | black |
| `stroke` | An outline: `{ "colour": "#000000", "width": 4 }` | none |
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

A shape is a `rectangle`, an `ellipse` or a `path`, with a `colour`, a
`stroke` or both:

```json
[
  { "id": "card", "x": 40, "y": 40, "shape": { "rectangle": { "width": 400, "height": 240, "radius": 24 }, "colour": "#ffffff" } },
  { "id": "ring", "x": 600, "y": 600, "anchor": "center", "shape": { "ellipse": { "width": 300, "height": 300 }, "stroke": { "colour": "#ffcc00", "width": 12 } } },
  { "id": "wave", "y": 900, "shape": { "path": "M0 60 Q300 0 600 60 T1200 60 V300 H0 Z", "colour": "#1b3a6b" } }
]
```

`path` is SVG path data. It keeps its own coordinates, offset by `x` and `y`,
unless you give an `anchor`.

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
  Its layers count `x` and `y` from its top left corner.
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

[On the canvas](#see-it-on-the-canvas), a file with pages shows its first
artboard.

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

## Find and look at layers

A file with several artboards and many layers is long to read, and it says
where a layer is written, not where it ends up on the picture. Three commands
answer both without drawing anything, and `image compose` can draw only the
part you want to look at. None of them changes the file; `image compose`
saves a picture only with `--out`.

Agents use the tools of the same words: `image_artboard_list`,
`image_layer_list`, `image_layer_show` and `image_compose`, with each flag as
an argument of its name.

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
the layer leaves clear, such as outside a circle's edge. A group is listed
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
  The layer keeps its own clip and opacity and those of the groups it is in.
  The picture is the part of the artboard the layer covers. A layer that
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

Faded, blended and clipped groups are each drawn on a surface of their own
before they join the picture. A file that nests very many of them over the
same large area is refused with a message that says so; nest fewer, or draw
a smaller artboard.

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
| 2 | [`pages` of artboards](#keep-several-artboards-in-one-file), [`colour_space`](#work-in-display-p3), a layer's `name`, `locked`, `skew`, `flip`, `origin` and a `scale` for each side, and room for more layers |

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
