# Decision records

One file per decision: `NNNN-title.md` with Status, Context, Decision, Consequences.
Status is `Proposed`, `Accepted` or `Superseded by NNNN`. Don't edit an accepted record's
decision: write a new one that supersedes it.

| # | Decision | Status |
|---|---|---|
| [0001](0001-gpui-over-tauri.md) | GPUI + gpui-component for the desktop app | Accepted |
| [0002](0002-ts-eval-harness.md) | TypeScript + Braintrust eval harness calling the Rust CLI | Superseded in part by 0008 |
| [0003](0003-hosted-models.md) | Hosted open-weight models behind a provider trait | Accepted, confirmed by spike #2 |
| [0004](0004-copy-not-move.md) | Copy, never move; hash-checked undo | Accepted; scope narrowed by 0009 |
| [0005](0005-sqlite-local-postgres-server.md) | SQLite in the app, PostgreSQL only on the server | Superseded by 0008 |
| [0006](0006-github-issues-herdr-factory.md) | GitHub Issues + herdr agents as the delivery process | Accepted |
| [0007](0007-agent-first-rig.md) | Agent-first: one chat agent on rig, with a harness we own | Proposed |
| [0008](0008-golden-set-no-server.md) | Golden set on Braintrust; no server | Accepted (corrected in #153) |
| [0009](0009-user-moves-in-list.md) | The user may move, rename and paste in the list; the agent never does | Accepted |
| [0010](0010-save-a-filled-copy.md) | The user may save a filled copy of a form; the original never changes | Accepted |
| [0011](0011-model-on-this-mac.md) | The user may choose a model that runs on their Mac | Accepted (2027-01-01) |
| [0012](0012-download-qwen-in-the-app.md) | The app downloads Qwen itself | Accepted (2027-01-01) |
