# Changelog

What changed for users, newest first. Full notes are on the [releases page](https://github.com/browneie/Afterimage/releases).

## 1.1.0 (2026-12-31)

- **Blur many clips**: pick as many as you like in Settings → Add-ons, or with **Blur Clips…** in the menu bar on a Mac, and they're blurred one after another.
- Blurring, converting and add-ons wait in a queue instead of blocking each other. The overlay lists what's running and what waits, each with a button to stop or remove it.
- The menu bar shows how far it is. On Windows, a bar on the tray icon does.
- You can change and trim other bookmarks while clips are being saved, and a finished clip no longer takes you away from what you're doing. Click its message to open it.

## 1.0.2 (2026-12-31)

- Windows: recording no longer makes the mouse pointer disappear in full-screen games.

## 1.0.1 (2026-12-31)

- Windows: the mouse pointer shows when you open Afterimage over a full-screen game.
- Windows: game capture finds current versions of OBS Studio, which it said weren't installed.
- Windows: the app has its icon in Explorer and the taskbar.

## 1.0.0 (2026-12-31)

- A new logo, menu bar and tray icon, and teal in place of green unless you picked a color.
- One player for everything, the same on Mac and Windows: the bar with your bookmarks, play, frame by frame, time and volume are always under the video, and Trim uses that same bar. M mutes.
- Shortcuts that open **Gallery** (⌥⇧G, Alt+Shift+G) and **Settings** (⌥⇧S, Alt+Shift+S), in a game or with the overlay already up. Press again to close. Change them in Settings → Hotkeys.
- A **welcome screen** the first time Afterimage is ever opened: pick a layout and color, what to record, the replay length, long replays, add-ons and shortcuts. It never shows after an update.
- It also finds OBS Studio or Streamlabs Desktop and offers to copy their settings: resolution, frame rate, codec, bitrate or the closest quality, microphone, replay length, shortcuts and clips folder. New in Settings → General on Mac, and on Windows next to NVIDIA, AMD and Xbox Game Bar.
- Motion blur can copy the settings of your own f0e blur into a preset with one click.
- **Phone access** can trim, with the same choices as on the computer: formats and quality, which sounds and how loud, keys and clicks, blur, and your add-ons. It's saved as a new file on the computer, with progress and a Stop button, and goes on when the phone locks. The page also shows your bookmarks, to jump to or trim, and has a **Sessions** filter for what long replays saved.
- Double-click a blur setting's number to type it.
- New clips are sorted into folders in your clips folder: one for each game, **Sessions** for what long replays keep, **Blur** for blurred clips and **Upscaled** for 4K ones. Clips without a game stay in the clips folder itself, and so do the ones you already have.
- On a Mac, clips of Minecraft say Minecraft instead of "java", older ones too.
- What long replays keep is now called **Session**, with its date. A part you trim out of it is named after the game it's from and the time it happened, like "Roblox 2026-12-30 at 18.22.19", also when you played several games.
- Settings → Saving can delete **sessions** by themselves after 1, 2 or 3 days, and can delete old clips and sessions for good instead of moving them to the Trash or Recycle Bin. Both are off until you turn them on. Favourites and renamed clips are kept.
- A **4K upscaler** add-on: pick **4K** under **Save as** in Trim to enlarge a clip with sharp pixels before you put it on YouTube, which gives 4K videos a much better picture. Works from your phone too.
- The clip converter add-on also turns MKV files into MP4: **Convert MKV to MP4…** in the menu bar or tray menu. It doesn't re-encode, so it's quick and looks the same. H.264, HEVC or AV1 video with AAC sound, like OBS Studio records.
