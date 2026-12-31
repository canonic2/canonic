# Layered images

A layered image is a JSON file that describes a canvas and the layers on it:
photos, colours, text and shapes. Workbench draws it into a flat image. The
file stays editable, so changing a title or swapping a photo means changing
one layer and drawing it again.

Use it for covers, banners, social cards and other pictures you revise often.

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
| `scale` | Size multiplier | `1` |
| `rotate` | Degrees clockwise about the layer's centre, any angle | `0` |
| `opacity` | From 0 to 1 | `1` |
| `blend` | How colours mix with the layers below | `normal` |
| `hidden` | `true` keeps the layer in the file without drawing it | `false` |
| `clip` | A shape, text, image or group that cuts the layer | none |

`blend` takes the CSS blend modes: `normal`, `multiply`, `screen`, `overlay`,
`darken`, `lighten`, `color-dodge`, `color-burn`, `hard-light`, `soft-light`,
`difference`, `exclusion`, `hue`, `saturation`, `color` and `luminosity`.

Colours are `#rrggbb`, `#rrggbbaa` or `transparent`.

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

A colour layer fills the whole canvas. To place a block of colour, use a
rectangle.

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

Layers inside count `x` and `y` from the group's, and the group scales and
rotates about that point.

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

## Save the picture

`--out` (`out` for MCP) names the file to write; without it nothing is saved
in your project. Existing files are kept unless you add `--replace`. The
picture is a PNG at the canvas's size; use `--outputs` for other formats and
sizes, as with [`image edit`](agent-tools.md#inspect-and-edit-images):

```sh
workbench image compose covers/night-drive.json \
  --outputs '[{"format":"webp","width":600,"densities":[1,2]}]' \
  --out public/covers/
```

The result lists the boxes of the first 16 layers. Name others with
`--layers title,badge-text`.

## Limits

A canvas is at most 16,384 pixels an edge and 32 megapixels. A file has at
most 200 layers, with groups and clips nested up to four deep. Its fonts are
at most 64 MiB together, and its images follow the
[limits for editing](agent-tools.md#inspect-and-edit-images). Pictures are
drawn in sRGB with 8 bits per channel.

`"version": 1` is optional and names the file format. A file with a newer
version needs a newer Workbench.
