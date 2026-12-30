<div align="center">

<img src="Resources/icon.svg" alt="Afterimage logo" width="96" height="96">

# Afterimage

**A screen recorder for macOS and Windows that saves the moment after it happened.**

[![Built with Swift and Rust](https://img.shields.io/badge/built%20with-Swift%20%26%20Rust-3cc4b4?style=for-the-badge&labelColor=141717)](#build-from-source) [![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-141717?style=for-the-badge&labelColor=141717)](LICENSE)

[![macOS 15 or later](https://img.shields.io/badge/macOS-15%2B-8e8e93?style=flat-square&logo=apple&logoColor=white)](#download) [![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=flat-square)](#download) [![Up to 240 fps](https://img.shields.io/badge/records-up%20to%20240%20fps-3cc4b4?style=flat-square)](#features) [![9 add-ons](https://img.shields.io/badge/add--ons-9-a78bfa?style=flat-square)](#add-ons)

[**Download**](../../releases) · [Screenshots](#screenshots) · [Features](#features) · [Add-ons](#add-ons) · [Shortcuts](#shortcuts) · [FAQ](#faq) · [Build from source](#build-from-source) · [Report a bug](../../issues/new)

<img src="docs/readme/hero.webp" alt="Afterimage's overlay on top of a game, a clip being trimmed in front of it, and the same clips on a phone" width="100%">

</div>

## What is Afterimage?

You just hit the shot of your life and weren't recording. Afterimage was: it keeps the last few minutes of your screen ready, and one key turns them into a clip. Normal recordings and screenshots work at the same time.

Everything happens in an overlay on top of your game. Press <kbd>⌥</kbd> <kbd>Z</kbd> to watch the clip, cut it, and copy it straight into Discord, without leaving the game for another app.

There's no account, no ads and no tracking. Your clips stay on your computer, and Afterimage only goes online for updates and the add-ons you pick.

## Screenshots

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/readme/trim.webp" alt="A clip being trimmed, with choices for the format and the sound under it" width="100%"><br><sub>Trim, and save it as something else</sub></td>
    <td align="center" width="50%"><img src="docs/readme/session.webp" alt="A long session with three bookmarked moments highlighted on its timeline" width="100%"><br><sub>A whole session, with your bookmarks</sub></td>
  </tr>
  <tr>
    <td align="center" width="50%"><img src="docs/readme/classic.webp" alt="Tiles for Instant Replay, Record and Screenshot across the top of a game" width="100%"><br><sub>The overlay in a game</sub></td>
    <td align="center" width="50%"><img src="docs/readme/add-ons.webp" alt="The Add-ons page in Settings, with the keys to draw on a clip picked" width="100%"><br><sub>Add-ons, right in Settings</sub></td>
  </tr>
</table>

### Pick your overlay

Five layouts, any accent color. Change it in **Settings → Overlay**.

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/readme/split.webp" alt="Split layout" width="100%"><br><b>Split</b><br><sub>Actions on the left, a player with your newest clip on the right</sub></td>
    <td align="center" width="50%"><img src="docs/readme/text.webp" alt="Text layout" width="100%"><br><b>Text</b><br><sub>Plain words over a soft blur, without dimming the game</sub></td>
  </tr>
</table>

<details>
<summary><b>Classic, Console and Sidebar</b></summary>
<br>
<table>
  <tr>
    <td align="center" width="33%"><img src="docs/readme/classic.webp" alt="Classic layout" width="100%"><br><b>Classic</b><br><sub>ShadowPlay-style tiles across the top, with the Gallery or Settings underneath</sub></td>
    <td align="center" width="33%"><img src="docs/readme/console.webp" alt="Console layout" width="100%"><br><b>Console</b><br><sub>One solid panel: actions and capture info beside the clip and a filmstrip</sub></td>
    <td align="center" width="33%"><img src="docs/readme/sidebar.webp" alt="Sidebar layout" width="100%"><br><b>Sidebar</b><br><sub>Slides in from the right, in light, dark or matching your system</sub></td>
  </tr>
</table>

</details>

## Download

| System | File on the [releases page](../../releases) | Needs |
|---|---|---|
| **macOS** | `Afterimage-<version>-macOS.dmg` | macOS 15 Sequoia or later, Apple silicon or Intel |
| **Windows** | `Afterimage-<version>-Windows-x64-Setup.exe` | Windows 10 version 2004 or later, 64-bit |

<details>
<summary><b>Installing on a Mac</b></summary>

1. Open the `.dmg` and drag **Afterimage** into **Applications**.
2. The app isn't notarized, so the first time, **right-click Afterimage → Open → Open**. If macOS still blocks it, click **Open Anyway** in System Settings → Privacy & Security.
3. Allow **Screen & System Audio Recording** when asked, then quit and reopen Afterimage.

A welcome screen then helps you pick a layout, the replay length and your shortcuts. If you have OBS Studio or Streamlabs Desktop, it can copy your settings from there.

</details>

<details>
<summary><b>Installing on Windows</b></summary>

Run the installer. Windows may say it protected your PC, because the certificate isn't one it knows: click **More info → Run anyway**. It installs just for you, without an administrator. Press <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Z</kbd> to open Afterimage, and remove it in Settings → Apps. Your clips are kept.

The Windows app is new, so expect some bugs. Please [report them](../../issues/new).

</details>

<details>
<summary><b>Permissions on a Mac</b></summary>

| Permission | When it's needed |
|---|---|
| Screen & System Audio Recording | Always. macOS applies it only after you reopen Afterimage. |
| Microphone | If you turn on "Record microphone" |
| Login Items | If you turn on "Open Afterimage at login" |
| Files and Folders | If you save clips to Desktop, Documents or Downloads |
| Input Monitoring | Only for the Keys and clicks add-on, if macOS asks |

</details>

<details>
<summary><b>Updates</b></summary>

Afterimage checks GitHub for a new version when it starts. Click the notice to update. Afterimage downloads the release, makes sure it's signed with the same certificate as your copy (anything else is refused), then swaps itself out and reopens. You can turn the check off, or check now, in Settings → General.

</details>

<details>
<summary><b>Uninstall</b></summary>

Settings → General → **Uninstall Afterimage…** permanently deletes the app, other copies of it, downloaded Afterimage installers, its settings and caches. It also resets its permissions and removes its login item. **Your clips are kept.** You'll see the list before anything is deleted.

</details>

## Features

### Capture

**Instant Replay** keeps the last 15 seconds to 20 minutes and saves it with one key. Nothing is re-encoded, so it's there almost at once. **Recordings** and full-resolution **screenshots** run alongside it.

**Long replays** go back hours. Older footage of your games is kept on the drive, up to a limit you set, and the save key bookmarks the moment instead of saving a clip. Turn Instant Replay off and you get the whole session, with your bookmarks highlighted under the player. Double-click one to change it.

Record a whole display or **just one app**, with only its windows and sound. Video is H.264 or HEVC at up to 240 fps on Mac and 360 fps on Windows, made by the hardware encoder, so it stays light on the CPU and GPU while you play. System sound and your mic can share a track or have their own. Each game can have its own resolution, frame rate and quality.

### Edit

**Trim** a clip without re-encoding it, and choose which sounds stay in it and how loud. You hear your choice while you trim. The original is always kept. Add-ons put more under **Save as**: MP3, GIF, 4K, H.264 and HEVC.

**Motion blur** blurs what moves, with [f0e's blur](https://github.com/f0e/blur), a separate program that Afterimage downloads if you ask for it. **Stop** ends a blur early. **Keys and clicks** draws what you pressed on the clip. You pick which keys and buttons, others are never looked at, and it only runs while a game is in front.

### Share

**Copy** puts a clip on the clipboard, ready to paste into Discord. Clips over your upload limit (Settings → Saving) are shrunk to fit first. You can also save a single frame, or drag a clip straight out of the overlay.

**Phone access** shows your clips on a phone on the same Wi-Fi: scan a QR code to watch, download and trim them, and to see your sessions and bookmarks. It's off by default. The page can only add trimmed copies, never change or delete a clip, and its address holds a random key.

### Keep it tidy

New clips go into a folder for each game, plus `Sessions`, `Blur` and `Upscaled`. **Favourites** can have a copy in a second folder, and deleting has an **Undo**. When a game closes, **Session recap** offers its new clips to keep or delete. Old clips and sessions can go to the Trash by themselves, or be deleted for good, if you turn that on.

## Add-ons

Install only the extras you want in **Settings → Add-ons**. They live in [afterimage-addons](https://github.com/browneie/afterimage-addons).

| Add-on | What it does | Mac | Windows |
|---|---|:-:|:-:|
| **Save as MP3** | Adds MP3 to **Save as** in Trim | ✓ | ✓ |
| **Save as GIF** | Adds GIF to **Save as** in Trim, for up to 20 seconds | ✓ | ✓ |
| **4K upscaler** | Enlarges a clip with sharp pixels, so it looks better on YouTube | ✓ | ✓ |
| **Clip converter** | H.264, HEVC and, on Windows, AV1. Also turns MKV into MP4 from the menu bar or tray | ✓ | ✓ |
| **Keys and clicks** | Draws the keys and clicks you pick on a clip | ✓ | ✓ |
| **Phone access** | Watch, download and trim clips on a phone on the same Wi-Fi | ✓ | ✓ |
| **Session recap** | When a game closes, offers its new clips to keep or delete | ✓ | ✓ |
| **Motion blur** | Blurs what moves in a clip, with [f0e's blur](https://github.com/f0e/blur) | Apple silicon | ✓ |
| **OBS game capture** | Records a game directly, also in exclusive fullscreen | | ✓ |

Want to make your own? [Here's how](https://github.com/browneie/afterimage-addons/blob/main/CONTRIBUTING.md).

## Shortcuts

They work while a game has focus. These are the Mac's.

| Keys | Action | Keys | Action |
|---|---|---|---|
| <kbd>⌥</kbd> <kbd>Z</kbd> | Show or hide the overlay | <kbd>⌥</kbd> <kbd>F1</kbd> | Take a screenshot |
| <kbd>⌥</kbd> <kbd>F10</kbd> | Save the replay | <kbd>⌥</kbd> <kbd>⇧</kbd> <kbd>G</kbd> | Open the Gallery |
| <kbd>⌥</kbd> <kbd>⇧</kbd> <kbd>F10</kbd> | Turn Instant Replay on or off | <kbd>⌥</kbd> <kbd>⇧</kbd> <kbd>S</kbd> | Open Settings |
| <kbd>⌥</kbd> <kbd>F9</kbd> | Start or stop recording | | |

In the player, <kbd>Space</kbd> plays or pauses, <kbd>←</kbd> <kbd>→</kbd> step a frame, <kbd>M</kbd> mutes and <kbd>Esc</kbd> goes back or closes.

On Windows, <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Z</kbd> opens the overlay, <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>S</kbd> saves the replay, <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>R</kbd> starts or stops recording and <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>P</kbd> takes a screenshot.

Change them in **Settings → Hotkeys** (**Shortcuts** on Windows): click one and press the new keys, or press Esc to remove it. On a Mac keyboard you may need to hold <kbd>fn</kbd> for F-keys.

## FAQ

<details>
<summary><b>Where are my clips?</b></summary>

In `~/Movies/Afterimage` on a Mac and `Videos\Afterimage` on Windows, in a folder for each game, `Sessions`, `Blur` or `Upscaled`. **Clips folder** in the overlay opens it, and Settings → Saving changes it.

</details>

<details>
<summary><b>Why is my replay a little longer than I set?</b></summary>

Clips have to start on a keyframe, so a replay can be up to a second longer.

</details>

<details>
<summary><b>My clips are black or silent after an update</b></summary>

On a Mac, remove Afterimage from the Screen Recording list in System Settings, add it again, and reopen it.

</details>

<details>
<summary><b>Why can't my friends hear my mic?</b></summary>

With the mic on a separate track, VLC, browsers, Discord and most phones play only the first one, which is the system sound. Mix them into one track in Settings → Audio.

</details>

<details>
<summary><b>The video stands still for a moment</b></summary>

When nothing on screen changes, macOS sends no new frames, so the video holds the last one.

</details>

<details>
<summary><b>My game pauses when I open the overlay</b></summary>

The overlay takes focus, so games that pause without it, like Minecraft, will pause. The shortcuts for saving, recording and screenshots don't.

</details>

<details>
<summary><b>Something went wrong. Where's the log?</b></summary>

On a Mac it's `~/Library/Logs/Rewind/rewind.log`. It stays on your computer, and names apps you captured and clips, so look through it before you share it.

</details>

## Build from source

The Mac app is written in Swift and needs Xcode 16 or later. The Windows app is written in Rust: run `cargo build --release` in [`windows`](windows).

```bash
./build.sh            # build/Afterimage.app for this Mac
./version.sh X.Y.Z    # set the version number in every file that has it
./make-icons.sh       # redraw every icon from Resources/icon.svg
./release.sh 1.0.1    # universal, signed .dmg in dist/
.build/release/Afterimage --selftest /tmp/afterimage-test   # test capture → encode → MP4 without screen permission
```

<details>
<summary><b>Signing</b></summary>

Builds are signed with an "Afterimage Release" certificate from your keychain (not in this repo), falling back to an Apple Development certificate. Set `SIGN_IDENTITY=-` to sign ad-hoc. Keeping the same certificate means macOS keeps Afterimage's Screen Recording permission across updates, and the updater only accepts apps signed with it.

</details>

### Releasing

<details>
<summary>Both files are in the draft before anyone can see it.</summary>

1. `./version.sh X.Y.Z`, commit, tag it `vX.Y.Z` and push both.
2. `./release.sh X.Y.Z`, then `gh release create vX.Y.Z --draft --notes-file notes.md dist/Afterimage-X.Y.Z-macOS.dmg`.
3. The Windows check builds, signs and tests the installer. When it's done, `gh run download -n Afterimage`, then `gh release upload vX.Y.Z Afterimage-X.Y.Z-Windows-x64-Setup.exe`.
4. `gh release edit vX.Y.Z --draft=false`.

</details>

## Contributing

Start with [AGENTS.md](AGENTS.md): the rules, and where everything about how Afterimage works is written down. Sizes, roundness and text for the overlay are in [`Theme.swift`](Sources/Afterimage/Theme.swift). If your idea is an extra, it's probably an [add-on](https://github.com/browneie/afterimage-addons/blob/main/CONTRIBUTING.md).

## License

[GPL-3.0](LICENSE). You can use, change and share Afterimage, but a changed version that you share has to come with its source code, under the same licence.

Copyright (c) 2026 browneie and contributors.
