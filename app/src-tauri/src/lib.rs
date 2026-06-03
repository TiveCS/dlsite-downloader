//! Tauri backend: wires the `dl-core` engine to the UI, manages the session
//! (webview login → Windows keychain), and exposes commands the Svelte app calls.

use std::path::{Path, PathBuf};

use dl_core::{client_with_session, purchases, validate_session, WorkArchive, WorkSummary};
use reqwest::Client;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::RwLock;

const KEYRING_SERVICE: &str = "dlsite-downloader";
const KEYRING_USER: &str = "session";
// Start at the Play login entry: DLsite's own flow handles SSO login AND mints
// the play_session cookie, landing back on play.dlsite.com. No manual nav needed.
const LOGIN_URL: &str = "https://play.dlsite.com/login";

#[derive(Default)]
struct AppState {
    /// Cached authed HTTP client, built from the stored session cookies.
    client: RwLock<Option<Client>>,
    /// Set true to cancel the in-flight download batch.
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn e2s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn store_cookies(cookies: &str) -> Result<(), String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .and_then(|e| e.set_password(cookies))
        .map_err(e2s)
}

fn load_cookies() -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .ok()?
        .get_password()
        .ok()
}

fn clear_cookies() -> Result<(), String> {
    if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        // ignore "not found"
        let _ = e.delete_credential();
    }
    Ok(())
}

/// Get (or lazily build) the authed client from the stored session.
async fn ensure_client(state: &AppState) -> Result<Client, String> {
    if let Some(c) = state.client.read().await.clone() {
        return Ok(c);
    }
    let cookies = load_cookies().ok_or("no saved session — please log in")?;
    let c = client_with_session(&cookies).map_err(e2s)?;
    *state.client.write().await = Some(c.clone());
    Ok(c)
}

/// Replace characters Windows forbids in a single path segment.
fn clean_seg(seg: &str) -> String {
    seg.chars()
        .map(|c| if "<>:\"\\|?*".contains(c) { '_' } else { c })
        .collect()
}

/// Build the per-work destination: `<root>/[RJxxxx] Title/<zip subpath>`.
/// The zip's own top-level folder is dropped (it's inconsistent across works —
/// sometimes the title, sometimes a label like `■1_本編『SEありWAV』`).
fn work_join(root: &Path, work_folder: &str, zip_path: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.push(clean_seg(work_folder));
    for seg in zip_path.split('/').skip(1) {
        // skip(1) drops the zip's top folder
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        p.push(clean_seg(seg));
    }
    p
}

#[derive(Serialize)]
struct FileEntry {
    index: usize,
    name: String,
    comp_size: u64,
    uncomp_size: u64,
    is_dir: bool,
}

// ---- commands ----

#[tauri::command]
async fn has_session() -> bool {
    load_cookies().is_some()
}

#[tauri::command]
async fn check_session(state: State<'_, AppState>) -> Result<bool, String> {
    let c = ensure_client(&state).await?;
    validate_session(&c).await.map_err(e2s)
}

/// Open the DLsite login page in a dedicated webview window.
#[tauri::command]
async fn open_login(app: AppHandle) -> Result<(), String> {
    if app.get_webview_window("login").is_none() {
        // incognito: a fresh private session every time so no SSO cookies
        // persist between logins -> lets you switch accounts cleanly.
        WebviewWindowBuilder::new(
            &app,
            "login",
            WebviewUrl::External(LOGIN_URL.parse().map_err(e2s)?),
        )
        .title("DLsite Login")
        .inner_size(480.0, 760.0)
        .incognito(true)
        .build()
        .map_err(e2s)?;
    }
    Ok(())
}

/// Read all dlsite cookies from the login webview as a "k=v; k=v" string.
///
/// WebView2 `cookies()` deadlocks if called on the async runtime thread, so we
/// hop to a blocking thread (see https://github.com/tauri-apps/wry/issues/583).
/// We read per-domain because the session cookies (`play_session`,
/// `__DLsite_SID`) live on different hosts than the login form.
async fn read_login_cookies(app: &AppHandle) -> Result<String, String> {
    let win = app
        .get_webview_window("login")
        .ok_or("login window is not open")?;
    let win2 = win.clone();
    let cookies = tauri::async_runtime::spawn_blocking(move || {
        use std::collections::BTreeMap;
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        // global jar + the three hosts that hold the session bits
        let mut all = win2.cookies().unwrap_or_default();
        for host in [
            "https://play.dlsite.com/",
            "https://www.dlsite.com/",
            "https://login.dlsite.com/",
        ] {
            if let Ok(u) = host.parse() {
                if let Ok(cs) = win2.cookies_for_url(u) {
                    all.extend(cs);
                }
            }
        }
        // Keep only the auth-relevant cookies; drop analytics/marketing junk
        // (_ga, ttcsid, OptanonConsent, …) so the blob fits the Windows
        // Credential Manager 2560-char limit.
        let keep = |n: &str| {
            let l = n.to_ascii_lowercase();
            l.contains("session")
                || l.contains("sid")
                || l == "jwt"
                || l.starts_with("cloudfront")
                || l == "dlloginjp"
                || l == "loginchecked"
                || l.starts_with("eridjp")
                || l.starts_with("uid_jp")
                || l.starts_with("iom_jp")
        };
        for c in all {
            if keep(c.name()) {
                map.insert(c.name().to_owned(), c.value().to_owned());
            }
        }
        map.into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    })
    .await
    .map_err(e2s)?;
    Ok(cookies)
}

/// Poll the login webview: once DLsite's login flow has minted the play session
/// cookie, validate against the Play API and store. Returns true when valid.
/// No manual navigation — the webview rides DLsite's own login→play redirect.
#[tauri::command]
async fn capture_session(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    if app.get_webview_window("login").is_none() {
        return Ok(false);
    }
    let s = read_login_cookies(&app).await?;
    if s.is_empty() {
        return Ok(false);
    }
    let c = client_with_session(&s).map_err(e2s)?;
    let ok = validate_session(&c).await.unwrap_or(false);
    if ok {
        store_cookies(&s)?;
        *state.client.write().await = Some(c);
        if let Some(win) = app.get_webview_window("login") {
            let _ = win.close();
        }
    }
    Ok(ok)
}

/// Forget the stored session: clear keychain + cached client. The login window
/// is incognito, so no SSO cookies persist — the next login starts fresh and
/// can use a different account.
#[tauri::command]
async fn logout(state: State<'_, AppState>) -> Result<(), String> {
    clear_cookies()?;
    *state.client.write().await = None;
    Ok(())
}

/// Signal the in-flight download batch to stop.
#[tauri::command]
fn cancel_download(state: State<'_, AppState>) {
    state
        .cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

#[tauri::command]
async fn list_works(state: State<'_, AppState>) -> Result<Vec<WorkSummary>, String> {
    let c = ensure_client(&state).await?;
    purchases(&c).await.map_err(e2s)
}

#[derive(Serialize)]
struct WorkFiles {
    /// Total size of the whole archive (.zip) in bytes.
    archive_size: u64,
    files: Vec<FileEntry>,
}

#[tauri::command]
async fn list_files(state: State<'_, AppState>, workno: String) -> Result<WorkFiles, String> {
    let c = ensure_client(&state).await?;
    let arch = WorkArchive::resolve(&c, &workno).await.map_err(e2s)?;
    let ents = arch.list_entries().await.map_err(e2s)?;
    let files = ents
        .iter()
        .enumerate()
        .map(|(i, e)| FileEntry {
            index: i,
            name: e.name.clone(),
            comp_size: e.comp_size,
            uncomp_size: e.uncomp_size,
            is_dir: e.is_dir(),
        })
        .collect();
    Ok(WorkFiles {
        archive_size: arch.total,
        files,
    })
}

/// Emit one progress/log event to the UI.
fn emit(app: &AppHandle, payload: serde_json::Value) {
    let _ = app.emit("download-progress", payload);
}

/// Download the selected entries (by central-directory index) into `out_dir`,
/// streaming each file and emitting phase + byte-% events the UI logs.
#[tauri::command]
async fn download(
    app: AppHandle,
    state: State<'_, AppState>,
    workno: String,
    work_folder: String,
    indices: Vec<usize>,
    out_dir: String,
    concurrency: Option<usize>,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    let conc = concurrency.unwrap_or(3).clamp(1, 8);
    let cancel = state.cancel.clone();
    cancel.store(false, Ordering::Relaxed); // reset for this batch

    emit(&app, serde_json::json!({"phase": "resolving", "workno": workno, "msg": "Resolving download URL…"}));
    let c = ensure_client(&state).await?;
    let arch = Arc::new(WorkArchive::resolve(&c, &workno).await.map_err(e2s)?);

    emit(&app, serde_json::json!({"phase": "indexing", "workno": workno, "msg": "Reading file index…"}));
    let ents = Arc::new(arch.list_entries().await.map_err(e2s)?);

    let root = Path::new(&out_dir);
    let files: Vec<usize> = indices
        .into_iter()
        .filter(|&i| ents.get(i).map(|e| !e.is_dir()).unwrap_or(false))
        .collect();
    let total = files.len();
    let total_bytes: u64 = files.iter().map(|&i| ents[i].comp_size).sum();
    emit(&app, serde_json::json!({
        "phase": "start", "workno": workno, "files_total": total, "total_bytes": total_bytes,
        "concurrency": conc, "msg": format!("Downloading {total} files ({} parallel)…", conc)
    }));

    let sem = Arc::new(Semaphore::new(conc));
    let mut handles = Vec::new();

    for &idx in &files {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let permit = sem.clone().acquire_owned().await.map_err(e2s)?;
        let arch = arch.clone();
        let ents = ents.clone();
        let app = app.clone();
        let workno = workno.clone();
        let cancel = cancel.clone();
        let dest = work_join(root, &work_folder, &ents[idx].name);

        handles.push(tokio::spawn(async move {
            let _permit = permit; // released on task end
            let entry = ents[idx].clone();
            emit(&app, serde_json::json!({
                "phase": "file-start", "workno": workno, "index": idx, "name": entry.name,
                "size": entry.comp_size, "msg": format!("↓ {}", entry.name)
            }));
            let app2 = app.clone();
            let workno2 = workno.clone();
            let last = Arc::new(AtomicU64::new(0));
            let res = arch
                .download_entry(&entry, &dest, move |recv, size| {
                    let pct = if size > 0 { recv * 100 / size } else { 100 };
                    if pct != last.swap(pct, Ordering::Relaxed) {
                        emit(&app2, serde_json::json!({
                            "phase": "progress", "workno": workno2, "index": idx,
                            "received": recv, "size": size
                        }));
                    }
                }, &cancel)
                .await;
            match res {
                Ok(dl_core::DownloadOutcome::Skipped) => {
                    emit(&app, serde_json::json!({
                        "phase": "file-done", "workno": workno, "index": idx, "name": entry.name,
                        "size": entry.comp_size, "skipped": true,
                        "msg": format!("⇄ already have {}", entry.name)
                    }));
                    Ok(())
                }
                Ok(_) => {
                    emit(&app, serde_json::json!({
                        "phase": "file-done", "workno": workno, "index": idx, "name": entry.name,
                        "size": entry.comp_size, "msg": format!("✓ {}", dest.display())
                    }));
                    Ok(())
                }
                Err(e) => {
                    let phase = if e.to_string().contains("cancelled") { "cancelled" } else { "error" };
                    emit(&app, serde_json::json!({
                        "phase": phase, "workno": workno, "index": idx, "name": entry.name,
                        "msg": format!("✗ {}: {}", entry.name, e)
                    }));
                    Err(e2s(e))
                }
            }
        }));
    }

    let mut first_err: Option<String> = None;
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                first_err.get_or_insert(e);
            }
            Err(e) => {
                first_err.get_or_insert(e.to_string());
            }
        }
    }
    let was_cancelled = cancel.load(Ordering::Relaxed);
    let msg = if was_cancelled {
        "Cancelled".to_string()
    } else {
        format!("Done — {total} files")
    };
    emit(&app, serde_json::json!({"phase": "complete", "workno": workno, "files_total": total, "cancelled": was_cancelled, "msg": msg}));
    // Swallow per-file "cancelled" errors so cancel isn't surfaced as a failure.
    match first_err {
        Some(e) if !was_cancelled && !e.contains("cancelled") => Err(e),
        _ => Ok(()),
    }
}

/// Download the entire work as its compressed `.zip` into `out_dir`.
#[tauri::command]
async fn download_whole(
    app: AppHandle,
    state: State<'_, AppState>,
    workno: String,
    work_folder: String,
    out_dir: String,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};

    let cancel = state.cancel.clone();
    cancel.store(false, Ordering::Relaxed);

    emit(&app, serde_json::json!({"phase": "resolving", "workno": workno, "msg": "Resolving download URL…"}));
    let c = ensure_client(&state).await?;
    let arch = WorkArchive::resolve(&c, &workno).await.map_err(e2s)?;

    let dest = Path::new(&out_dir).join(format!("{}.zip", clean_seg(&work_folder)));
    let total = arch.total;
    emit(&app, serde_json::json!({
        "phase": "start", "workno": workno, "files_total": 1, "total_bytes": total,
        "concurrency": 1, "msg": format!("Downloading whole archive ({} )…", total)
    }));
    emit(&app, serde_json::json!({
        "phase": "file-start", "workno": workno, "index": 0, "name": dest.display().to_string(),
        "size": total, "msg": "↓ whole archive (.zip)"
    }));

    let app2 = app.clone();
    let workno2 = workno.clone();
    let last = std::sync::Arc::new(AtomicU64::new(0));
    let res = arch
        .download_whole(&dest, move |recv, size| {
            let pct = if size > 0 { recv * 100 / size } else { 100 };
            if pct != last.swap(pct, Ordering::Relaxed) {
                emit(&app2, serde_json::json!({
                    "phase": "progress", "workno": workno2, "index": 0,
                    "received": recv, "size": size
                }));
            }
        }, &cancel)
        .await;

    match res {
        Ok(dl_core::DownloadOutcome::Skipped) => {
            emit(&app, serde_json::json!({"phase": "file-done", "workno": workno, "index": 0, "size": total, "skipped": true, "msg": format!("⇄ already have {}", dest.display())}));
        }
        Ok(_) => {
            emit(&app, serde_json::json!({"phase": "file-done", "workno": workno, "index": 0, "size": total, "msg": format!("✓ {}", dest.display())}));
        }
        Err(e) => {
            let was_cancelled = cancel.load(Ordering::Relaxed);
            emit(&app, serde_json::json!({"phase": if was_cancelled {"cancelled"} else {"error"}, "workno": workno, "index": 0, "msg": format!("✗ {}", e)}));
            emit(&app, serde_json::json!({"phase": "complete", "workno": workno, "files_total": 1, "cancelled": was_cancelled, "msg": if was_cancelled {"Cancelled".into()} else {format!("Failed: {e}")}}));
            return if was_cancelled || e.to_string().contains("cancelled") { Ok(()) } else { Err(e2s(e)) };
        }
    }
    emit(&app, serde_json::json!({"phase": "complete", "workno": workno, "files_total": 1, "msg": "Done — whole archive"}));
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            has_session,
            check_session,
            open_login,
            capture_session,
            logout,
            list_works,
            list_files,
            download,
            download_whole,
            cancel_download
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
