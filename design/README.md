# Design tokens

`crates/app/design-tokens.json` holds the app's base font size, colours and layout sizes.
The app builds it in (`crates/app/src/theme.rs`), so it is the one place to change them.

## View and edit

From the repo root:

```sh
python3 -m http.server 8000
```

Then open <http://localhost:8000/design/>. Opened straight from disk (`open design/index.html`),
the browser won't let the page read the file: use **Load a tokens file** and pick
`crates/app/design-tokens.json`.

Change any value on the left; the samples update as you type. Text sizes and the rem
spacing steps are worked out from `font.base`, as in the app.

## Apply to the app

1. Click **Download design-tokens.json**.
2. Replace `crates/app/design-tokens.json` with it.
3. Rebuild: `cargo run -p doc-packer`.

`cargo test -p doc-packer` checks that the file parses and every colour is `#RRGGBB`.
