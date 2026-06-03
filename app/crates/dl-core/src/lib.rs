//! DLsite remote-zip download engine.
//!
//! Rust port of the validated `range_probe.py` flow:
//!   1. Seed session cookies, hit `api/v3/download?workno=`, follow the 3xx chain
//!      (play -> www -> download.dlsite.com), carrying cookies + `Range` -> final zip (206).
//!   2. Read the ZIP central directory remotely (tail Range).
//!   3. Range-fetch a single entry's bytes + raw-DEFLATE inflate -> file on disk.
//!
//! Selection happens on entry paths (cp932-decoded); only selected bytes transfer.
//!
//! NOTE: 32-bit ZIP offsets only for now. Works >4 GB use ZIP64 (EOCD64) -> TODO.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderValue, CONTENT_RANGE, RANGE};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use url::Url;

const UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Gecko/20100101 Firefox/130.0";
const DL_API: &str = "https://play.dlsite.com/api/v3/download";
const MAX_REDIRECTS: usize = 12;
const MAX_RETRIES: u32 = 3;

/// Result of a single-file download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    Downloaded(u64),
    Skipped,
}

fn is_cancelled(e: &anyhow::Error) -> bool {
    e.to_string().contains("cancelled")
}

/// One file inside the work's ZIP.
#[derive(Debug, Clone)]
pub struct ZipEntry {
    /// Full path inside the zip, cp932-decoded (e.g. `<title>/01 本編/wav/01.…wav`).
    pub name: String,
    /// Compression method: 0 = stored, 8 = deflate.
    pub method: u16,
    /// Compressed size = bytes transferred to fetch this file.
    pub comp_size: u64,
    /// Uncompressed (original) size.
    pub uncomp_size: u64,
    /// Local-header offset within the archive.
    pub local_header_offset: u64,
}

impl ZipEntry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// A resolved, range-capable handle to a work's whole-work ZIP.
/// The signed URL expires, so it is held behind a lock and can be re-resolved
/// (`refresh`) transparently when a request comes back `403`.
pub struct WorkArchive {
    client: Client,
    workno: String,
    url: tokio::sync::RwLock<Url>,
    /// Total archive size in bytes.
    pub total: u64,
}

/// Build a `reqwest` client with a cookie jar seeded from a raw session-cookie string
/// (e.g. `"__DLsite_SID=...; play_session=...; jwt=..."`). Redirects are handled manually.
pub fn client_with_session(session_cookies: &str) -> Result<Client> {
    let jar = Arc::new(reqwest::cookie::Jar::default());
    let dlsite = Url::parse("https://www.dlsite.com/")?;
    for part in session_cookies.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // Scope to the whole dlsite.com domain so it rides every hop.
        jar.add_cookie_str(&format!("{part}; Domain=.dlsite.com; Path=/"), &dlsite);
    }
    let client = Client::builder()
        .user_agent(UA)
        .redirect(Policy::none())
        .cookie_provider(jar)
        .build()
        .context("building reqwest client")?;
    Ok(client)
}

/// True if an error came from an expired/forbidden signed URL.
fn is_forbidden(e: &anyhow::Error) -> bool {
    e.to_string().contains("FORBIDDEN")
}

fn parse_total_from_content_range(v: &HeaderValue) -> Option<u64> {
    // "bytes 0-0/1909749807"
    let s = v.to_str().ok()?;
    s.rsplit('/').next()?.trim().parse().ok()
}

/// Follow the `api/v3/download` redirect chain to the final signed ZIP URL.
/// Returns (final_url, total_size).
async fn resolve_url(client: &Client, workno: &str) -> Result<(Url, u64)> {
    let mut url = Url::parse(&format!("{DL_API}?workno={workno}"))?;
    for hop in 0..MAX_REDIRECTS {
        let resp = client
            .get(url.clone())
            .header(RANGE, "bytes=0-0")
            .header(reqwest::header::REFERER, "https://play.dlsite.com/")
            .send()
            .await
            .with_context(|| format!("hop {hop} GET {url}"))?;
        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| anyhow!("redirect {status} without Location"))?
                .to_str()?
                .to_owned();
            url = url.join(&loc).context("resolving redirect Location")?;
            continue;
        }
        if status == StatusCode::PARTIAL_CONTENT || status == StatusCode::OK {
            let total = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(parse_total_from_content_range)
                .ok_or_else(|| anyhow!("final status {status} but no usable Content-Range"))?;
            return Ok((url, total));
        }
        let host = url.host_str().unwrap_or("");
        bail!("unexpected status {status} at {host} (split/serial work or auth failure?)");
    }
    bail!("too many redirects resolving {workno}")
}

impl WorkArchive {
    /// Resolve a workno to its final range-capable ZIP URL.
    pub async fn resolve(client: &Client, workno: &str) -> Result<WorkArchive> {
        let (url, total) = resolve_url(client, workno).await?;
        Ok(WorkArchive {
            client: client.clone(),
            workno: workno.to_owned(),
            url: tokio::sync::RwLock::new(url),
            total,
        })
    }

    async fn current_url(&self) -> Url {
        self.url.read().await.clone()
    }

    /// Re-resolve the signed URL (the old one expired -> 403).
    async fn refresh(&self) -> Result<()> {
        let (url, _total) = resolve_url(&self.client, &self.workno).await?;
        *self.url.write().await = url;
        Ok(())
    }

    /// Fetch an inclusive byte range `[start, end]`, re-resolving once on 403.
    async fn range(&self, start: u64, end: u64) -> Result<Vec<u8>> {
        match self.range_once(start, end).await {
            Err(e) if is_forbidden(&e) => {
                self.refresh().await?;
                self.range_once(start, end).await
            }
            other => other,
        }
    }

    async fn range_once(&self, start: u64, end: u64) -> Result<Vec<u8>> {
        let url = self.current_url().await;
        let resp = self
            .client
            .get(url)
            .header(RANGE, format!("bytes={start}-{end}"))
            .send()
            .await
            .with_context(|| format!("range {start}-{end}"))?;
        let st = resp.status();
        if st == StatusCode::FORBIDDEN {
            bail!("FORBIDDEN: signed URL expired (range {start}-{end})");
        }
        if st != StatusCode::PARTIAL_CONTENT {
            bail!("range {start}-{end}: expected 206, got {st}");
        }
        Ok(resp.bytes().await?.to_vec())
    }

    /// Read the central directory remotely and return every entry (files + dirs).
    /// Handles both classic ZIP and ZIP64 (works > 4 GB).
    pub async fn list_entries(&self) -> Result<Vec<ZipEntry>> {
        let tail_len = self.total.min(65_536);
        let tail_start = self.total - tail_len;
        let tail = self.range(tail_start, self.total - 1).await?;

        let eocd = find_last(&tail, b"PK\x05\x06")
            .ok_or_else(|| anyhow!("no EOCD found in tail"))?;
        let mut cd_size = u32_at(&tail, eocd + 12)? as u64;
        let mut cd_off = u32_at(&tail, eocd + 16)? as u64;

        // ZIP64: any sentinel value means the real numbers live in the
        // ZIP64 end-of-central-directory record, pointed to by the locator.
        if cd_off == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF {
            let loc = find_last(&tail, b"PK\x06\x07")
                .ok_or_else(|| anyhow!("ZIP64 locator not found"))?;
            let zip64_eocd_off = u64_at(&tail, loc + 8)?;
            // Try to read it from the tail we already have; else fetch it.
            let rec: Vec<u8> = if zip64_eocd_off >= tail_start {
                tail[(zip64_eocd_off - tail_start) as usize..].to_vec()
            } else {
                self.range(zip64_eocd_off, zip64_eocd_off + 55).await?
            };
            if &rec[0..4] != b"PK\x06\x06" {
                bail!("bad ZIP64 EOCD signature");
            }
            cd_size = u64_at(&rec, 40)?;
            cd_off = u64_at(&rec, 48)?;
        }

        let cd = self.range(cd_off, cd_off + cd_size - 1).await?;
        parse_central_directory(&cd)
    }

    /// Download one entry to `dest`, with skip-existing, retry on transient
    /// errors (network blips, mid-stream signed-URL expiry → refresh + restart),
    /// and cancellation. `on_progress(received_compressed, total_compressed)`
    /// fires as chunks arrive. `cancel` is polled between chunks.
    pub async fn download_entry<F>(
        &self,
        entry: &ZipEntry,
        dest: &Path,
        mut on_progress: F,
        cancel: &AtomicBool,
    ) -> Result<DownloadOutcome>
    where
        F: FnMut(u64, u64),
    {
        // Skip if the final file is already present with the right size.
        if let Ok(meta) = tokio::fs::metadata(dest).await {
            if meta.len() == entry.uncomp_size {
                return Ok(DownloadOutcome::Skipped);
            }
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.ok();
        }
        let tmp = dest.with_extension("dlpart");

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            if cancel.load(Ordering::Relaxed) {
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!("cancelled");
            }
            if attempt > 0 {
                // backoff, and re-resolve the signed URL (covers expiry).
                tokio::time::sleep(std::time::Duration::from_millis(500 * (1 << attempt))).await;
                let _ = self.refresh().await;
            }
            match self.stream_to_file(entry, &tmp, &mut on_progress, cancel).await {
                Ok(written) => {
                    if written != entry.uncomp_size {
                        let _ = tokio::fs::remove_file(&tmp).await;
                        last_err = Some(anyhow!(
                            "size mismatch for {}: wrote {} expected {}",
                            entry.name, written, entry.uncomp_size
                        ));
                        continue;
                    }
                    tokio::fs::rename(&tmp, dest)
                        .await
                        .with_context(|| format!("finalizing {}", dest.display()))?;
                    return Ok(DownloadOutcome::Downloaded(written));
                }
                Err(e) => {
                    if is_cancelled(&e) {
                        return Err(e);
                    }
                    let _ = tokio::fs::remove_file(&tmp).await;
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("download failed for {}", entry.name)))
    }

    /// One streaming attempt: open range, inflate on the fly, write to `tmp`.
    async fn stream_to_file<F>(
        &self,
        entry: &ZipEntry,
        tmp: &Path,
        on_progress: &mut F,
        cancel: &AtomicBool,
    ) -> Result<u64>
    where
        F: FnMut(u64, u64),
    {
        use flate2::write::DeflateDecoder as DeflateWriter;
        use futures_util::StreamExt;
        use std::io::Write;
        use tokio::io::AsyncWriteExt;

        // Local header lengths can differ from the central directory — read fresh.
        let lh = self
            .range(entry.local_header_offset, entry.local_header_offset + 29)
            .await?;
        if &lh[0..4] != b"PK\x03\x04" {
            bail!("bad local file header for {}", entry.name);
        }
        let nlen = u16_at(&lh, 26)? as u64;
        let elen = u16_at(&lh, 28)? as u64;
        let data_start = entry.local_header_offset + 30 + nlen + elen;
        let data_end = data_start + entry.comp_size - 1;

        let mut file = tokio::fs::File::create(tmp)
            .await
            .with_context(|| format!("creating {}", tmp.display()))?;

        // Open the data stream, re-resolving once if the signed URL expired (403).
        let open = |u: Url| {
            self.client
                .get(u)
                .header(RANGE, format!("bytes={data_start}-{data_end}"))
                .send()
        };
        let mut resp = open(self.current_url().await).await?;
        if resp.status() == StatusCode::FORBIDDEN {
            self.refresh().await?;
            resp = open(self.current_url().await).await?;
        }
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            bail!("download range: expected 206, got {}", resp.status());
        }

        let total = entry.comp_size;
        let mut received = 0u64;
        let mut written = 0u64;
        let mut stream = resp.bytes_stream();
        let mut inflater = match entry.method {
            8 => Some(DeflateWriter::new(Vec::with_capacity(64 * 1024))),
            0 => None,
            m => bail!("unsupported compression method {m} for {}", entry.name),
        };

        on_progress(0, total);
        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let chunk = chunk.context("reading download chunk")?;
            received += chunk.len() as u64;
            match inflater.as_mut() {
                Some(d) => {
                    d.write_all(&chunk).context("inflate chunk")?;
                    let produced = std::mem::take(d.get_mut());
                    if !produced.is_empty() {
                        written += produced.len() as u64;
                        file.write_all(&produced).await.context("writing output")?;
                    }
                }
                None => {
                    written += chunk.len() as u64;
                    file.write_all(&chunk).await.context("writing output")?;
                }
            }
            on_progress(received.min(total), total);
        }
        if let Some(d) = inflater {
            let tail = d.finish().context("finishing inflate")?;
            if !tail.is_empty() {
                written += tail.len() as u64;
                file.write_all(&tail).await.context("writing output tail")?;
            }
        }
        file.flush().await.ok();
        Ok(written)
    }

    /// Download the **whole archive** verbatim (the compressed `.zip`) to `dest`.
    /// Smaller on disk + wire than extracting, since the bytes stay compressed.
    /// Same robustness as `download_entry`: skip-existing, retry, refresh, cancel.
    pub async fn download_whole<F>(
        &self,
        dest: &Path,
        mut on_progress: F,
        cancel: &AtomicBool,
    ) -> Result<DownloadOutcome>
    where
        F: FnMut(u64, u64),
    {
        if let Ok(meta) = tokio::fs::metadata(dest).await {
            if meta.len() == self.total {
                return Ok(DownloadOutcome::Skipped);
            }
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.ok();
        }
        let tmp = dest.with_extension("dlpart");

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            if cancel.load(Ordering::Relaxed) {
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!("cancelled");
            }
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(500 * (1 << attempt))).await;
                let _ = self.refresh().await;
            }
            match self.stream_range_to_file(0, self.total - 1, &tmp, &mut on_progress, cancel).await {
                Ok(written) => {
                    if written != self.total {
                        let _ = tokio::fs::remove_file(&tmp).await;
                        last_err = Some(anyhow!(
                            "size mismatch: wrote {} expected {}",
                            written, self.total
                        ));
                        continue;
                    }
                    tokio::fs::rename(&tmp, dest)
                        .await
                        .with_context(|| format!("finalizing {}", dest.display()))?;
                    return Ok(DownloadOutcome::Downloaded(written));
                }
                Err(e) => {
                    if is_cancelled(&e) {
                        return Err(e);
                    }
                    let _ = tokio::fs::remove_file(&tmp).await;
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("whole-archive download failed")))
    }

    /// Stream a raw byte range to `tmp` (no inflate). Used for whole-archive download.
    async fn stream_range_to_file<F>(
        &self,
        start: u64,
        end: u64,
        tmp: &Path,
        on_progress: &mut F,
        cancel: &AtomicBool,
    ) -> Result<u64>
    where
        F: FnMut(u64, u64),
    {
        use futures_util::StreamExt;
        use tokio::io::AsyncWriteExt;

        let mut file = tokio::fs::File::create(tmp)
            .await
            .with_context(|| format!("creating {}", tmp.display()))?;

        let open = |u: Url| {
            self.client
                .get(u)
                .header(RANGE, format!("bytes={start}-{end}"))
                .send()
        };
        let mut resp = open(self.current_url().await).await?;
        if resp.status() == StatusCode::FORBIDDEN {
            self.refresh().await?;
            resp = open(self.current_url().await).await?;
        }
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            bail!("whole-archive range: expected 206, got {}", resp.status());
        }

        let total = end - start + 1;
        let mut written = 0u64;
        let mut stream = resp.bytes_stream();
        on_progress(0, total);
        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let chunk = chunk.context("reading download chunk")?;
            written += chunk.len() as u64;
            file.write_all(&chunk).await.context("writing output")?;
            on_progress(written.min(total), total);
        }
        file.flush().await.ok();
        Ok(written)
    }
}

fn parse_central_directory(cd: &[u8]) -> Result<Vec<ZipEntry>> {
    let mut entries = Vec::new();
    let mut i = 0usize;
    while i + 46 <= cd.len() && &cd[i..i + 4] == b"PK\x01\x02" {
        let flag = u16_at(cd, i + 8)?;
        let method = u16_at(cd, i + 10)?;
        let mut comp_size = u32_at(cd, i + 20)? as u64;
        let mut uncomp_size = u32_at(cd, i + 24)? as u64;
        let nlen = u16_at(cd, i + 28)? as usize;
        let elen = u16_at(cd, i + 30)? as usize;
        let clen = u16_at(cd, i + 32)? as usize;
        let mut lho = u32_at(cd, i + 42)? as u64;

        let name_bytes = &cd[i + 46..i + 46 + nlen];
        let name = decode_name(name_bytes, flag & 0x800 != 0);

        // ZIP64 extra field (id 0x0001): replaces any sentinel 0xFFFFFFFF fields,
        // in this order: uncompressed, compressed, local-header offset.
        let extra = &cd[i + 46 + nlen..i + 46 + nlen + elen];
        let mut ei = 0usize;
        while ei + 4 <= extra.len() {
            let id = u16_at(extra, ei)?;
            let sz = u16_at(extra, ei + 2)? as usize;
            if id == 0x0001 {
                let mut p = ei + 4;
                if uncomp_size == 0xFFFF_FFFF && p + 8 <= extra.len() {
                    uncomp_size = u64_at(extra, p)?;
                    p += 8;
                }
                if comp_size == 0xFFFF_FFFF && p + 8 <= extra.len() {
                    comp_size = u64_at(extra, p)?;
                    p += 8;
                }
                if lho == 0xFFFF_FFFF && p + 8 <= extra.len() {
                    lho = u64_at(extra, p)?;
                }
                break;
            }
            ei += 4 + sz;
        }

        entries.push(ZipEntry {
            name,
            method,
            comp_size,
            uncomp_size,
            local_header_offset: lho,
        });
        i += 46 + nlen + elen + clen;
    }
    Ok(entries)
}

/// Decode a ZIP entry name: UTF-8 when the flag bit is set, else Shift-JIS / CP932.
pub fn decode_name(bytes: &[u8], utf8_flag: bool) -> String {
    if utf8_flag {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let (cow, _, _) = encoding_rs::SHIFT_JIS.decode(bytes);
        cow.into_owned()
    }
}

fn find_last(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .rev()
        .find(|&i| &hay[i..i + needle.len()] == needle)
}

// ----------------------------------------------------------------------------
// Library / purchases (DLsite Play content API)
// ----------------------------------------------------------------------------

const CONTENT_COUNT: &str = "https://play.dlsite.com/api/v3/content/count";
const CONTENT_SALES: &str = "https://play.dlsite.com/api/v3/content/sales";
const CONTENT_WORKS: &str = "https://play.dlsite.com/api/v3/content/works";

/// Minimal metadata for a purchased work, for the library list.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkSummary {
    pub workno: String,
    pub title: String,
    /// DLsite work-type code (e.g. `SOU` voice, `RPG`, `MNG`).
    pub work_type: String,
    pub maker: String,
    pub thumb_url: Option<String>,
}

/// True if the session cookies still authorize the Play content API.
pub async fn validate_session(client: &Client) -> Result<bool> {
    let resp = client
        .get(CONTENT_COUNT)
        .header(reqwest::header::REFERER, "https://play.dlsite.com/")
        .send()
        .await?;
    Ok(resp.status() == StatusCode::OK)
}

/// List all purchased works (workno + light metadata) via sales → works batches.
pub async fn purchases(client: &Client) -> Result<Vec<WorkSummary>> {
    let sales: serde_json::Value = client
        .get(CONTENT_SALES)
        .header(reqwest::header::REFERER, "https://play.dlsite.com/")
        .send()
        .await?
        .json()
        .await
        .context("parsing content/sales")?;

    let worknos: Vec<String> = sales
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("workno")?.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut out = Vec::with_capacity(worknos.len());
    for chunk in worknos.chunks(100) {
        let resp: serde_json::Value = client
            .post(CONTENT_WORKS)
            .header(reqwest::header::REFERER, "https://play.dlsite.com/")
            .json(&chunk)
            .send()
            .await?
            .json()
            .await
            .context("parsing content/works")?;
        if let Some(ws) = resp.get("works").and_then(|w| w.as_array()) {
            out.extend(ws.iter().map(parse_work));
        }
    }
    Ok(out)
}

fn parse_work(w: &serde_json::Value) -> WorkSummary {
    let workno = w
        .get("workno")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_owned();
    let title = w.get("name").map(localized).unwrap_or_default();
    let work_type = w
        .get("work_type")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_owned();
    let maker = w
        .get("maker")
        .and_then(|m| m.get("name"))
        .map(localized)
        .unwrap_or_default();
    let thumb_url = w
        .get("work_files")
        .and_then(|f| f.get("main"))
        .and_then(|x| x.as_str())
        .map(normalize_url);
    WorkSummary {
        workno,
        title,
        work_type,
        maker,
        thumb_url,
    }
}

/// Pick a display string from a DLsite localized value (object of locale→string, or a bare string).
fn localized(v: &serde_json::Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    for k in ["en_US", "ja_JP"] {
        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
            return s.to_owned();
        }
    }
    if let Some(o) = v.as_object() {
        if let Some(s) = o.values().find_map(|val| val.as_str()) {
            return s.to_owned();
        }
    }
    String::new()
}

fn normalize_url(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        s.to_owned()
    }
}

fn u16_at(b: &[u8], o: usize) -> Result<u16> {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| anyhow!("u16 read out of bounds at {o}"))
}

fn u32_at(b: &[u8], o: usize) -> Result<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| anyhow!("u32 read out of bounds at {o}"))
}

fn u64_at(b: &[u8], o: usize) -> Result<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
        .ok_or_else(|| anyhow!("u64 read out of bounds at {o}"))
}
