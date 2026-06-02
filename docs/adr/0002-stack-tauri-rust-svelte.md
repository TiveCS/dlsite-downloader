# Stack: Tauri + Rust + Svelte

## Context

The tool needs a desktop GUI (library browsing, file-tree selection, a download queue with progress) plus a download engine doing authenticated HTTP, range requests, and ZIP handling. Two reference implementations exist: `dlsite-async` (Python, MIT) and `dlsite-manager` (Rust + Tauri + Svelte, **no license**).

## Decision

Build a **Tauri** app with a **Rust** backend and a **Svelte + SvelteKit** frontend.

## Considered Options

- **Electron + TypeScript** — the user initially preferred Electron; recommended by the assistant as single-runtime with no toolchain install. Rejected by the user in favor of Tauri.
- **Electron + Python sidecar** (reuse `dlsite-async` directly) — rejected: bundles two runtimes.
- **Tauri + Rust** — chosen: smaller single binary, native performance for large streamed downloads, matches the proven `dlsite-manager` shape.

## Consequences

- Requires the Rust toolchain installed before building (user will install when ready).
- The protocol logic is reimplemented from facts (endpoints, JSON shapes, login redirect sequence). `dlsite-async` (MIT) may be ported; `dlsite-manager` is **unlicensed** and may only be read as a behavioral reference — **no code copied** (clean-room).
