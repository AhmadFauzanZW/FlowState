"use client";

import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { ApiRequestError, request } from "../app/request";
import Icon from "./Icon";
import CodeContent from "./CodeContent";
import RawFileActions from "./RawFileActions";
import RepoCollaborators from "./RepoCollaborators";
import RepoPullRequests, { RepoBranchSettings } from "./RepoPullRequests";
import ConflictWorkspace from "./ConflictWorkspace";
import { m } from "motion/react";
import { useMotionPreference } from "./MotionEffects";

type Repository = { owner: string; name: string; default_branch: string; role?: "owner" | "read" | "write" };
type Entry = { name: string; path: string; type: "directory" | "file"; blob: string | null };
type Browse = { repository: { owner: string; name: string }; branch: string; head: string | null; path: string; breadcrumbs: { name: string; path: string }[]; entries: Entry[] };
type Blob = { path: string; size: number; preview: { kind: "text"; encoding: "utf-8"; content: string } | { kind: "unavailable"; reason: "binary" | "too_large" } };
type DirectoryState = { entries: Entry[]; loading: boolean; error: string };
type Props = { repository: Repository; token: string; canManage: boolean; onBack: () => void; onDeleted: (repository: Repository) => Promise<void>; onRenamed: (repository: Repository, newName: string) => Promise<void> };

async function getJson<T>(url: string, token: string, signal: AbortSignal): Promise<T> {
  const response = await fetch(url, { headers: { authorization: `Bearer ${token}` }, cache: "no-store", signal });
  if (!response.ok) {
    const payload = await response.json().catch(() => null) as { error?: { message?: string } } | null;
    throw new Error(payload?.error?.message ?? `Gagal memuat repo (${response.status}).`);
  }
  return response.json() as Promise<T>;
}

export default function RepoBrowser({ repository, token, canManage, onBack, onDeleted, onRenamed }: Props) {
  const [view, setView] = useState<"code" | "pulls" | "conflicts" | "settings">("code");
  const [settingsView, setSettingsView] = useState<"general" | "collaborators" | "branches" | "danger">("collaborators");
  const [renameValue, setRenameValue] = useState(repository.name);
  const [renaming, setRenaming] = useState(false);
  const [renameError, setRenameError] = useState("");
  const [confirmRepo, setConfirmRepo] = useState("");
  const [deletePassword, setDeletePassword] = useState("");
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState("");
  const fullName = `${repository.owner}/${repository.name}`;
  const canWrite = canManage || repository.role === "write";
  const reduced = useMotionPreference();
  const [branch, setBranch] = useState(repository.default_branch);
  const [branches, setBranches] = useState<string[]>([repository.default_branch]);
  const [refsStatus, setRefsStatus] = useState<"loading" | "ready" | "error">("loading");
  const [refsRevision, setRefsRevision] = useState(0);
  const [selectedFile, setSelectedFile] = useState("");
  const [browse, setBrowse] = useState<Browse | null>(null);
  const [directories, setDirectories] = useState(new Map<string, DirectoryState>());
  const [expanded, setExpanded] = useState(new Set<string>());
  const [blob, setBlob] = useState<Blob | null>(null);
  const [loading, setLoading] = useState(false);
  const [fileLoading, setFileLoading] = useState(false);
  const [error, setError] = useState("");
  const [fileError, setFileError] = useState("");
  const [treeRevision, setTreeRevision] = useState(0);
  const [treeNotice, setTreeNotice] = useState("");
  const [cloneNotice, setCloneNotice] = useState("");
  const [setupCopied, setSetupCopied] = useState("");
  const cloneCommand = `flow clone ${repository.owner}/${repository.name} ${repository.name}`;
  const initSnippet = `flow init\nflow connect --repo ${fullName}\nflow add AGENTS.md CHANGELOG.md docs/\nflow commit -m "initial commit"\nflow push`;
  const existingSnippet = `flow connect --repo ${fullName}\nflow push`;

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      setSetupCopied(`Perintah ${label} disalin.`);
    } catch {
      setSetupCopied("Clipboard tidak tersedia. Salin perintah di atas secara manual.");
    }
  }

  async function copyCloneCommand() {
    try {
      await navigator.clipboard.writeText(cloneCommand);
      setCloneNotice("Perintah clone disalin.");
    } catch {
      setCloneNotice("Clipboard tidak tersedia. Salin perintah di atas secara manual.");
    }
  }

  async function submitRenameRepo(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const nextName = renameValue.trim().toLowerCase();
    if (renaming || !nextName || nextName === repository.name) return;
    setRenaming(true);
    setRenameError("");
    try {
      await request(`${base}/rename`, token, {
        method: "POST",
        body: JSON.stringify({ name: nextName }),
      });
      await onRenamed(repository, nextName);
    } catch (cause) {
      if (cause instanceof ApiRequestError && cause.status === 409) {
        setRenameError(`Nama ${repository.owner}/${nextName} sudah digunakan.`);
      } else {
        setRenameError(cause instanceof Error ? cause.message : "Repositori gagal diubah namanya.");
      }
      setRenaming(false);
    }
  }

  function resetDeleteForm() {
    setConfirmRepo("");
    setDeletePassword("");
    setDeleteError("");
  }

  async function submitDeleteRepo(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (deleting || confirmRepo !== fullName || !deletePassword) return;
    setDeleting(true);
    setDeleteError("");
    const password = deletePassword;
    setDeletePassword("");
    try {
      await request(`${base}/delete`, token, {
        method: "POST",
        body: JSON.stringify({ confirm_repo: confirmRepo, password }),
      });
      await onDeleted(repository);
    } catch (cause) {
      if (cause instanceof ApiRequestError && cause.status === 401) {
        setDeleteError("Password akun salah. Repositori tidak dihapus.");
      } else if (cause instanceof ApiRequestError && cause.status === 429) {
        setDeleteError("Server sedang sibuk. Coba lagi sebentar.");
      } else {
        setDeleteError(cause instanceof Error ? cause.message : "Repositori gagal dihapus.");
      }
      setDeleting(false);
    }
  }
  const treeHeaderRef = useRef<HTMLDivElement>(null);
  const pendingDirectories = useRef(new Map<string, AbortController>());
  const treeId = useId();
  const base = `/api/v1/repos/${encodeURIComponent(repository.owner)}/${encodeURIComponent(repository.name)}`;
  const currentBlob = blob?.path === selectedFile ? blob : null;

  function refreshBranches() {
    setRefsStatus("loading");
    setRefsRevision(current => current + 1);
  }

  useEffect(() => {
    const controller = new AbortController();
    getJson<{ refs: Record<string, string | null> }>(`${base}/refs`, token, controller.signal)
      .then(result => {
        if (controller.signal.aborted) return;
        setBranches(Object.keys(result.refs));
        setRefsStatus("ready");
      })
      .catch(() => { if (!controller.signal.aborted) setRefsStatus("error"); });
    return () => controller.abort();
  }, [base, token, refsRevision]);

  useEffect(() => {
    const controller = new AbortController();
    const pending = pendingDirectories.current;
    pending.forEach(request => request.abort());
    pending.clear();
    setDirectories(new Map());
    setExpanded(new Set());
    setLoading(true);
    setError("");
    setBrowse(null);
    const query = new URLSearchParams({ ref: branch, path: "" });
    getJson<Browse>(`${base}/browse?${query}`, token, controller.signal)
      .then(result => { if (!controller.signal.aborted) setBrowse(result); })
      .catch(cause => { if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : "Isi repo tidak dapat dibaca."); })
      .finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => {
      controller.abort();
      pending.forEach(request => request.abort());
      pending.clear();
    };
  }, [base, token, branch, treeRevision]);

  useEffect(() => {
    if (!selectedFile) return;
    const controller = new AbortController();
    setFileLoading(true);
    setFileError("");
    setBlob(null);
    const query = new URLSearchParams({ ref: branch, path: selectedFile });
    getJson<Blob>(`${base}/blob?${query}`, token, controller.signal)
      .then(setBlob)
      .catch(cause => { if (!controller.signal.aborted) setFileError(cause instanceof Error ? cause.message : "File tidak dapat dibaca."); })
      .finally(() => { if (!controller.signal.aborted) setFileLoading(false); });
    return () => controller.abort();
  }, [base, token, branch, selectedFile]);

  function loadDirectory(path: string, retryButton?: HTMLButtonElement) {
    if (pendingDirectories.current.has(path)) return;
    const controller = new AbortController();
    pendingDirectories.current.set(path, controller);
    setDirectories(current => new Map(current).set(path, { entries: current.get(path)?.entries ?? [], loading: true, error: current.get(path)?.error ?? "" }));
    const query = new URLSearchParams({ ref: branch, path });
    getJson<Browse>(`${base}/browse?${query}`, token, controller.signal)
      .then(result => {
        if (controller.signal.aborted) return;
        if (result.head !== browse?.head) {
          setSelectedFile("");
          setBlob(null);
          setTreeNotice("Branch berubah di server. Tree diperbarui; pilih file lagi.");
          treeHeaderRef.current?.focus();
          setTreeRevision(current => current + 1);
          return;
        }
        if (retryButton && document.activeElement === retryButton) document.getElementById(`${treeId}-${encodeURIComponent(path)}-toggle`)?.focus();
        setDirectories(current => new Map(current).set(path, { entries: result.entries, loading: false, error: "" }));
      })
      .catch(cause => {
        if (!controller.signal.aborted) setDirectories(current => new Map(current).set(path, { entries: [], loading: false, error: cause instanceof Error ? cause.message : "Folder tidak dapat dibaca." }));
      })
      .finally(() => {
        if (pendingDirectories.current.get(path) === controller) pendingDirectories.current.delete(path);
      });
  }

  function toggleDirectory(entry: Entry) {
    const next = !expanded.has(entry.path);
    setExpanded(current => {
      const updated = new Set(current);
      if (next) updated.add(entry.path); else updated.delete(entry.path);
      return updated;
    });
    if (next && !directories.has(entry.path)) loadDirectory(entry.path);
  }

  function chooseBranch(nextBranch: string) {
    setSelectedFile("");
    setBlob(null);
    setTreeNotice("");
    setBranch(nextBranch);
  }

  function renderEntries(entries: Entry[], nested = false) {
    return <m.ul className="tree-list" initial={nested && !reduced ? { opacity: .55, y: -3 } : false} animate={{ opacity: 1, y: 0 }} transition={{ duration: reduced ? 0 : .16 }}>{entries.map(entry => {
      const isDirectory = entry.type === "directory";
      const isExpanded = expanded.has(entry.path);
      const directory = directories.get(entry.path);
      const childrenId = `${treeId}-${encodeURIComponent(entry.path)}`;
      return <li key={entry.path}>
        <button type="button" className={`browser-entry${selectedFile === entry.path ? " selected" : ""}`} id={isDirectory ? `${childrenId}-toggle` : undefined} aria-label={`${isDirectory ? "Folder" : "Buka pratinjau"} ${entry.name}`} aria-expanded={isDirectory ? isExpanded : undefined} aria-controls={isDirectory ? childrenId : undefined} aria-current={selectedFile === entry.path ? "true" : undefined} onClick={() => isDirectory ? toggleDirectory(entry) : setSelectedFile(entry.path)}>
          <m.span className={`tree-chevron${isExpanded ? " expanded" : ""}${isDirectory ? "" : " spacer"}`} initial={false} animate={{ rotate: isExpanded ? 90 : 0 }} transition={{ duration: reduced ? 0 : .16 }} aria-hidden="true"><Icon name="chevronRight" /></m.span>
          <span className={`browser-entry-icon ${entry.type}`} aria-hidden="true"><Icon name={isDirectory ? "folder" : "file"} /></span>
          <span className="browser-entry-name">{entry.name}</span>
        </button>
        {isDirectory && <div id={childrenId} hidden={!isExpanded} className="tree-directory-children">
          {isExpanded && directory?.loading && <p className="tree-status" role="status">Memuat {entry.name}…</p>}
          {isExpanded && directory?.error && <div className="tree-error"><p role="alert">{directory.error}</p><button type="button" onClick={event => loadDirectory(entry.path, event.currentTarget)} aria-disabled={directory.loading} aria-label={`Coba lagi folder ${entry.name}`}>{directory.loading ? "Memuat…" : "Coba lagi"}</button></div>}
          {isExpanded && directory && !directory.loading && !directory.error && (directory.entries.length ? renderEntries(directory.entries, true) : <p className="tree-status">Folder kosong.</p>)}
        </div>}
      </li>;
    })}</m.ul>;
  }

  return (
    <section className="repo-browser" aria-label={`Isi repo ${repository.owner}/${repository.name}`}>
      <header className="repo-context">
        <div className="repo-browser-top"><button type="button" className="browser-back" onClick={onBack}><Icon name="arrowLeft" /> Semua repo</button><span className="browser-private"><Icon name="shield" /> Privat</span></div>
        <div className="repo-identity"><p className="repository-owner">{repository.owner} /</p><h1>{repository.name}</h1></div>
        <nav className="repo-navigation" aria-label="Navigasi repo">
          <button type="button" aria-current={view === "code" ? "page" : undefined} onClick={() => { resetDeleteForm(); setView("code"); }}><Icon name="terminal" /> Code</button>
          <button type="button" aria-current={view === "pulls" ? "page" : undefined} onClick={() => { resetDeleteForm(); setView("pulls"); }}><Icon name="branch" /> Pull requests</button>
          <button type="button" aria-current={view === "conflicts" ? "page" : undefined} onClick={() => { resetDeleteForm(); setView("conflicts"); }}><Icon name="grid" /> Konflik</button>
          {canManage && <button type="button" aria-current={view === "settings" ? "page" : undefined} onClick={() => setView("settings")}><Icon name="shield" /> Settings</button>}
        </nav>
      </header>
      {view === "pulls" ? <RepoPullRequests base={base} token={token} branches={branches} refsStatus={refsStatus} refreshBranches={refreshBranches} isOwner={canManage} canWrite={canWrite} onMerged={() => {
        setSelectedFile(""); setBlob(null); setTreeRevision(current => current + 1);
      }} /> : view === "conflicts" ? <ConflictWorkspace base={base} token={token} branches={branches} refsStatus={refsStatus} refreshBranches={refreshBranches} isOwner={canManage} onResolved={() => {
        setSelectedFile(""); setBlob(null); setTreeRevision(current => current + 1);
      }} /> : view === "settings" && canManage ? <div className="repo-settings">
        <nav className="repo-settings-nav" aria-label="Pengaturan repo">
          <button type="button" className="text-button" aria-current={settingsView === "general" ? "page" : undefined} onClick={() => { resetDeleteForm(); setRenameError(""); setRenameValue(repository.name); setSettingsView("general"); }}>General</button>
          <button type="button" className="text-button" aria-current={settingsView === "collaborators" ? "page" : undefined} onClick={() => { resetDeleteForm(); setSettingsView("collaborators"); }}>Collaborators</button>
          <button type="button" className="text-button" aria-current={settingsView === "branches" ? "page" : undefined} onClick={() => { resetDeleteForm(); setSettingsView("branches"); }}>Branches</button>
          <button type="button" className="text-button danger-nav" aria-current={settingsView === "danger" ? "page" : undefined} onClick={() => { setDeleteError(""); setSettingsView("danger"); }}>Danger zone</button>
        </nav>
        <div className="repo-settings-content">
          {settingsView === "general" ? <section className="token-composer" aria-labelledby="rename-repo-title" aria-busy={renaming}>
            <div className="repo-section-heading">
              <h2 id="rename-repo-title">Ubah nama repositori</h2>
            </div>
            <p className="fine-print">Mengubah nama memperbarui alamat repositori dan token CLI aktif yang mengizinkan repo ini. Pada clone lokal, jalankan <code>flow remote set {repository.owner}/&lt;nama-baru&gt;</code> atau <code>flow connect</code> untuk menyelaraskan remote.</p>
            <form className="form repo-action-form" onSubmit={submitRenameRepo}>
              <label htmlFor="rename-repo-input">Nama repositori baru</label>
              <input id="rename-repo-input" value={renameValue} onChange={event => setRenameValue(event.target.value.toLowerCase())} pattern="[a-z0-9][a-z0-9_\-]*" maxLength={63} autoComplete="off" spellCheck={false} required disabled={renaming} />
              {renameError && <p className="message error" role="alert">{renameError}</p>}
              <button type="submit" className="primary-button compact" disabled={renaming || !renameValue.trim() || renameValue.trim().toLowerCase() === repository.name}>{renaming ? "Menyimpan…" : "Simpan nama baru"}</button>
            </form>
          </section> : settingsView === "collaborators" ? <RepoCollaborators owner={repository.owner} name={repository.name} token={token} /> : settingsView === "branches" ? <RepoBranchSettings base={base} token={token} branches={branches} refsStatus={refsStatus} refreshBranches={refreshBranches} /> : <section className="token-composer danger-panel" aria-labelledby="delete-repo-title" aria-busy={deleting}>
            <div className="repo-section-heading">
              <h2 id="delete-repo-title">Hapus repositori</h2>
            </div>
            <p className="fine-print">Tindakan ini menghapus repositori <code>{fullName}</code> secara permanen di server beserta seluruh commit, branch (termasuk yang dilindungi), objek, pull request, persetujuan, kolaborator, dan aturan branch. Token CLI yang mengizinkan repo ini akan dicabut atau dipangkas. Data yang sudah dihapus tidak dapat dipulihkan.</p>
            <form className="form repo-action-form" onSubmit={submitDeleteRepo}>
              <label htmlFor="delete-repo-confirm">Ketik <code>{fullName}</code> untuk konfirmasi</label>
              <input id="delete-repo-confirm" value={confirmRepo} onChange={event => setConfirmRepo(event.target.value)} autoComplete="off" spellCheck={false} required disabled={deleting} placeholder={fullName} />
              <label htmlFor="delete-repo-password">Password akun</label>
              <input id="delete-repo-password" type="password" value={deletePassword} onChange={event => setDeletePassword(event.target.value)} autoComplete="current-password" maxLength={256} required disabled={deleting} />
              {deleteError && <p className="message error" role="alert">{deleteError}</p>}
              <button type="submit" className="danger-button" disabled={deleting || confirmRepo !== fullName || !deletePassword}>{deleting ? "Menghapus…" : "Hapus repositori permanen"}</button>
            </form>
          </section>}
        </div>
      </div> : <>
      <div className="repo-code-tools">
        <label className="branch-picker"><span>Branch</span><span className="select-control branch-control"><Icon name="branch" /><select value={branch} onChange={event => chooseBranch(event.target.value)}>{branches.map(item => <option key={item} value={item}>{item}</option>)}</select></span></label>
        <div className="repo-clone-tools"><details><summary className="text-button">Clone repo</summary><div className="repo-clone-panel"><p>Gunakan CLI FlowState dengan server dan token yang sudah dikonfigurasi.</p><code>{cloneCommand}</code><button className="text-button" type="button" onClick={copyCloneCommand}>Salin perintah clone</button><span role="status">{cloneNotice}</span></div></details></div>
      </div>
      {refsStatus === "error" && <p className="message error" role="alert">Daftar branch tidak dapat dimuat. <button type="button" className="text-button" onClick={refreshBranches}>Muat ulang branch</button></p>}
      <div className="explorer-workbench">
        {!loading && browse && browse.head === null ? <section className="quick-setup" aria-labelledby="quick-setup-title">
          <div className="quick-setup-head">
            <Icon name="terminal" />
            <div>
              <h2 id="quick-setup-title">Mulai cepat: {fullName}</h2>
              <p>{canWrite ? `Repositori ini masih kosong di branch ${branch}. Buat Token CLI Write untuk repo ini di menu Akses, lalu pilih salah satu cara di bawah.` : "Belum ada commit yang bisa kamu baca di branch ini."}</p>
            </div>
          </div>
          {canWrite && <div className="quick-setup-blocks">
            <div className="quick-setup-card">
              <div className="quick-setup-card-head">
                <h3>Buat workspace baru dari terminal</h3>
                <button type="button" className="text-button" onClick={() => copyText(initSnippet, "buat repo baru")}>Salin</button>
              </div>
              <pre><code>{initSnippet}</code></pre>
            </div>
            <div className="quick-setup-card">
              <div className="quick-setup-card-head">
                <h3>Atau push workspace lokal yang sudah ada</h3>
                <button type="button" className="text-button" onClick={() => copyText(existingSnippet, "push repo lokal")}>Salin</button>
              </div>
              <pre><code>{existingSnippet}</code></pre>
              <p className="fine-print">Commit yang dibuat secara lokal sebelum terhubung remote akan otomatis diberi ulang identitas akunmu saat <code>flow push</code>.</p>
            </div>
            <div className="quick-setup-card">
              <div className="quick-setup-card-head">
                <h3>Atau clone repositori kosong</h3>
                <button type="button" className="text-button" onClick={() => copyText(cloneCommand, "clone")}>Salin</button>
              </div>
              <pre><code>{cloneCommand}</code></pre>
            </div>
            {setupCopied && <p className="tree-status" role="status">{setupCopied}</p>}
          </div>}
        </section> : <>
        <nav className="browser-shell" aria-label="Tree folder dan file" aria-busy={loading}>
          <div className="browser-toolbar" ref={treeHeaderRef} tabIndex={-1}><span className="tree-root"><Icon name="folder" /> {repository.name}</span>{browse?.head && <span className="browser-head" title={browse.head}>Tree HEAD {browse.head.slice(0, 8)}</span>}</div>
          {treeNotice && <p className="tree-status" role="status">{treeNotice}</p>}
          {error && <p className="browser-message browser-error" role="alert">{error}</p>}
          {loading && <p className="browser-message" role="status">Memuat isi repo…</p>}
          {!loading && browse && (browse.entries.length === 0 ? <p className="browser-message">Belum ada file.</p> : <div className="browser-entries">{renderEntries(browse.entries)}</div>)}
        </nav>
        {selectedFile ? <section className="file-preview" aria-label={`Pratinjau ${selectedFile}`}>
          <div className="file-preview-heading"><div><p className="preview-label">Pratinjau file</p><m.h2 key={selectedFile} initial={reduced ? false : { opacity: .6, y: 3 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: reduced ? 0 : .16 }}>{selectedFile}</m.h2></div><button type="button" onClick={() => { setSelectedFile(""); setBlob(null); }} aria-label="Tutup pratinjau"><Icon name="close" /></button></div>
          {fileLoading && <p className="browser-message" role="status">Memuat file…</p>}
          {fileError && <p className="browser-message browser-error" role="alert">{fileError}</p>}
          {!fileLoading && currentBlob?.preview.kind === "text" && <RawFileActions key={selectedFile} path={selectedFile} content={currentBlob.preview.content} />}
          {currentBlob?.preview.kind === "text" && <m.pre className="file-content" initial={reduced ? false : { opacity: .6, y: 3 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: reduced ? 0 : .16 }} tabIndex={0} aria-label={`Isi file ${selectedFile}`}><CodeContent content={currentBlob.preview.content} filename={selectedFile} /></m.pre>}
          {currentBlob?.preview.kind === "unavailable" && <p className="browser-message">{currentBlob.preview.reason === "binary" ? "File biner tidak bisa ditampilkan sebagai teks." : "File terlalu besar untuk pratinjau."}</p>}
          {currentBlob && <p className="file-size">{new Intl.NumberFormat("id-ID").format(currentBlob.size)} byte</p>}
        </section> : <section className="preview-placeholder" aria-label="Pratinjau file"><Icon name="file" /><h2>Pilih file untuk mulai membaca.</h2><p>Folder tetap terbuka saat kamu membaca.<br />Pilih file dari tree untuk melihat isinya.</p><span>Snapshot branch <code>{branch}</code></span></section>}
        </>}
      </div>
      </>}
    </section>
  );
}
