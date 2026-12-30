# Technical debt

Known problems and limits. Add to this when you leave something behind, and move an entry to "Settled" when it's fixed.

**High** can lose footage, break the app for many people, or needs a decision. **Medium** is noticeable or risky to leave. **Low** is a limit most people won't meet.

## High

### A crash during a recording loses it (Windows)
- **Where:** `mp4.rs`, `engine.rs` (marked `shortcut:`)
- **What:** the file's index is written last, so a crash, a power cut or Windows shutting down loses a recording or session that's still going.
- **Why it matters:** never losing footage comes first.
- **Fix:** write the index in pieces, as the Mac does.

### Much of the Windows app hasn't run on a Windows PC
- **Where:** `windows`
- **What:** recording, the replay, the overlay and the phone page worked on a real PC. Sessions, tracks for each app, game capture with OBS, keys on clips, the overlay's layouts, AV1, blur and the installer were written on a Mac. Installing, updating and uninstalling were tried with Wine.
- **Fix:** run `Afterimage.exe --autotest` on several PCs, then try what it can't: real games, and how the overlay looks.

### A crash loses bookmarks
- **Where:** `ReplayBuffer`, `LongReplay.removeLeftovers`
- **What:** a bookmark's footage is only in the long replay until that's saved, and what a crash or a power cut leaves of that is removed at the next start.
- **Why it matters:** before bookmarks, each press of the save shortcut was a clip that survived a crash.
- **Fix:** keep a list of bookmarks next to the chunks and save them at the next start.

## Medium

### Restarting after capture fails hasn't been seen working
- **Where:** `Controller.captureDied` and `CaptureEngine.stream(_:didStopWithError:)`
- **What:** replay turning itself back on, and app-sound recorders stopping, were written from reading the code.
- **Fix:** unplug a display, or restart the graphics driver, while Instant Replay is on.

### Shared rules are kept in step by hand
- **Where:** everything in [Shared rules](ARCHITECTURE.md#shared-rules)
- **What:** nothing fails if one app changes and the other doesn't. Some tests use the same examples, copied by hand.
- **Fix:** one file of examples that both self-tests read, once a mismatch actually happens or a rule changes. **Risk:** none.

### No warning about vulnerable packages
- **Where:** repository settings
- **What:** Dependabot alerts are off. Secret scanning is on.
- **Fix:** the owner turns them on under Settings → Advanced Security.

### The Text layout hasn't been tried in a real game
- **Where:** `TextLayout` in `Layouts.swift`
- **What:** on the Mac it was seen over Minecraft's title screen in a window. A click on the undimmed game should close the overlay; that wasn't tried, nor was a fullscreen game.
- **Fix:** try both before the next release.

### App sound with a headset hasn't been tried since it changed (Mac)
- **Where:** `AppTap` in `AppAudio.swift`
- **What:** with a headset that has a microphone, the app's sound is now read without the headset in the device. The layout and rate were checked, but no sound was recorded that way.
- **Fix:** before the next release, record two apps with a Bluetooth headset, join a call partway through, and play each app's track.

### Compressed sound hasn't been tried with real capture (Mac)
- **Where:** `SoundCompressor` in `AppAudio.swift`, `CaptureEngine.swift`
- **What:** tests feed it made-up sound, including a microphone that changes format. It hasn't recorded a real microphone or Bluetooth headset.
- **Fix:** record with each before the next release, and switch microphones while recording.

### Other recorders' settings are read from places they don't document (Windows)
- **Where:** `recorders.rs`
- **What:** NVIDIA, AMD and OBS don't say where they keep their settings. The names came from other open-source programs that read them, and none of it has run on a PC with those recorders. A new version of one may move something; what isn't found is skipped.
- **Fix:** try each on a real PC before the next release.

### The list of add-ons isn't signed
- **Where:** `BlurRelease` in `Blur.swift`, `Addons.swift` and `online.rs`
- **What:** Afterimage's own updates have to be signed with its certificate, but `afterimage.json` isn't. Someone who took over the GitHub account could offer a changed blur or add-on, and an add-on can do anything Afterimage can. Merging a harmful pull request without noticing does the same.
- **Fix:** sign the list with Afterimage's certificate, before the next release. The certificate can't be in the add-ons repository, so the list would be signed by hand after each merge.

### Game capture leaves out the mouse pointer (Windows)
- **Where:** `obs.rs`, `capture.rs`
- **What:** OBS's hook gives the game's picture without the pointer, and it isn't drawn on afterwards, whatever "Record the mouse pointer" says.
- **Why it matters:** menus and strategy games are hard to follow without it.
- **Fix:** draw the pointer on the picture while the game is in front and shows one.

### An app that goes full screen during a recording can lose its pointer (Windows)
- **Where:** `watch` in `engine.rs`
- **What:** a chosen app is captured another way once it fills the screen, because the usual way can hide the mouse pointer. A recording that's going keeps the way it began with, so the pointer can be gone until it ends.
- **Fix:** switch inside `Capture` without starting the encoder again.

## Low

| Where | What | Fix, when it matters |
|---|---|---|
| `LiveRecorder` (Mac) | apps first heard during a recording get no track of their own; they're still in the main sound | write app sound to a second file and join them at the end |
| `LiveRecorder` (Mac) | a recording has no sound for its first 0.05 seconds, while AAC warms up (marked `shortcut:`) | keep the last few packets from before it started |
| `ClipWriter` (Mac) | a replay's sound ends about 0.04 seconds before its picture, because the last packets are still being compressed | flush the encoder when saving |
| `Backup` | a favourite whose copy you delete from the backup folder isn't copied again | compare with the folder, if people ask |
| `ClipTags` (`span`) | only clips saved from now on can be pointed out as the same footage | compare the pictures |
| `PhoneServer` | no limit on connections, and no encryption | a limit is a few lines; encryption needs a different design |
| `Sound.swift` | a big volume boost can sound saturated (marked `shortcut:`) | a look-ahead limiter |
| both, mostly `Clips.swift` | many errors are ignored without a comment; most are harmless | check them as you touch each file |
| Overlay, hotkeys, updating | no automatic tests | try them by hand before a release |

## Settled

| When | What |
|---|---|
| before 1.0.0 | Afterimage was MIT while its OBS game capture said it had to follow the GPL |
| before 1.0.0 | a full drive or a crash lost the whole recording |
| before 1.0.0 | quitting, updating or shutting down could cut off a save |
| before 1.0.0 | cleanup could take clips renamed to something like "Replay best clutch" |
| before 1.0.0 | trimming the Mac replay's sound got slower the longer the replay was: 3.3% of a core per track at 20 minutes, 17% at an hour, now about nothing |
| before 1.0.0 | the Mac kept system sound and mic uncompressed: 23 MB a minute per track, now about 1.4 |
| before 1.0.0 | app sound tracks from the Mac were 44 ms late in players not made by Apple |
| before 1.0.0 | the Mac app had no log, and no build or test on GitHub |
| before 1.0.0 | a slow drive could fill the memory (Windows) or skip frames silently (Mac) |
