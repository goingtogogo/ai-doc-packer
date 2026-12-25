# Spec: the Nebius key

Issue #3. **Draft for review; no code yet.** Code references are to commit `f6baca9`.

**Decided by the owner:** Nebius is the only provider. The user adds the key in Keychain. The app only reads
it: no text box, no Save, no Remove. Only our signed app may read it without macOS asking.

## 1. Security: who can read the key

**Finding 1, the most serious: other programs can read the key today, and macOS doesn't ask.** An agent's
eval run did (reported by the lead).

**Likely cause:** each Keychain item has a list of programs that may read it freely. The command we suggest
today (`crates/core/src/provider/key.rs:14`) puts macOS's `security` tool on that list, and any program can
run `security`. I saw this on a made-up item. I did not look at the owner's real one.

**Fix:**

1. **Add the key in Keychain Access, not with a command** (§2). The `security` tool then doesn't create the
   item, so it is not trusted. The owner's test shows macOS asks (below).
2. **Sign the app** with an Apple Developer ID and turn on the hardened runtime, so other programs can't load
   code into it.
3. **Send the key only to Nebius.** Today `base_url` in `provider.toml` can send it to any address
   (`crates/core/src/provider/config.rs:227`), and Keychain can't stop that. Remove `base_url` from the file.
   The Nebius address is fixed in the code.

**When our app asks.** We didn't create the item, so macOS asks the first time our app reads it.

- **Signed release:** the user clicks **Always Allow** once. That puts our app on the item's list, and macOS
  stops asking. Other programs still have to ask. To confirm on the first signed build, and after an update.
- **Build from source:** click **Allow**, every time. macOS sees each new build as a different program, so
  Always Allow doesn't last.
- **`security`, `docpack` or any other program:** never Always Allow.

### The lock test

**Tested by the owner on 2026-12-25, with a made-up key: macOS asked.** The real key was added after that.
To run it again, for example on the first signed release:

1. **Add a made-up key** with the steps in §2, but name it `aidm-lock-test` and use `not-a-real-key` as the
   password.
2. **Let another program try to read it:**

   ```sh
   security find-generic-password -s aidm-lock-test -w >/dev/null
   ```

   | What happens | Meaning |
   |---|---|
   | A window says `security` wants to use `aidm-lock-test` | The lock works. Click **Deny** |
   | A window only asks to unlock the keychain | Proves nothing. Unlock it and run the command again |
   | "could not be found" | It was saved in the wrong place or under another name. Go back to step 1 |
   | Nothing | **Not locked. Don't use a real key** |

3. **Delete `aidm-lock-test`** in Keychain Access.

### Tests, evals and the command line

- **Tests and CI:** no key, ever. As today.
- **One key, `aidm-nebius`,** for the app, `docpack` and live evals (decided by the owner).
- **Live evals ask once:** the runner reads the key once and passes it to each `docpack` through standard input,
  which other programs can't see (PR #127). Click **Allow**, never **Always Allow**. An agent can't get past that
  window without the owner.
- **Braintrust key:** the owner revoked the old one and added a new one the same way: name `aidm-braintrust`,
  account `aidm`. It is read through `security` (`evals/src/keychain.ts:17`), so macOS asks. Click **Allow**, never **Always Allow**.

## 2. Settings: one row

```
Nebius key   ○ Not found                    [Open Keychain Access]

1. Copy your key from the Nebius website.
2. In Keychain Access, click "login" on the left (not iCloud),
   then choose File > New Password Item.
3. Name: aidm-nebius   Account: aidm   Password: paste your key.
4. Click Add. Double-click the new item, open Access Control,
   tick "Ask for Keychain password" and save.
5. Copy any other text, so your key leaves the clipboard.
```

```
Nebius key   ● Found                        [Open Keychain Access]

To change it, delete aidm-nebius in Keychain Access. The steps will show here again.
```

- The app checks for the key when Settings opens and when the app comes back to the front. It doesn't read the
  key for this, so macOS doesn't ask (`has_key`, `key.rs:204-220`).
- When a key appears, sorting files starts, as it does after Save today.
- If the key is there but can't be used, the line under it is the same sentence the chat shows (§3).
- **Why "Ask for Keychain password":** when macOS asks, a click on Allow isn't enough. It also wants the password.
- **Why "login":** the list of allowed programs doesn't work for items in iCloud Keychain
  ([Apple](https://developer.apple.com/documentation/security/access-control-lists)), and the app may not find
  the key there.

## 3. When the app can't use the model

**One check, in one place, before anything starts.** The chat, the pack buttons and file sorting all use it:

1. Is there a key? This doesn't read it. If not, stop here.
2. Ask Nebius for its list of models. This request is free and sends no documents. It shows whether Nebius can
   be reached, whether the key works, and whether our model is still there.
   The run then uses the key this check read, so macOS asks at most once.

If the check fails, **nothing starts.** The chat shows one sentence, with a button if there is something to do. A typed message stays in
the box. A pack button does the same: no run, no made-up pack.

| What really happened | Chat, and Settings under the key | Button | Footer |
|---|---|---|---|
| No key in Keychain | No AI model is set up yet. Add your Nebius key in Settings. | Open Settings | Not set up |
| The user clicked Deny | macOS didn't let the app use your Nebius key. Try again and click Always Allow. | Try again | Key blocked |
| Nebius answered 401, or the saved key is empty, badly pasted or can't be read | Your Nebius key can't be used. Change it in Settings. | Open Settings | Key problem |
| Our model isn't on the list, or a call answered 404 | Nebius no longer offers the AI model this app uses. | None | Model unavailable |
| The connection to Nebius could not be made | The app can't connect to Nebius. You may be offline. Check your internet connection and try again. | Try again | No connection |
| **Everything else:** no answer in time, a reply that broke off, any other Nebius error | The AI couldn't answer. Try again in a few minutes. If it keeps happening, check your Nebius account. | Try again | No answer |
| Test copy with no saved answer | The AI is switched off in this test copy. Open the normal app to use it. | None | Test copy |

- **The texts follow the real error.** Our `Network` error can't be used for "You may be offline" as it is: it
  also covers broken-off and unreadable replies (`crates/core/src/provider/client/errors.rs:42-61`). A failed
  connection needs its own kind.
- **When we don't know the cause, we don't guess.** What Nebius answers for an unpaid account is unknown, so it
  gets the "everything else" text.
- **The Deny text is for the signed release.** On a build from source, click Allow instead (§1).
- **If it fails in the middle of a run,** the same table gives the text.
- **One function makes these texts** for the chat, Settings and the footer, so they can't drift apart. Today
  they come from three places: `crates/app/src/backend.rs:104-115`, `crates/app/src/library.rs:630` and
  `crates/app/src/agent_panel/run.rs:246-256`. All three go.
- **No other text reaches the user.** No server text, no codes, no "replay" or "cassette".
- **To test with the owner:** that a wrong key gets a 401 on the model list. A made-up key is enough. A removed
  model is known to give a 404 on a normal call (`docs/spikes/provider.md`, addendum).

## 4. Where the key goes in our code

I followed the key from Keychain to the request. I found no place that writes it to a file or a log. The gaps
are finding 1, `base_url` (§1), and server text, on screen and through the debug switch.

| Place | Today | Test to add |
|---|---|---|
| Our own types (`key.rs:54-58`, `client.rs:65-72`) | Never print it | Exists |
| rig, the library that sends it | Hides it when printed (`rig-core-0.47.2/src/wire/secret.rs:38-48`) | Printing the built model shows no key |
| Address | `base_url` allows any address, even `http://` | `base_url` is removed. The live address is the fixed Nebius one |
| Redirects (`client.rs:129-131`) | Off | A second server gets no request |
| Server text in errors (`crates/core/src/provider/client/errors.rs:98-105`) | Shown to the user. A server could repeat the key in it | A reply that repeats the key never reaches the screen or terminal |
| Debug switch `AIDM_SHOW_PROVIDER_ERRORS=1` (`crates/cli/src/classify_cmd.rs:315-318`) | Prints the server's raw reply in the terminal. A server could repeat the key in it | Cut the key out before printing. The same reply, with the switch on, shows no key |
| Crash output | I found no crash message that prints the key. Bad characters, which would crash the sending code, are refused first (`key.rs:27-33`). What macOS puts in its own crash reports: not checked | Every key and provider error, printed with a made-up key, shows no key |
| Clipboard | The user copies the key once. Other apps can read it until something else is copied | None. Step 5 in Settings tells the user to copy something else. Clipboard history apps may keep it. Accepted |
| Logs and traces (`crates/core/src/telemetry.rs:79`) | No key, no server text | Search both for the key after a failed call |
| Recordings (`crates/core/src/provider/cassette.rs:110-117`) | No key. A reply that repeats it would be saved | Such a reply is not saved |
| Other programs we start (`sips`, `qlmanage`) | Get file paths only | None needed |
| Memory | Stays until the app reuses it. Same in the libraries | None. Accepted |

From Zed we copy one idea: a key belongs to one address and is never sent to another
([code](https://github.com/zed-industries/zed/blob/f8d55a03a6e2e625a8e26b69aee45035e07a6e0f/crates/language_model/src/api_key.rs#L103-L131)).

## 5. Question for the owner

**Will you get an Apple Developer ID?** Without it, "only our signed app" can't be met, and macOS asks each time.
*Suggested: yes, before the first release.*

## 6. Tickets after approval

1. With the owner: try a made-up key on Nebius's model list (§3).
2. Core: remove `base_url` (three CLI tests use it to stay off the network and need another way), no server text
   on screen, an error kind for a failed connection, the key cut from the debug switch, and the tests in §4.
3. App: the one check and its texts (§3), and the Settings row (§2). Remove the paste box and its code.
4. Evals and `docpack`: read the key once and pass it on (PR #127).
5. Release: signing, then the lock test again, and check that the signed app reads the key without asking each time.
6. Docs: update the pages that describe the old Settings screen and command, and `docs/spec.md`, which still allows
   any address.
