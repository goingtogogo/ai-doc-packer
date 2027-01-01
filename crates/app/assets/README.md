# Icons

The app's icons are [Lucide](https://lucide.dev) 1.43.0, as bundled by
[longbridge/gpui-kit](https://github.com/longbridge/gpui-kit) (`crates/assets`, rev
`cde390f7750656299c07141b7120027febd8b79d`). Lucide is under the ISC licence, with the
Feather-derived icons under MIT: see [`LICENSE-LUCIDE`](LICENSE-LUCIDE).

`src/assets.rs` adds the few Lucide icons the app uses beyond gpui-kit's default set
(file types, tag groups, status and Settings icons).

# Background

`background.png` is our own: a 320 × 200 image of soft lavender, blue and peach blobs
on near-white, drawn with a Gaussian falloff by a short script (no photo, no third-party
art). The window scales it to cover. `grain.png` is a 256 px tile of random dark and
light specks from the same kind of script, repeated over the window.
`layout.background_colour` and `layout.background_grain` set how strong each is.

# Onboarding drawing

Drawn for this app: `folder-back.svg` and `folder-front.svg`, with their own soft lavender and
peach, and a sheet of paper in three layers (`paper-shadow.svg`, `paper.svg`, `paper-lines.svg`).
GPUI can only turn a picture of one colour, so each layer gets its colour from the design tokens.

# App icon

`icon.svg` was drawn for this app: a frosted-glass open folder (the shape of Lucide's
folder-open) with a deep lavender chat cloud, on a rounded tile of the app's pastel mesh
with film grain and a faint interlocking-circles (shippo) pattern. Its nominal size is
128 px (viewBox 1024): GPUI rasterises an SVG at that size, so a bigger one loads slowly.
`dock-icon.png` is the same logo at 512 px for the Dock, rendered with resvg 0.49 (the
renderer GPUI uses); render it again whenever `icon.svg` changes.
