# Context: dlsite-downloader

Tool to download a user's own purchased DLsite content (audio/ASMR, video, manga, etc.).

## Glossary

### Work
A single purchased DLsite product, identified by a `workno` / product ID (e.g. `RJ012345`). Has metadata (title, maker, type) and downloadable content.

### Download (the only mode we build)
Download the **original full-quality files** via the `play.dlsite.com/api/v3/download` endpoint. Resolves to a whole-work archive — one of:
- **Direct**: entire work as one file/archive.
- **Split**: one zip split into numbered parts (`.001`, `.002`, …) that must be rejoined/extracted.
- **Serial**: archive plus serial-number keys.

The whole work downloads as one blob (the "17 GB" case). This is the only path that yields original `.wav`/`.flac`.

**Resolve/auth chain (verified live, 2026-06-01):** `GET play.dlsite.com/api/v3/download?workno=` → 302 → `www.dlsite.com/home/download/=/product_id/<workno>.html` → 302 → `download.dlsite.com/get/.../<workno>.zip` (`206`, range-capable). **Session cookies alone authorize it** (`__DLsite_SID`, `play_session`, `jwt`); follow the 3xx chain carrying cookies. No CloudFront signed-cookie step needed. Reference impl: `range_probe.py`.

### Ziptree
`ziptree.json` from the Play API. Contains the work's **folder tree + real filenames** (e.g. `Track01_....wav`), per-file `type`/duration/metadata, and a `playfile` map keyed by hashname. Confirmed from the user's own network capture (work `RJ01401328`): even WAV works list `.wav`/`.vtt` names here. **Used for the selection UI only** — its downloadable bytes are optimized MP3, never original (the user verified: downloading a `.wav` hits the `optimized/` endpoint and returns MP3-sized data, browser-cached, not a real file).

### Remote-zip range fetch (the per-file mechanism)
The whole-work `.zip` (from `api/v3/download` → redirect) is served over **range-capable HTTP** (CloudFront, `Accept-Ranges`/`206`). A ZIP stores each file independently with a central-directory index at the tail. So: read the tail → get every file's byte offset/size → range-fetch only the selected files → original `.wav`/`.flac` on disk, transferring only the picked bytes (not the whole 17 GB).

### Selection join
Selection happens on the **ziptree tree** (clean UTF-8 names, durations, original sizes — shown instantly, no need to touch the big zip). Download happens via **central-directory entries** in the zip (byte offset + compressed size). The two are matched by **full path equality**.

Validated on `RJ01617970` (real ziptree + real zip):
- ziptree full path (folder path + filename) `<title>/01 本編/wav/04b.…wav` **equals** the zip internal path exactly — **both include the work-title top-level folder**, so no prefix stripping needed.
- ziptree `playfile.length` (e.g. `577977644`) **equals** the zip entry's *uncompressed* size — a reliable secondary match key.
- **Important size distinction:** ziptree `length` is the **original uncompressed** size; the **transfer** size is the zip entry's **compressed** size (DEFLATE). E.g. `04b…wav` = 551 MB original → 412 MB on the wire; `01…wav` = 234 MB → 176 MB. The selection UI should show original size from ziptree and true download size from the zip central directory.

### Byte offsets
Byte position of a file comes **only** from the ZIP central directory (`header_offset`), never from the ziptree. The ziptree has no offsets — its folder/file order roughly mirrors the zip but must not be used to compute positions.

### Filename encoding
DLsite zip entry filenames are **Shift-JIS / CP932**, with the ZIP UTF-8 flag bit (`0x0800`) **unset**. Decode as cp932 (fallback to the flag when set). Decoding as UTF-8/Western produces mojibake — this is the cause of the garbled extract folder name the user saw from a generic extractor.

## Key constraint (decided)

**DLsite's UI/APIs expose either per-file (optimized MP3) OR whole-work (original) — never per-file original directly.** But the whole-work `.zip` is range-capable, so per-file original is achievable at the HTTP layer via remote-zip range fetch.

**Decision:** download **specific original-quality files** by reading the whole-work zip's central directory and range-fetching only the selected entries. Bandwidth ≈ sum of selected files, not the whole work.
**Also shipped — "Download All Contents":** stream the entire archive verbatim to `[RJxxxx] Title.zip` (no inflate). Kept compressed → smaller on disk/wire than extracting everything; size shown up front. Same robustness (skip/retry/refresh/cancel).
**Fallbacks:** split-zip works (range across the right part), and legacy `.rar`/`.exe` archives (no clean per-file → whole-work download).

## References
- `dlsite-async` (Python): https://github.com/bhrevol/dlsite-async — implements metadata + optimized mode.
- `dlsite-manager` (Rust/Tauri): https://github.com/AcrylicShrimp/dlsite-manager — implements original mode (v3 download, split/serial, resume, extraction).
