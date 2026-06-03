//! Bare-proof CLI: validates the Rust port of the DLsite remote-zip flow.
//!
//! Usage:
//!   dl-probe <workno> --cookie "<session cookies>"            # list files
//!   dl-probe <workno> --cookie "..." --index <N> --out <dir>  # download file N
//!   dl-probe <workno> --cookie "..." --smallest --out <dir>   # download smallest file
//!
//! Session cookies: __DLsite_SID=...; play_session=...; jwt=...   (keep local)

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use dl_core::{client_with_session, WorkArchive, ZipEntry};

struct Args {
    workno: String,
    cookie: String,
    index: Option<usize>,
    smallest: bool,
    out: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut a = std::env::args().skip(1);
    let workno = a.next().context("missing <workno> (e.g. RJ01617970)")?;
    let mut cookie = None;
    let mut index = None;
    let mut smallest = false;
    let mut out = PathBuf::from("./out");
    while let Some(flag) = a.next() {
        match flag.as_str() {
            "--cookie" => cookie = Some(a.next().context("--cookie needs a value")?),
            "--index" => index = Some(a.next().context("--index needs N")?.parse()?),
            "--smallest" => smallest = true,
            "--out" => out = PathBuf::from(a.next().context("--out needs a dir")?),
            other => bail!("unknown arg: {other}"),
        }
    }
    Ok(Args {
        workno,
        cookie: cookie.context("--cookie is required")?,
        index,
        smallest,
        out,
    })
}

/// Sanitize a zip path into a safe relative path under `out` (strip drive/abs, drop `..`).
fn safe_join(out: &Path, zip_path: &str) -> PathBuf {
    let mut p = out.to_path_buf();
    for seg in zip_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        // strip characters Windows forbids in file names
        let cleaned: String = seg
            .chars()
            .map(|c| if "<>:\"\\|?*".contains(c) { '_' } else { c })
            .collect();
        p.push(cleaned);
    }
    p
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let client = client_with_session(&args.cookie)?;

    eprintln!("resolving {} ...", args.workno);
    let archive = WorkArchive::resolve(&client, &args.workno).await?;
    eprintln!(
        "  total: {} bytes ({:.2} GB), range-capable",
        archive.total,
        archive.total as f64 / 1e9
    );

    let entries = archive.list_entries().await?;
    let files: Vec<(usize, &ZipEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.is_dir())
        .collect();

    println!("\n# {} entries ({} files):", entries.len(), files.len());
    for (i, e) in &files {
        println!(
            "  [{i:>2}] {:>12} comp / {:>12} orig  {}",
            e.comp_size, e.uncomp_size, e.name
        );
    }

    let target: Option<&ZipEntry> = if let Some(idx) = args.index {
        Some(entries.get(idx).context("index out of range")?)
    } else if args.smallest {
        files.iter().map(|(_, e)| *e).min_by_key(|e| e.comp_size)
    } else {
        None
    };

    if let Some(entry) = target {
        if entry.is_dir() {
            bail!("entry {} is a directory", entry.name);
        }
        let dest = safe_join(&args.out, &entry.name);
        eprintln!(
            "\ndownloading {} ({} comp bytes) -> {}",
            entry.name,
            entry.comp_size,
            dest.display()
        );
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let outcome = archive
            .download_entry(
                entry,
                &dest,
                |recv, total| {
                    if total > 0 {
                        eprint!("\r  {:>3}%", recv * 100 / total);
                    }
                },
                &cancel,
            )
            .await?;
        eprintln!();
        println!("\nOK: {outcome:?} -> {}", dest.display());
    } else {
        println!("\n(no --index / --smallest given; listing only)");
    }
    Ok(())
}
