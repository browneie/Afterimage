# Dependencies

Afterimage relies on as little as possible. That keeps it small and leaves few places for a security problem to come from.

## macOS

No packages. Only what comes with macOS: ScreenCaptureKit, VideoToolbox, AVFoundation, Core Audio, SwiftUI and AppKit, Carbon (hotkeys only), Network (phone page) and Security (checking updates).

## Windows

| Crate | For |
|---|---|
| `gpui`, `gpui_platform` | the interface. `windows/vendor/gpui_renderer_d3d11` is a changed copy of its renderer |
| `windows`, `windows-core` | Windows' own capture, encoding, sound and Direct3D |
| `embed-resource` (only for building) | the icon of `Afterimage.exe` |
| `anyhow`, `serde`, `serde_json`, `async-channel`, `raw-window-handle` | errors, settings, messages between threads, the window's handle |
| `image` | GIF and PNG |

**Optional, at the user's choice:** OBS Studio. Game capture runs the hook from the user's own OBS install. Afterimage doesn't include any OBS files. OBS is GPL-2.0 or later, which fits Afterimage's GPL-3.0.

The user can also let Afterimage install OBS Studio, with winget.

## Both, at the user's choice

**f0e's blur** 2.45 (GPL-3.0), for motion blur in Trim. Afterimage downloads the official release when the user asks, checks its SHA-256, and runs it as a separate program. Nothing of it is in Afterimage. The version Afterimage knows is in `BlurRelease` (`Blur.swift`, `online.rs`). Newer ones are listed in `afterimage.json` in `browneie/afterimage-addons`, which Afterimage reads when it installs blur and with its own update check. To offer a newer version, try it with both apps, then change its version, addresses and checksums there.

**Add-ons** from `browneie/afterimage-addons`, only the ones the user installs. They're programs of their own, checked against the SHA-256 in that repository's `afterimage.json`.

## Building and releasing

| | For |
|---|---|
| Inno Setup 6.7 or later | the Windows installer |
| `actions/checkout`, `actions/upload-artifact` | GitHub's checks and Windows builds, locked to an exact commit |

## Services

- **`browneie/afterimage-addons` and f0e/blur's releases on GitHub**, when the user opens Settings → Add-ons, installs an add-on, or has one and Afterimage checks for updates. blur itself also looks for its own updates when it runs.
- **GitHub's releases API**, to check for updates. It can be turned off in Settings. The Windows app can also read the releases page when the API doesn't answer.

## Adding or updating one

1. Check that the system, the standard library or code already here can't do it in a few lines.
2. Check that it's maintained, that its licence fits, and that GitHub lists no advisories for it.
3. Add it here with the reason.
4. For a GitHub action, use the full commit, with the version in a comment.
