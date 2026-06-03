<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount } from "svelte";
  import { check } from "@tauri-apps/plugin-updater";
  import { relaunch } from "@tauri-apps/plugin-process";
  import { open as openDialog } from "@tauri-apps/plugin-dialog";
  import {
    ChevronRight,
    Folder,
    FolderOpen,
    FileAudio,
    FileVideo,
    FileText,
    FileImage,
    File as FileIcon,
  } from "@lucide/svelte";

  const AUDIO = [".wav", ".flac", ".mp3", ".m4a", ".ogg", ".wma", ".aac"];
  const VIDEO = [".mp4", ".mkv", ".avi", ".mov", ".webm", ".wmv"];
  const IMAGE = [".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp"];
  const DOC = [".txt", ".pdf", ".vtt", ".srt", ".html", ".doc", ".rtf"];
  function fileIcon(name: string) {
    const n = name.toLowerCase();
    if (AUDIO.some((e) => n.endsWith(e))) return FileAudio;
    if (VIDEO.some((e) => n.endsWith(e))) return FileVideo;
    if (IMAGE.some((e) => n.endsWith(e))) return FileImage;
    if (DOC.some((e) => n.endsWith(e))) return FileText;
    return FileIcon;
  }
  function iconColor(name: string) {
    const n = name.toLowerCase();
    if (AUDIO.some((e) => n.endsWith(e))) return "text-emerald-400";
    if (VIDEO.some((e) => n.endsWith(e))) return "text-purple-400";
    if (IMAGE.some((e) => n.endsWith(e))) return "text-sky-400";
    if (DOC.some((e) => n.endsWith(e))) return "text-zinc-400";
    return "text-zinc-500";
  }

  type Work = {
    workno: string;
    title: string;
    work_type: string;
    maker: string;
    thumb_url: string | null;
  };
  type FileEntry = {
    index: number;
    name: string;
    comp_size: number;
    uncomp_size: number;
    is_dir: boolean;
  };

  // ----- tree types -----
  type TreeFile = { kind: "file"; entry: FileEntry; label: string };
  type TreeFolder = {
    kind: "folder";
    name: string;
    path: string;
    children: TreeNode[];
    fileIndices: number[]; // all file indices under this folder (recursive)
    exts: string[];
  };
  type TreeNode = TreeFile | TreeFolder;

  let phase = $state<"checking" | "login" | "ready">("checking");
  let busy = $state(false);
  let error = $state("");
  let polling = $state(false);

  let works = $state<Work[]>([]);
  let filter = $state("");
  let selectedWork = $state<Work | null>(null);

  let files = $state<FileEntry[]>([]);
  let archiveSize = $state(0);
  let checked = $state<Set<number>>(new Set());
  let collapsed = $state<Set<string>>(new Set());
  let outDir = $state("C:\\Users\\ahmad\\Downloads\\DLsite");

  // ----- settings -----
  let concurrency = $state(3);
  let canceling = $state(false);

  async function pickFolder() {
    try {
      const dir = await openDialog({ directory: true, defaultPath: outDir });
      if (typeof dir === "string") outDir = dir;
    } catch (_) {}
  }
  async function cancelDownload() {
    canceling = true;
    try {
      await invoke("cancel_download");
    } catch (_) {}
  }

  // ----- auto-update -----
  let updateVersion = $state("");
  let updating = $state(false);
  let updateStatus = $state("");
  let pendingUpdate: any = null;

  async function checkUpdate() {
    try {
      const u = await check();
      if (u) {
        pendingUpdate = u;
        updateVersion = u.version;
      }
    } catch (_) {
      /* offline / no updater configured — ignore */
    }
  }
  async function applyUpdate() {
    if (!pendingUpdate) return;
    updating = true;
    let total = 0;
    let got = 0;
    try {
      await pendingUpdate.downloadAndInstall((ev: any) => {
        if (ev.event === "Started") {
          total = ev.data.contentLength ?? 0;
          updateStatus = "Downloading update…";
        } else if (ev.event === "Progress") {
          got += ev.data.chunkLength ?? 0;
          updateStatus = total
            ? `Updating ${Math.floor((got * 100) / total)}%`
            : "Updating…";
        } else if (ev.event === "Finished") {
          updateStatus = "Restarting…";
        }
      });
      await relaunch();
    } catch (e) {
      updateStatus = "Update failed: " + String(e);
      updating = false;
    }
  }

  // ----- progress / log -----
  type LogLine = { t: string; msg: string; kind: "info" | "ok" | "err" };
  let log = $state<LogLine[]>([]);
  let panelOpen = $state(true);
  let downloading = $state(false);
  // aggregate progress across all parallel files
  let totalBytes = $state(0);
  let recvByIdx = $state<Map<number, number>>(new Map());
  let doneCount = $state(0);
  let filesTotal = $state(0);
  let startedAt = $state(0);
  // ETA sampling
  let etaText = $state("");
  let speedText = $state("");
  let lastSample = { t: 0, bytes: 0, speed: 0 };

  const recvBytes = $derived([...recvByIdx.values()].reduce((a, b) => a + b, 0));
  const overallPct = $derived(totalBytes > 0 ? Math.floor((recvBytes * 100) / totalBytes) : 0);

  const filteredWorks = $derived(
    works.filter(
      (w) =>
        !filter ||
        w.title.toLowerCase().includes(filter.toLowerCase()) ||
        w.workno.toLowerCase().includes(filter.toLowerCase()),
    ),
  );
  const realFiles = $derived(files.filter((f) => !f.is_dir));
  const selectedSize = $derived(
    realFiles
      .filter((f) => checked.has(f.index))
      .reduce((a, f) => a + f.comp_size, 0),
  );

  // build a folder tree from flat file paths (strip the work-title top folder)
  const tree = $derived(buildTree(realFiles));

  function buildTree(fs: FileEntry[]): TreeNode[] {
    const root: TreeFolder = {
      kind: "folder",
      name: "",
      path: "",
      children: [],
      fileIndices: [],
      exts: [],
    };
    const folderByPath = new Map<string, TreeFolder>();
    folderByPath.set("", root);

    for (const f of fs) {
      const parts = f.name.split("/").slice(1); // drop work-title folder
      if (parts.length === 0) continue;
      const fileName = parts[parts.length - 1];
      const dirs = parts.slice(0, -1);
      let parent = root;
      let accum = "";
      for (const d of dirs) {
        accum = accum ? `${accum}/${d}` : d;
        let folder = folderByPath.get(accum);
        if (!folder) {
          folder = {
            kind: "folder",
            name: d,
            path: accum,
            children: [],
            fileIndices: [],
            exts: [],
          };
          folderByPath.set(accum, folder);
          parent.children.push(folder);
        }
        parent = folder;
      }
      parent.children.push({ kind: "file", entry: f, label: fileName });
    }

    // second pass: aggregate fileIndices + exts up the tree
    const ext = (n: string) => {
      const m = n.toLowerCase().match(/\.[a-z0-9]+$/);
      return m ? m[0] : "";
    };
    const visit = (node: TreeFolder) => {
      const idx: number[] = [];
      const exts = new Set<string>();
      for (const c of node.children) {
        if (c.kind === "file") {
          idx.push(c.entry.index);
          const e = ext(c.label);
          if (e) exts.add(e);
        } else {
          visit(c);
          idx.push(...c.fileIndices);
          c.exts.forEach((e) => exts.add(e));
        }
      }
      // folders first, then files; alpha within
      node.children.sort((a, b) => {
        if (a.kind !== b.kind) return a.kind === "folder" ? -1 : 1;
        const an = a.kind === "folder" ? a.name : a.label;
        const bn = b.kind === "folder" ? b.name : b.label;
        return an.localeCompare(bn);
      });
      node.fileIndices = idx;
      node.exts = [...exts].sort();
    };
    visit(root);
    return root.children;
  }

  function fmt(n: number): string {
    if (n >= 1e9) return (n / 1e9).toFixed(2) + " GB";
    if (n >= 1e6) return (n / 1e6).toFixed(1) + " MB";
    if (n >= 1e3) return (n / 1e3).toFixed(1) + " KB";
    return n + " B";
  }
  function now(): string {
    return new Date().toLocaleTimeString();
  }
  function addLog(msg: string, kind: LogLine["kind"] = "info") {
    log = [...log, { t: now(), msg, kind }].slice(-300);
  }

  // ----- folder checkbox tri-state -----
  function folderState(f: TreeFolder): "none" | "some" | "all" {
    const total = f.fileIndices.length;
    if (total === 0) return "none";
    let c = 0;
    for (const i of f.fileIndices) if (checked.has(i)) c++;
    return c === 0 ? "none" : c === total ? "all" : "some";
  }
  function toggleFolder(f: TreeFolder) {
    const next = new Set(checked);
    const st = folderState(f);
    if (st === "all") f.fileIndices.forEach((i) => next.delete(i));
    else f.fileIndices.forEach((i) => next.add(i));
    checked = next;
  }
  function toggle(i: number) {
    const next = new Set(checked);
    next.has(i) ? next.delete(i) : next.add(i);
    checked = next;
  }
  function toggleCollapse(path: string) {
    const next = new Set(collapsed);
    next.has(path) ? next.delete(path) : next.add(path);
    collapsed = next;
  }
  function selectExt(ext: string) {
    checked = new Set(
      realFiles.filter((f) => f.name.toLowerCase().endsWith(ext)).map((f) => f.index),
    );
  }

  async function loadWorks() {
    busy = true;
    error = "";
    try {
      works = await invoke<Work[]>("list_works");
      phase = "ready";
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  function recomputeEta() {
    const t = Date.now();
    const b = recvBytes;
    if (lastSample.t === 0) {
      lastSample = { t, bytes: b, speed: 0 };
      return;
    }
    const dt = (t - lastSample.t) / 1000;
    if (dt < 0.5) return;
    const inst = (b - lastSample.bytes) / dt; // bytes/s
    // smooth (EMA)
    const sp = lastSample.speed > 0 ? lastSample.speed * 0.6 + inst * 0.4 : inst;
    lastSample = { t, bytes: b, speed: sp };
    speedText = sp > 0 ? fmt(sp) + "/s" : "";
    const remain = totalBytes - b;
    if (sp > 1 && remain > 0) {
      const secs = Math.round(remain / sp);
      etaText = secs >= 3600 ? `${Math.floor(secs / 3600)}h${Math.floor((secs % 3600) / 60)}m`
        : secs >= 60 ? `${Math.floor(secs / 60)}m${secs % 60}s`
        : `${secs}s`;
    } else etaText = "";
  }

  onMount(async () => {
    checkUpdate();
    await listen<any>("download-progress", (ev) => {
      const p = ev.payload;
      switch (p.phase) {
        case "resolving":
        case "indexing":
          addLog(p.msg);
          break;
        case "start":
          totalBytes = p.total_bytes ?? 0;
          filesTotal = p.files_total ?? 0;
          recvByIdx = new Map();
          doneCount = 0;
          startedAt = Date.now();
          lastSample = { t: 0, bytes: 0, speed: 0 };
          etaText = "";
          speedText = "";
          addLog(p.msg);
          break;
        case "file-start":
          addLog(p.msg);
          break;
        case "progress": {
          const m = new Map(recvByIdx);
          m.set(p.index, p.received ?? 0);
          recvByIdx = m;
          recomputeEta();
          break;
        }
        case "file-done": {
          // pin this file to its full size so aggregate stays accurate
          const m = new Map(recvByIdx);
          m.set(p.index, p.size ?? m.get(p.index) ?? 0);
          recvByIdx = m;
          doneCount += 1;
          addLog(p.msg, p.skipped ? "info" : "ok");
          break;
        }
        case "complete":
          downloading = false;
          canceling = false;
          etaText = "";
          speedText = "";
          addLog(p.msg, p.cancelled ? "info" : "ok");
          break;
        case "cancelled":
          addLog(p.msg, "info");
          break;
        case "error":
          addLog(p.msg, "err");
          break;
      }
    });
    try {
      const has = await invoke<boolean>("has_session");
      if (has && (await invoke<boolean>("check_session"))) {
        await loadWorks();
        return;
      }
    } catch (_) {}
    phase = "login";
  });

  async function openLogin() {
    error = "";
    try {
      await invoke("open_login");
      polling = true;
      while (polling) {
        await new Promise((r) => setTimeout(r, 2000));
        try {
          if (await invoke<boolean>("capture_session")) {
            polling = false;
            await loadWorks();
            return;
          }
        } catch (_) {}
      }
    } catch (e) {
      error = String(e);
      polling = false;
    }
  }
  async function captureLogin() {
    busy = true;
    error = "";
    try {
      if (await invoke<boolean>("capture_session")) {
        polling = false;
        await loadWorks();
      } else error = "Not logged in yet — finish login in the popup.";
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function openWork(w: Work) {
    selectedWork = w;
    files = [];
    archiveSize = 0;
    checked = new Set();
    collapsed = new Set();
    busy = true;
    error = "";
    try {
      const res = await invoke<{ archive_size: number; files: FileEntry[] }>(
        "list_files",
        { workno: w.workno },
      );
      files = res.files;
      archiveSize = res.archive_size;
      // collapse all folders initially
      const c = new Set<string>();
      const walk = (nodes: TreeNode[]) => {
        for (const n of nodes)
          if (n.kind === "folder") {
            c.add(n.path);
            walk(n.children);
          }
      };
      walk(buildTree(files.filter((f) => !f.is_dir)));
      collapsed = c;
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function logout() {
    try {
      await invoke("logout");
    } catch (_) {}
    works = [];
    selectedWork = null;
    files = [];
    checked = new Set();
    log = [];
    downloading = false;
    polling = false;
    phase = "login";
  }

  async function startWholeDownload() {
    if (!selectedWork) return;
    downloading = true;
    panelOpen = true;
    error = "";
    log = [];
    recvByIdx = new Map();
    totalBytes = 0;
    filesTotal = 1;
    doneCount = 0;
    etaText = "";
    speedText = "";
    lastSample = { t: 0, bytes: 0, speed: 0 };
    addLog(`Starting whole archive → ${outDir}`);
    try {
      await invoke("download_whole", {
        workno: selectedWork.workno,
        workFolder: `[${selectedWork.workno}] ${selectedWork.title}`,
        outDir,
      });
    } catch (e) {
      error = String(e);
      addLog(String(e), "err");
      downloading = false;
    }
  }

  async function startDownload() {
    if (!selectedWork || checked.size === 0) return;
    downloading = true;
    panelOpen = true;
    error = "";
    log = [];
    recvByIdx = new Map();
    totalBytes = selectedSize;
    filesTotal = checked.size;
    doneCount = 0;
    etaText = "";
    speedText = "";
    lastSample = { t: 0, bytes: 0, speed: 0 };
    addLog(`Starting ${checked.size} files → ${outDir}`);
    try {
      await invoke("download", {
        workno: selectedWork.workno,
        workFolder: `[${selectedWork.workno}] ${selectedWork.title}`,
        indices: [...checked],
        outDir,
        concurrency,
      });
    } catch (e) {
      error = String(e);
      addLog(String(e), "err");
      downloading = false;
    }
  }
</script>

<div class="flex h-screen flex-col bg-zinc-950 text-zinc-100">
  <!-- sticky header -->
  <header class="sticky top-0 z-20 flex items-center gap-3 border-b border-zinc-800 bg-zinc-950 px-4 py-3">
    <h1 class="text-lg font-semibold">DLsite Downloader</h1>
    {#if phase === "ready"}
      <span class="text-sm text-zinc-400">{works.length} works</span>
      <input
        class="ml-auto w-64 rounded bg-zinc-900 px-3 py-1.5 text-sm outline-none ring-1 ring-zinc-800 focus:ring-zinc-600"
        placeholder="Filter title / RJ…"
        bind:value={filter}
      />
      <button
        class="rounded bg-zinc-800 px-3 py-1.5 text-sm hover:bg-zinc-700"
        title="Log out / switch account"
        onclick={logout}>Log out</button
      >
    {/if}
  </header>

  {#if updateVersion}
    <div class="mx-4 mt-3 flex items-center gap-3 rounded border border-sky-900 bg-sky-950 px-3 py-2 text-sm text-sky-200">
      <span>Update available: v{updateVersion}</span>
      {#if updateStatus}
        <span class="text-sky-400">{updateStatus}</span>
      {/if}
      <button
        class="ml-auto rounded bg-sky-600 px-3 py-1 text-xs font-medium hover:bg-sky-500 disabled:opacity-50"
        disabled={updating}
        onclick={applyUpdate}>{updating ? "Updating…" : "Update & restart"}</button
      >
      {#if !updating}
        <button class="rounded bg-zinc-800 px-3 py-1 text-xs hover:bg-zinc-700" onclick={() => (updateVersion = "")}>Later</button>
      {/if}
    </div>
  {/if}

  {#if error}
    <div class="mx-4 mt-3 rounded border border-red-900 bg-red-950 px-3 py-2 text-sm text-red-300">
      {error}
    </div>
  {/if}

  {#if phase === "checking"}
    <p class="p-8 text-zinc-400">Checking session…</p>
  {:else if phase === "login"}
    <div class="mx-auto mt-24 max-w-sm space-y-4 text-center">
      <p class="text-zinc-300">Log in to DLsite to load your library.</p>
      <div class="flex justify-center gap-3">
        <button
          class="rounded bg-sky-600 px-4 py-2 text-sm font-medium hover:bg-sky-500 disabled:opacity-50"
          disabled={polling}
          onclick={openLogin}>{polling ? "Waiting for login…" : "Open DLsite login"}</button
        >
        {#if polling}
          <button class="rounded bg-zinc-800 px-4 py-2 text-sm hover:bg-zinc-700" disabled={busy} onclick={captureLogin}>Check now</button>
        {/if}
      </div>
      <p class="text-xs text-zinc-500">A popup opens the real DLsite login (captcha/2FA OK). The library loads automatically after sign-in.</p>
    </div>
  {:else}
    <div class="flex min-h-0 flex-1">
      <!-- library list -->
      <aside class="w-[340px] shrink-0 overflow-y-auto border-r border-zinc-800">
        {#each filteredWorks as w (w.workno)}
          <button
            class="flex w-full items-center gap-3 border-b border-zinc-900 px-3 py-2 text-left hover:bg-zinc-900 {selectedWork?.workno === w.workno ? 'bg-zinc-900' : ''}"
            onclick={() => openWork(w)}
          >
            {#if w.thumb_url}
              <img src={w.thumb_url} alt="" class="h-12 w-12 rounded object-cover" />
            {:else}
              <div class="h-12 w-12 rounded bg-zinc-800"></div>
            {/if}
            <span class="min-w-0">
              <span class="block truncate text-sm">{w.title}</span>
              <span class="block truncate text-xs text-zinc-500">{w.workno} · {w.maker}</span>
            </span>
          </button>
        {/each}
      </aside>

      <!-- detail -->
      <section class="flex min-w-0 flex-1 flex-col">
        {#if !selectedWork}
          <p class="p-4 text-zinc-500">Select a work to list its files.</p>
        {:else}
          <!-- sticky detail header -->
          <div class="sticky top-0 z-10 border-b border-zinc-800 bg-zinc-950 px-4 py-3">
            <h2 class="truncate text-base font-medium">{selectedWork.title}</h2>
            <p class="text-xs text-zinc-500">{selectedWork.workno} · {selectedWork.maker}</p>
            {#if !(busy && files.length === 0)}
              <div class="mt-2 flex flex-wrap items-center gap-2 text-sm">
                <button class="rounded bg-zinc-800 px-2 py-1 hover:bg-zinc-700" onclick={() => selectExt(".wav")}>Select .wav</button>
                <button class="rounded bg-zinc-800 px-2 py-1 hover:bg-zinc-700" onclick={() => selectExt(".flac")}>.flac</button>
                <button class="rounded bg-zinc-800 px-2 py-1 hover:bg-zinc-700" onclick={() => selectExt(".mp3")}>.mp3</button>
                <button class="rounded bg-zinc-800 px-2 py-1 hover:bg-zinc-700" onclick={() => (checked = new Set(realFiles.map((f) => f.index)))}>All</button>
                <button class="rounded bg-zinc-800 px-2 py-1 hover:bg-zinc-700" onclick={() => (checked = new Set())}>None</button>
                <span class="ml-auto text-zinc-400">{checked.size} selected · {fmt(selectedSize)}</span>
              </div>
            {/if}
          </div>

          <!-- scrolling tree -->
          <div class="min-h-0 flex-1 overflow-y-auto p-2">
            {#if busy && files.length === 0}
              <p class="p-2 text-zinc-400">Reading file list…</p>
            {:else}
              {#snippet nodeView(node: TreeNode, depth: number)}
                {#if node.kind === "folder"}
                  {@const st = folderState(node)}
                  {@const open = !collapsed.has(node.path)}
                  <div
                    class="flex items-center gap-2 rounded px-2 py-1 text-sm hover:bg-zinc-900"
                    style="padding-left: {depth * 16 + 8}px"
                  >
                    <input
                      type="checkbox"
                      class="dl-check"
                      checked={st === "all"}
                      indeterminate={st === "some"}
                      onchange={() => toggleFolder(node)}
                    />
                    <button class="flex min-w-0 flex-1 items-center gap-1.5 text-left" onclick={() => toggleCollapse(node.path)}>
                      <ChevronRight size={14} class="shrink-0 text-zinc-500 transition-transform {open ? 'rotate-90' : ''}" />
                      {#if open}
                        <FolderOpen size={15} class="shrink-0 text-amber-400" />
                      {:else}
                        <Folder size={15} class="shrink-0 text-amber-400" />
                      {/if}
                      <span class="truncate font-medium">{node.name}</span>
                      {#each node.exts as e}
                        <span class="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400">{e}</span>
                      {/each}
                      <span class="text-xs text-zinc-600">({node.fileIndices.length})</span>
                    </button>
                  </div>
                  {#if open}
                    {#each node.children as child}
                      {@render nodeView(child, depth + 1)}
                    {/each}
                  {/if}
                {:else}
                  {@const Icon = fileIcon(node.label)}
                  <label
                    class="flex items-center gap-2 rounded px-2 py-1 text-sm hover:bg-zinc-900"
                    style="padding-left: {depth * 16 + 8}px"
                  >
                    <input type="checkbox" class="dl-check" checked={checked.has(node.entry.index)} onchange={() => toggle(node.entry.index)} />
                    <Icon size={15} class="shrink-0 {iconColor(node.label)}" />
                    <span class="min-w-0 flex-1 truncate">{node.label}</span>
                    <span class="text-xs text-zinc-500">{fmt(node.entry.comp_size)}</span>
                  </label>
                {/if}
              {/snippet}
              {#each tree as node}
                {@render nodeView(node, 0)}
              {/each}
            {/if}
          </div>

          <!-- sticky footer: out dir + concurrency + download -->
          <div class="sticky bottom-0 z-10 flex items-center gap-2 border-t border-zinc-800 bg-zinc-950 px-4 py-3">
            <input class="flex-1 rounded bg-zinc-900 px-3 py-2 text-sm outline-none ring-1 ring-zinc-800" bind:value={outDir} />
            <button class="rounded bg-zinc-800 px-3 py-2 text-sm hover:bg-zinc-700" title="Choose folder" onclick={pickFolder}>
              <Folder size={16} class="text-amber-400" />
            </button>
            <label class="flex items-center gap-1.5 text-xs text-zinc-400" title="Parallel downloads">
              <span>parallel</span>
              <select class="rounded bg-zinc-900 px-2 py-2 text-sm ring-1 ring-zinc-800 outline-none" bind:value={concurrency}>
                {#each [1, 2, 3, 4, 5, 6] as n}<option value={n}>{n}</option>{/each}
              </select>
            </label>
            {#if downloading}
              <button
                class="rounded bg-red-700 px-4 py-2 text-sm font-medium hover:bg-red-600 disabled:opacity-50"
                disabled={canceling}
                onclick={cancelDownload}>{canceling ? "Cancelling…" : "Cancel"}</button
              >
            {:else}
              <button
                class="rounded bg-zinc-800 px-3 py-2 text-sm hover:bg-zinc-700"
                title="Download the whole work as a compressed .zip"
                onclick={startWholeDownload}
                >Download All Contents{archiveSize ? ` (${fmt(archiveSize)})` : ""}</button
              >
              <button
                class="rounded bg-emerald-600 px-4 py-2 text-sm font-medium hover:bg-emerald-500 disabled:opacity-50"
                disabled={checked.size === 0}
                onclick={startDownload}>Download {checked.size}</button
              >
            {/if}
          </div>
        {/if}
      </section>
    </div>

    <!-- bottom progress panel -->
    <div class="border-t border-zinc-800 bg-zinc-900">
      <button class="flex w-full items-center gap-3 px-4 py-2 text-left text-sm" onclick={() => (panelOpen = !panelOpen)}>
        <span class="text-zinc-500">{panelOpen ? "▾" : "▸"}</span>
        <span class="font-medium">Progress</span>
        {#if downloading || doneCount > 0}
          <span class="text-zinc-400">{doneCount}/{filesTotal} files</span>
          <span class="ml-auto whitespace-nowrap text-zinc-400">
            {fmt(recvBytes)} / {fmt(totalBytes)} · {overallPct}%
            {#if speedText}· {speedText}{/if}
            {#if etaText}· ETA {etaText}{/if}
          </span>
        {:else}
          <span class="ml-auto text-zinc-600">idle</span>
        {/if}
      </button>
      {#if downloading || doneCount > 0}
        <div class="px-4 pb-2">
          <div class="h-1.5 w-full overflow-hidden rounded bg-zinc-800">
            <div class="h-full bg-emerald-500 transition-all" style="width: {overallPct}%"></div>
          </div>
        </div>
      {/if}
      {#if panelOpen}
        <div class="max-h-40 overflow-y-auto border-t border-zinc-800 px-4 py-2 font-mono text-xs">
          {#each log as l}
            <div class={l.kind === "err" ? "text-red-400" : l.kind === "ok" ? "text-emerald-400" : "text-zinc-400"}>
              <span class="text-zinc-600">{l.t}</span> {l.msg}
            </div>
          {/each}
          {#if log.length === 0}
            <div class="text-zinc-600">No activity yet.</div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>
