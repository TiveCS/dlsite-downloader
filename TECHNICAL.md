# How it works (technical)

This document explains the **mechanics** that let the app download a *single*
original file out of a multi-gigabyte DLsite work without downloading the whole
thing. Audience: developers who want insight into *why* the approach works.

Out of scope here: code/module layout and project structure — that belongs in a
separate architecture doc. This file is only about the download mechanism.

The reference implementation of the core flow is the standalone script
[`range_probe.py`](range_probe.py); the production version lives in the Rust
crate `app/crates/dl-core`.

---

## The core problem

DLsite exposes purchased content two ways, and **neither** offers "download
this one original file" directly:

| Path | Granularity | Quality |
|------|-------------|---------|
| **DLsite Play** (`ziptree.json` + `optimized/<hash>`) | per-file | web-optimized only (audio → MP3, images recompressed), cached into browser storage |
| **Site download** (`api/v3/download`) | whole work | original, but one giant archive |

So the platform gives you **either** per-file *optimized* **or** whole-work
*original* — never per-file *original* through any UI or API. The feature exists
nowhere you can click. The trick is to drop one layer down, to the **HTTP + ZIP**
level, where it *is* possible.

---

## Key insight: a ZIP is randomly addressable over HTTP

Two facts combine into the entire feature:

1. **A ZIP stores each file independently.** The archive is a sequence of
   locally-compressed entries followed by a *central directory* index at the very
   end. Each directory record holds an entry's compression method, sizes, and the
   **byte offset** of its data within the archive. Inflating file *B* never
   requires reading file *A*.

2. **DLsite serves the archive over range-capable HTTP** (CloudFront). A
   `Range: bytes=START-END` request returns `206 Partial Content` with exactly
   those bytes — verified live, and consistent with the official client's
   resumable downloads.

```
[ entry A data ][ entry B data ][ entry C data ] … [ CENTRAL DIRECTORY ][ EOCD ]
  ^compressed     ^compressed     ^compressed         records of (name,          points back to
   independently   independently   independently        method, sizes, offset)    the directory
```

Put together: read the directory at the tail → look up the offsets/sizes of the
files you want → `Range`-fetch just those slices → inflate locally. Bandwidth ≈
the sum of the *selected* compressed sizes, not the whole archive. This is the
well-known "remote zip" technique applied to DLsite's signed archive.

> Concrete: picking one 180 MB track out of a 1.9 GB work transfers ~180 MB
> (plus a few KB of directory reads), not 1.9 GB.

---

## Step 1 — Authentication (cookies, never a password)

Login runs in an **incognito WebView** pointed at
`https://play.dlsite.com/login`, driving DLsite's real SSO (vivION) — credentials,
captcha, and 2FA all happen on DLsite's own pages. On success the WebView's
cookie jar holds the session cookies (`__DLsite_SID`, `play_session`, `jwt`, …).

The app reads those cookies out of the WebView, keeps only the auth-relevant
ones (dropping analytics cookies so the blob fits Windows Credential Manager's
2560-character limit), and stores the resulting string in the **OS keychain**.
Every HTTP request afterward goes through a `reqwest` client whose cookie jar is
seeded from that string.

Two non-obvious points:

- **WebView2 `cookies()` deadlocks** if called on the async runtime thread on
  Windows, so cookie extraction is done on a dedicated blocking thread.
- **Incognito** means nothing persists between logins, so logout → re-login can
  switch accounts with no leftover SSO state.

Why `play.dlsite.com/login` specifically: that entry point runs the full login
*and* mints the `play_session` cookie and lands back on `play.dlsite.com`, so a
single flow yields a session that's immediately valid for the content + download
APIs (validated by polling `api/v3/content/count`).

---

## Step 2 — Resolving the signed archive URL

The download target isn't static; it's the end of a short redirect chain that
produces a short-lived, signed CloudFront URL:

```
GET https://play.dlsite.com/api/v3/download?workno=RJxxxxxx   (session cookies, Range: bytes=0-0)
  └─ 302 → https://www.dlsite.com/home/download/=/product_id/RJxxxxxx.html
       └─ 302 → https://download.dlsite.com/get/.../RJxxxxxx.zip   →  206 Partial Content
```

The client follows the chain **manually** (automatic redirects disabled) while
carrying cookies and a probe `Range: bytes=0-0`, and reads the **total archive
size** from the final response's `Content-Range: bytes 0-0/<total>` header.

What matters about this URL:

- **Auth is by cookie, not by URL.** The final `download.dlsite.com` link has no
  signature in its query string; CloudFront authorizes via the session cookies
  carried along the chain. Copying the bare URL elsewhere yields `403`.
- **It's short-lived.** Mid-download, a `Range` request can begin returning `403`
  once the authorization lapses — handled in Step 6.
- A work may instead resolve to a **split** (`/home/download/split`) or **serial**
  (`/home/download/serial`) page; these are detected and reported rather than
  mis-parsed as a ZIP.

---

## Step 3 — Reading the central directory remotely

With the total size known, the index is read **without** downloading the archive
body:

1. `Range`-fetch the **last 64 KB** (the tail).
2. Find the **End Of Central Directory** record (`PK\x05\x06`), which stores the
   central directory's offset and size.
3. `Range`-fetch the central directory and parse each record (`PK\x01\x02`):
   name, compression method, compressed size, uncompressed size, and
   local-header offset.

### ZIP64 (works larger than 4 GB)

Classic ZIP fields are 32-bit. When a value overflows, ZIP writes a sentinel
`0xFFFFFFFF` and stores the real 64-bit value elsewhere:

- If the EOCD's directory offset/size is sentinel, follow the **ZIP64 EOCD
  locator** (`PK\x06\x07`) → **ZIP64 EOCD record** (`PK\x06\x06`) for the 64-bit
  directory offset/size.
- Per entry, when compressed/uncompressed size or local-header offset is
  sentinel, the real 64-bit values come from that entry's **ZIP64 extra field**
  (id `0x0001`), read in the fixed order: uncompressed, compressed, offset.

Most voice/ASMR works are 5–20 GB, so without ZIP64 the common case would fail.

### Filename encoding (CP932)

DLsite ZIP entry names are **Shift-JIS / CP932**, with the ZIP UTF-8 flag bit
(`0x0800`) **unset**. They must be decoded as CP932; using UTF-8 or a Western
code page yields mojibake — e.g. `■1_本編『SEありWAV』` becomes `üyï╔ë╣üz…`
(exactly what a naive extractor produces). The UTF-8 flag is honored when set,
otherwise CP932 is used.

---

## Step 4 — Selecting files

The UI builds a folder tree from the entry paths (tri-state folder checkboxes).
Two sizes are surfaced because they differ and both matter:

- **Original size** = the entry's *uncompressed* size — what ends up on disk.
- **Download size** = the entry's *compressed* size — what crosses the wire.

For WAV, compressed is ~75–80% of original, so the "to download" total is the
**compressed** sum of the selection — the true bandwidth cost, a small fraction
of the full archive.

The selection is keyed by **central-directory entry index**, which the backend
maps directly back to the entry it must range-fetch. (The Play `ziptree.json`
carries nicer metadata like track durations and clean UTF-8 names; it could feed
a richer tree later, but the central directory is the source of truth for the
byte offsets the download needs, and the paths line up one-to-one.)

---

## Step 5 — Downloading one entry

For each selected entry:

1. `Range`-fetch its **local file header** (`PK\x03\x04`). The local header's
   name/extra lengths can differ from the central directory and determine where
   the compressed data actually begins:
   `data_start = local_header_offset + 30 + name_len + extra_len`.
2. `Range`-fetch exactly `[data_start, data_start + compressed_size - 1]` as a
   **stream**.
3. Pipe the stream through a streaming **DEFLATE** inflater (method 8), or write
   bytes verbatim for **stored** (method 0), into a temporary `.dlpart` file,
   emitting byte-progress as chunks arrive.
4. Verify the inflated length equals the expected uncompressed size, then
   atomically rename `.dlpart` → final path.

Streaming rather than buffering keeps memory flat regardless of file size and
lets the UI show a live percentage even for hundreds-of-MB tracks.

Output mirrors the archive under a per-work folder:
`<root>/[RJxxxxxx] Title/<zip subpath>`. The ZIP's own top-level folder is
dropped (it's inconsistent across works — sometimes the title, sometimes a label
like `■1_本編『SEありWAV』`), and each path segment is sanitized for Windows.

---

## Whole-work download

"Download All Contents" skips the central-directory dance entirely: it streams
the **full byte range** (`0 … total-1`) of the resolved archive straight to
`<root>/[RJxxxxxx] Title.zip`, with no inflate. The bytes stay **compressed**, so
this is *smaller* than extracting every file (and the size is known up front from
`Content-Range`, shown on the button). It shares the same robustness as per-file:
skip-if-present, retry, signed-URL refresh on `403`, and cancellation.

So per work you choose: per-file (range-fetch selected entries, inflated to real
files) or whole-archive (one compressed `.zip`).

## Step 6 — Robustness: skip, retry, refresh, cancel

- **Skip / resume.** Before downloading, if the final file already exists with the
  correct uncompressed size, it's skipped. Re-running a batch after an
  interruption only fetches what's missing — resume at file granularity.
- **Retry with backoff.** Each file gets up to 3 attempts with exponential
  backoff, covering transient network errors. The `.dlpart` is discarded between
  attempts (DEFLATE has no cheap mid-stream resume, so a failed file restarts).
- **Signed-URL expiry.** A `403` — on the initial open *or mid-stream* — triggers
  a **re-resolve** of the entire redirect chain (Step 2) to mint a fresh URL, and
  the attempt restarts against it. This is what lets long or highly-parallel
  batches outlive the URL's short lifetime.
- **Cancellation.** A shared atomic flag is polled between chunks and before each
  file starts; setting it stops the batch promptly and removes partial `.dlpart`
  files.

Downloads run with a configurable **concurrency** — a semaphore caps how many
files stream at once. Aggregate progress, speed, and ETA are derived from the sum
of per-file received bytes.

---

## Limits and non-goals

- **Per-file works only for ZIP archives.** Legacy `.rar`/`.exe`/split packages
  don't expose independent, range-addressable entries this way.
- **HLS video** can't be pulled as a single original file.
- **No mid-file DEFLATE resume** — resume is per file, which covers the real case
  (interrupted batches) without the complexity of checkpointing inflate state.
- The app only ever touches works the signed-in account has **purchased**.
