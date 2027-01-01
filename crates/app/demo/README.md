# App demo on the mock provider

`mock-chat.json` answers every model call from a script: no key, no network, no cost.
It holds two lists. `classify` answers the three classify calls. `agent` answers the
agent's turns, in the order of the steps below. Files classified in an earlier run are not
sent again, so their classify replies go unused, and the chat still gets its own replies.
`pipeline::tests::the_demo_gives_the_same_answers_when_every_file_is_already_classified`
runs these steps twice on one data folder.

## Steps

From the repo root:

```sh
cargo build -p doc-packer --release    # with your normal HOME: cargo needs it

DOCS=$(mktemp -d)
cp fixtures/corpus/v1/jordan/{evisa-status,p60-2025-26,passport}.pdf "$DOCS"
echo "$DOCS"                           # the folder to add in step 1

# A fresh HOME gives the app its own data folder (index, app.toml).
DEMO_HOME=$(mktemp -d)
# With the AI chosen already, the app does not ask for a key. The script answers in its place.
mkdir -p "$DEMO_HOME/Library/Application Support/ai-doc-packer"
echo 'model = "hosted"' > "$DEMO_HOME/Library/Application Support/ai-doc-packer/app.toml"
HOME=$DEMO_HOME AIDM_MOCK_SCRIPT=$PWD/crates/app/demo/mock-chat.json \
  AIDM_AS_OF=2026-12-10 ./target/release/doc-packer
```

1. **Choose a folder**: in the Open dialog, press ⇧⌘G and paste the path printed above.
2. Type the name **Jordan Fixture** and press **Continue**.
3. Ask **When does my passport expire?** The reply gives 1 May 2031 and links to
   `passport.pdf` (Open / Show in Finder). The first message also classifies the 3 files.
4. Ask **Make a pack with my passport and eVisa**. The reply ends with a Plan card for a
   custom pack: `passport.pdf` and `evisa-status.pdf`.
5. Click the **UK visa application** pack button. The script makes this agent run time
   out on purpose. The card says the agent gave no plan, and the rules picked the files.

Each launch reads the script once, and steps 3–5 use up the `agent` list. Relaunch for
another run. To check the cached case, relaunch with the same `HOME=$DEMO_HOME`: the
files are already classified, and steps 3–5 give the same replies.
