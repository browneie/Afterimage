# Coding standards

Match the code around you. This is what that code does.

## Both apps

- **Small and direct.** One type per job. No protocol, interface or wrapper with a single use. Few settings.
- **Reuse first.** The other app often has the same feature solved already; port it with the same names.
- **Comments say why**, in plain words and full sentences: what a caller has to know, or what went wrong the other way. `///` on types and anything not obvious. No comments that repeat the code.
- **A shortcut with a known limit** gets a comment: `shortcut: <the limit>; <what to do when it matters>`. Add it to TECHNICAL_DEBT if a user could notice it.
- **Text users see** is short and friendly, and says what to do: "The drive is almost full. Make some room before recording." No jargon, no blame.

### Errors

- A failure the user should know about: `Toast.error` / `Toast.Error`. On the Mac this also writes to the log; on Windows, log it too.
- A failure they needn't know about: `Log`.
- Ignoring an error (`try?`, `catch { }`) is only for clean-up or something optional, and needs a comment unless it's obvious.
- Throw `AppError` / `AppException` with a message a user can read.
- The log names apps and clips. Never log keys pressed, sound, picture contents or the phone page's key.

### Files

- Write to a temporary name in the same folder, then rename.
- Before replacing or removing a user's file, move the old one to the Trash or Recycle Bin.
- Check for a taken name before writing.

### Speed

- Nothing slow on capture threads, and no work for every frame that can be done once.
- Measure before and after changing something for speed, and write the numbers down.

## Swift

- Swift 5 language mode, no packages.
- Interface and `Controller` code is `@MainActor`. Classes used from capture threads are `@unchecked Sendable` and guard their state with an `NSLock`.
- Real-time work uses dispatch queues named `rewind.<job>`; the rest uses `async`.

## Rust

- Errors go up with `anyhow` and a sentence the user could read. Nothing is unwrapped that can fail on someone's PC.
- `unsafe` stays around the Windows calls that need it.
- What doesn't need Windows stays free of it, so `cargo test` runs on a Mac too.

## Tests

- The Mac's `SelfTest` holds its tests; the Windows ones are next to the code, and `autotest.rs` runs on a real PC. Print what was measured, and print `FAIL` with the reason when it's wrong.
- A fixed bug gets a check that would have caught it.
- Give both apps the same examples when they share the rule, as the cleanup tests do.
- Never point a test at the user's clips folder or settings.

There's no formatter or linter. The style is consistent without one, and reformatting everything would bury the history.

## Commits

- Lowercase, saying what changes for the user: `keep recordings through a full drive or a crash`. Start with `mac:` or `windows:` when it's only one app.
- No names of tools, and no co-author lines for them.
- One change per commit where that's practical.
