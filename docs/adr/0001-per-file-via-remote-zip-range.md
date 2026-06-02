# Per-file original download via remote-zip range fetch

## Context

DLsite exposes purchased content two ways, and neither offers per-file original-quality download directly:
- **DLsite Play** (`ziptree.json` + `optimized/` endpoint) — per-file, but only web-optimized MP3/compressed bytes, cached into browser storage. Confirmed from the user's own network capture: downloading a `.wav` track still hits `optimized/` and returns MP3-sized data.
- **`api/v3/download`** — original quality, but resolves to a whole-work archive (the "17 GB" case), no per-file.

The user's hard requirement is **specific original `.wav`/`.flac` files without downloading the whole work** (bandwidth/time is the pain).

## Decision

Fetch specific original files by treating the whole-work `.zip` as a **remote zip**: the archive is served over range-capable HTTP (CloudFront, `Accept-Ranges`/`206` — proven by the reference tool's resumable downloads). Read the ZIP's central directory from the tail of the file, obtain each entry's byte offset/size, and **range-fetch only the selected entries**, decompressing them individually. The Play **ziptree** drives the selection UI (real folder names, durations); selected paths are matched to central-directory entries by path/name.

Bandwidth ≈ sum of selected files, not the whole work.

## Considered Options

- **Play optimized per-file** — rejected: MP3 only, never original quality.
- **Whole-work download then keep wanted files** — rejected as the primary path: transfers the full archive, defeating the bandwidth goal. Retained only as a fallback.

## Consequences

- Works only for standard ZIP archives served with range support (the modern DLsite default).
- **Split-zip** works (`.001/.002…`) need the range computed across the correct part — deferred past the first build.
- **Legacy `.rar`/`.exe`** archives have no clean per-file path → fall back to whole-work download.
- The app's correctness hinges on the ziptree-path ↔ zip-entry-path join; this must be validated against real works (spike).

## Validation (work RJ01617970, real local download — 2026-06-01)

Probed the user's full-work `.zip` (1.91 GB, 20 entries) directly:
- **It is a standard ZIP.** Every entry is **DEFLATE, compressed independently** (own offset/size) — not solid, not encrypted. → range-fetch + per-entry inflate is valid. ✅ (unknown #1)
- **Per-file payoff confirmed.** Files are separate, e.g. `…/01 本編/wav/01.…wav` = ~184 MB compressed vs the 1.91 GB whole archive. Picking one track transfers ~10%. ✅
- **Internal layout**: `<title>/01 本編/wav/*.wav`, `…/mp3/*.mp3`, `…/02 イラスト特典/*.jpg`. Note the **work title is the top-level folder** inside the zip; the ziptree tree may not include that prefix → the path join must align/strip it. (unknown #3 — mostly confirmed; verify exact ziptree prefix against same work.)
- **Filenames are Shift-JIS / CP932, NOT UTF-8** (general-purpose flag bit `0x0800` is unset on every entry; raw bytes decode cleanly as cp932). The mojibake extract folder the user saw (`üyï╔ë╣üz…`) is cp932 bytes misread as a Western codepage. **The tool MUST decode zip filenames as cp932 when the UTF-8 flag is unset** — for both the selection join and output folder/file naming. Otherwise output is mojibake.
- **Range over the live signed URL: PROVEN (2026-06-01).** End-to-end probe (`range_probe.py`) ran against the real account:
  - Auth/resolve flow: `GET play.dlsite.com/api/v3/download?workno=` → 302 → `www.dlsite.com/home/download/=/product_id/<workno>.html` → 302 → `download.dlsite.com/get/.../<workno>.zip` → **`206`**.
  - **Session cookies alone authorize the chain** (`__DLsite_SID`, `play_session`, `jwt`). **No CloudFront signed-cookie dance needed** ("CloudFront cookies minted: []"). The earlier `403` was simply a bare URL with no session.
  - The client must **follow the 3xx chain** (play → www → download host) carrying cookies, and send `Range` on the request; the final host returns `206` + `Content-Range` (CloudFront omits `Accept-Ranges` on partials — harmless).
  - Read the central directory remotely (tail Range), fetched the smallest entry (`readme.txt`, 2261 compressed bytes), inflated to 4645 bytes — exact match.

`range_probe.py` in the repo root is the **reference implementation** of the working flow.

**Rust port validated (2026-06-01):** `app/crates/dl-core` (engine) + `app/crates/dl-core/src/bin/dl_probe.rs` (CLI) reproduce the flow exactly against the live account — resolve chain, remote central-dir read, cp932 names, range-fetch + raw-DEFLATE inflate of an entry, mirror-path write. Output matches the Python probe byte-for-byte. **Step 1 (bare proof) complete.** Open TODO: ZIP64 for works >4 GB.
