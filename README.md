# DLsite Downloader

Download **specific files** from your own purchased DLsite works — at **original quality** — without downloading the whole multi‑gigabyte archive.

Tired of grabbing a 17 GB work just to get a few `.wav` tracks? This app lets you tick exactly the files you want and downloads **only those bytes**.

> For your **own purchased** content only.

---

## Features

- 🎯 **Pick exact files** — browse a work's folder tree, check the tracks/images you want.
- 💾 **Original quality** — real `.wav` / `.flac` / `.mp3` / images, not the compressed Play stream.
- ⚡ **Only what you pick** — downloads just the selected files' bytes (not the full archive), so it's fast and small.
- 📦 **Or grab everything** — "Download All Contents" saves the whole work as its compressed `.zip` (shows the size up front).
- 🚀 **Parallel downloads** — configurable, with live progress, speed, and ETA.
- ⏯️ **Resume & cancel** — already-downloaded files are skipped on re-run; failed files retry automatically; cancel anytime.
- 🔑 **Easy login** — sign in through the real DLsite page (captcha / 2FA supported). Session is stored securely in Windows Credential Manager.
- 🔄 **Auto-update** — the app updates itself when a new version ships.

---

## Install (Windows)

1. Go to the [**Releases**](https://github.com/TiveCS/dlsite-downloader/releases/latest) page.
2. Download the installer:
   - `dlsite-downloader_x.y.z_x64-setup.exe` (recommended), or
   - `dlsite-downloader_x.y.z_x64_en-US.msi`
3. Run it.

> **SmartScreen warning?** The app isn't code-signed with a paid certificate, so Windows may say *"unknown publisher"*. Click **More info → Run anyway**. Updates after the first install are verified by the app's own signature.

---

## How to use

1. **Open the app** → click **Open DLsite login** → sign in on the popup. Your library loads automatically.
2. **Pick a work** from the left list (filter by title or `RJ` code).
3. **Choose files** — expand folders, tick individual files, or use **Select .wav / .flac / .mp3 / All**. Folder checkboxes select everything inside.
4. Set the **output folder** (📁 picker) and **parallel** count at the bottom.
5. Click **Download N** for the selected files, or **Download All Contents** to save the whole work as one compressed `.zip`. Watch progress / speed / ETA in the bottom panel.

Re-running a download **skips files already on disk**, so an interrupted batch resumes where it left off. Use **Cancel** to stop anytime.

Files are saved to:

```
<output folder>/[RJxxxxxx] Work Title/<original folders>/track.wav
```

### Switching accounts

Click **Log out** (top-right) → log in with a different account. Nothing from the old account is kept.

---

## Notes & limits

- **Audio / images** download great. **Video** works that stream over HLS, and a few **legacy `.rar`/split** archives, aren't supported for per-file picking yet.
- The app only ever touches works **you have purchased**.
- Your password is never seen or stored by the app — login happens in DLsite's own page; only the session cookie is kept (in the OS keychain).

---

## Privacy

- No telemetry. Everything runs locally on your machine.
- Session credentials live only in **Windows Credential Manager**, and are cleared on **Log out**.

---

## Building from source

Developers: see [`app/`](app/) (Tauri + Rust + SvelteKit). Quick start:

```bash
cd app
bun install
bun run tauri dev
```
