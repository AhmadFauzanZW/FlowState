"use client";

import { FormEvent, useCallback, useEffect, useRef, useState } from "react";
import RepoBrowser from "../components/RepoBrowser";
import RepositoryOverview from "../components/RepositoryOverview";
import { RepoInvitationInbox } from "../components/RepoCollaborators";
import AccountInvites from "../components/AccountInvites";
import InviteRegistration from "../components/InviteRegistration";
import DocsContent from "../components/DocsContent";
import DownloadsHub from "../components/DownloadsHub";
import Icon from "../components/Icon";
import { AuthEmblem, MotionButton, MotionForm, MotionSection, MotionSelection } from "../components/MotionEffects";
import { request } from "./request";
import { submitAccount as submitAccountRequest } from "./account-submission";
import { FlowStateMark } from "../components/FlowStateMark";

type Repository = { owner: string; name: string; default_branch: string; role?: "owner" | "read" | "write" };
type User = { username: string; display_name: string };
type WorkspaceView = "repositories" | "invitations" | "access" | "downloads" | "administration" | "docs";
const viewLabel: Record<WorkspaceView, string> = { repositories: "Repositori", invitations: "Undangan repo", access: "Token CLI", downloads: "Unduhan", administration: "Administrasi", docs: "Dokumentasi" };
const repoRole = (repo: Repository, username?: string) => repo.owner === username || repo.role === "owner" ? "Pemilik" : repo.role === "write" ? "Write" : repo.role === "read" ? "Read" : "";
type PersonalToken = { token_id: string; name: string; scopes: string[]; repositories: string[]; created_at: string; expires_at: string };

export default function Home() {
  const [token, setTokenState] = useState("");
  const session = useRef<{ token: string; controller: AbortController } | null>(null);
  const setToken = useCallback((value: string) => {
    session.current?.controller.abort();
    session.current = value ? { token: value, controller: new AbortController() } : null;
    setTokenState(value);
  }, []);
  const [user, setUser] = useState<User | null>(null);
  const [repositories, setRepositories] = useState<Repository[]>([]);
  const [selectedRepository, setSelectedRepository] = useState<Repository | null>(null);
  const [personalTokens, setPersonalTokens] = useState<PersonalToken[]>([]);
  const [setupRequired, setSetupRequired] = useState<boolean | null>(null);
  const [setupStatusError, setSetupStatusError] = useState(false);
  const [setupCheck, setSetupCheck] = useState(0);
  const [showInviteRegistration, setShowInviteRegistration] = useState(false);
  const [canManageInvites, setCanManageInvites] = useState(false);
  const [workspaceReady, setWorkspaceReady] = useState(false);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [bootstrapSecret, setBootstrapSecret] = useState("");
  const [repoName, setRepoName] = useState("");
  const [patName, setPatName] = useState("");
  const [patRepository, setPatRepository] = useState("");
  const [patScope, setPatScope] = useState("repo:read");
  const patCanWrite = repositories.some(repo => `${repo.owner}/${repo.name}` === patRepository && (repo.role === "write" || repo.owner === user?.username));
  const [patLifetime, setPatLifetime] = useState("30");
  const [newPat, setNewPat] = useState<{ tokenId: string; value: string } | null>(null);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [workspaceView, setWorkspaceView] = useState<WorkspaceView>("repositories");
  const [showRepositoryForm, setShowRepositoryForm] = useState(false);
  const [showPatForm, setShowPatForm] = useState(false);
  const [repositoryFilter, setRepositoryFilter] = useState("");
  const [repositoryLayout, setRepositoryLayout] = useState<"grid" | "list">("list");
  const filteredRepositories = repositories.filter(repo => `${repo.owner}/${repo.name}`.toLowerCase().includes(repositoryFilter.toLowerCase()));
  const workAreaRef = useRef<HTMLDivElement>(null);
  const repoToggleRef = useRef<HTMLButtonElement>(null);
  const patSecretRef = useRef<HTMLTextAreaElement>(null);
  const patTriggerRef = useRef<HTMLButtonElement>(null);
  const restorePatFocus = useRef(false);
  const authTitle = useRef<HTMLHeadingElement>(null);
  const retryButton = useRef<HTMLButtonElement>(null);
  const retryingSetup = useRef(false);
  const signedInUsername = workspaceReady ? user?.username : undefined;
  const showLibrary = workspaceView === "repositories";
  const showAdministration = workspaceView === "administration" && !selectedRepository && canManageInvites;

  const clearSession = useCallback(() => {
    setToken("");
    setUser(null);
    setWorkspaceReady(false);
    setCanManageInvites(false);
    setRepositories([]);
    setSelectedRepository(null);
    setPersonalTokens([]);
    setNewPat(null);
    restorePatFocus.current = false;
    setPatRepository("");
    setPatName("");
    setRepoName("");
    setRepositoryFilter("");
    setWorkspaceView("repositories");
    setShowRepositoryForm(false);
    setShowPatForm(false);
    setBusy(false);
    setError("");
    setNotice("");
  }, [setToken]);

  useEffect(() => {
    if (signedInUsername) workAreaRef.current?.focus();
  }, [workspaceView, selectedRepository, signedInUsername]);

  useEffect(() => {
    if (!showRepositoryForm) repoToggleRef.current?.focus();
  }, [showRepositoryForm]);

  useEffect(() => {
    if (!retryingSetup.current) return;
    if (setupRequired !== null) authTitle.current?.focus();
    else if (setupStatusError) retryButton.current?.focus();
    else return;
    retryingSetup.current = false;
  }, [setupRequired, setupStatusError]);

  useEffect(() => {
    if (newPat && workspaceView === "access") patSecretRef.current?.focus();
  }, [newPat, workspaceView]);

  useEffect(() => {
    if (workspaceView === "access" && !newPat && !busy && restorePatFocus.current) {
      patTriggerRef.current?.focus();
      restorePatFocus.current = false;
    }
  }, [newPat, workspaceView, busy]);

  useEffect(() => {
    const controller = new AbortController();
    request<{ setup_required: boolean }>("/api/v1/setup/status", undefined, { signal: controller.signal })
      .then(status => {
        if (typeof status?.setup_required !== "boolean") throw new Error("Invalid setup status");
        if (!controller.signal.aborted) setSetupRequired(status.setup_required);
      })
      .catch(() => { if (!controller.signal.aborted) setSetupStatusError(true); });
    return () => controller.abort();
  }, [setupCheck]);

  useEffect(() => {
    if (!token) return;
    const controller = new AbortController();
    const options = { signal: controller.signal };
    Promise.all([
      request<{ user: User; can_manage_account_invites?: boolean }>("/api/v1/me", token, options),
      request<{ items: Repository[] }>("/api/v1/repos", token, options),
      request<{ items: PersonalToken[] }>("/api/v1/tokens", token, options),
    ]).then(([account, repoList, tokens]) => {
      if (controller.signal.aborted || session.current?.token !== token) return;
      setUser(account.user);
      setCanManageInvites(account.can_manage_account_invites === true);
      setRepositories(repoList.items);
      setPersonalTokens(tokens.items);
      setWorkspaceReady(true);
    }).catch(() => {
      if (controller.signal.aborted || session.current?.token !== token) return;
      clearSession();
      setError("Workspace gagal dimuat. Silakan masuk kembali.");
    });
    return () => controller.abort();
  }, [token, clearSession]);

  async function submitAccount(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    if (setupRequired === null) return;
    await submitAccountRequest(
      { setupRequired, username, password, bootstrapSecret }, request,
      { setBusy, setError, setNotice, setSetupRequired, setPassword, setBootstrapSecret, setUser, setToken },
    );
  }

  async function refreshRepositories(currentToken: string) {
    const active = session.current;
    if (!active || active.token !== currentToken) return;
    const updated = await request<{ items: Repository[] }>("/api/v1/repos", currentToken, { signal: active.controller.signal });
    if (session.current === active) setRepositories(updated.items);
  }

  async function handleRepositoryRenamed(oldRepo: Repository, newName: string) {
    const active = session.current;
    if (!active || active.token !== token) return;
    const oldFullName = `${oldRepo.owner}/${oldRepo.name}`;
    const newFullName = `${oldRepo.owner}/${newName}`;
    setSelectedRepository(current => (current?.owner === oldRepo.owner && current?.name === oldRepo.name ? { ...current, name: newName } : current));
    setPatRepository(current => (current === oldFullName ? newFullName : current));
    setError("");
    setNotice(`Repo ${oldFullName} diubah menjadi ${newFullName}. Di terminal lokal, jalankan: flow remote set ${newFullName}`);
    try {
      const [repoList, tokenList] = await Promise.all([
        request<{ items: Repository[] }>("/api/v1/repos", token, { signal: active.controller.signal }),
        request<{ items: PersonalToken[] }>("/api/v1/tokens", token, { signal: active.controller.signal }),
      ]);
      if (session.current !== active) return;
      setRepositories(repoList.items);
      setPersonalTokens(tokenList.items);
    } catch {
      if (session.current === active) setError("Nama repo berubah, tetapi daftar repo atau token gagal dimuat ulang.");
    }
  }

  async function handleRepositoryDeleted(deleted: Repository) {
    const active = session.current;
    if (!active || active.token !== token) return;
    const deletedFullName = `${deleted.owner}/${deleted.name}`;
    setSelectedRepository(current => (current?.owner === deleted.owner && current?.name === deleted.name ? null : current));
    setPatRepository(current => (current === deletedFullName ? "" : current));
    setError("");
    setNotice(`Repo ${deletedFullName} telah dihapus permanen.`);
    try {
      const [repoList, tokenList] = await Promise.all([
        request<{ items: Repository[] }>("/api/v1/repos", token, { signal: active.controller.signal }),
        request<{ items: PersonalToken[] }>("/api/v1/tokens", token, { signal: active.controller.signal }),
      ]);
      if (session.current !== active) return;
      setRepositories(repoList.items);
      setPersonalTokens(tokenList.items);
    } catch {
      if (session.current === active) setError("Repo terhapus, tetapi daftar repo atau token gagal dimuat ulang.");
    }
  }

  async function createRepository(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const active = session.current;
    if (!active || active.token !== token || busy) return;
    setBusy(true);
    setError("");
    try {
      await request("/api/v1/repos", token, {
        method: "POST",
        body: JSON.stringify({ name: repoName }), signal: active.controller.signal,
      });
      await refreshRepositories(token);
      if (session.current !== active) return;
      setRepoName("");
      setShowRepositoryForm(false);
      setNotice("Repo dibuat dan siap di-clone dari CLI.");
    } catch (cause) {
      if (session.current === active) setError(cause instanceof Error ? cause.message : "Repo tidak dapat dibuat.");
    } finally {
      if (session.current === active) setBusy(false);
    }
  }

  async function logout() {
    clearSession();
    try {
      await request("/api/v1/session", token, { method: "DELETE" });
    } catch {
      if (!session.current) setError("Keluar dari browser, tetapi pencabutan sesi di server belum terkonfirmasi.");
    }
  }

  async function createPersonalToken(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const active = session.current;
    if (!active || active.token !== token || busy || newPat) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const result = await request<{ token: PersonalToken; token_value: string }>("/api/v1/tokens", token, {
        method: "POST",
        signal: active.controller.signal,
        body: JSON.stringify({
          name: patName,
          scopes: [patCanWrite ? patScope : "repo:read"],
          repositories: [patRepository],
          expires_in_days: Number(patLifetime),
        }),
      });
      if (session.current !== active) return;
      setPersonalTokens(current => [result.token, ...current]);
      setNewPat({ tokenId: result.token.token_id, value: result.token_value });
      setPatName("");
      setShowPatForm(false);
      setNotice("Token CLI dibuat. Salin sekarang, secret ini hanya tersedia sekali.");
    } catch (cause) {
      if (session.current === active) setError(cause instanceof Error ? cause.message : "Token CLI tidak dapat dibuat.");
    } finally {
      if (session.current === active) setBusy(false);
    }
  }

  async function revokePersonalToken(tokenId: string) {
    const active = session.current;
    if (!active || active.token !== token || busy) return;
    setBusy(true);
    setError("");
    try {
      await request(`/api/v1/tokens/${encodeURIComponent(tokenId)}`, token, { method: "DELETE", signal: active.controller.signal });
      if (session.current !== active) return;
      setPersonalTokens(current => current.filter(item => item.token_id !== tokenId));
      setNewPat(current => current?.tokenId === tokenId ? null : current);
      setNotice("Token dicabut.");
    } catch (cause) {
      if (session.current === active) setError(cause instanceof Error ? cause.message : "Token tidak dapat dicabut.");
    } finally {
      if (session.current === active) setBusy(false);
    }
  }

  async function copyNewPat() {
    const active = session.current;
    const issued = newPat;
    if (!active || active.token !== token || !issued || busy) return;
    setBusy(true);
    setError("");
    try {
      await navigator.clipboard.writeText(issued.value);
      if (session.current !== active) return;
      restorePatFocus.current = true;
      setNewPat(current => current === issued ? null : current);
      setNotice("Secret disalin. Simpan di password manager atau secret lokal CLI.");
    } catch {
      if (session.current === active) setError("Clipboard tidak tersedia. Pilih secret yang ditampilkan dan salin secara manual.");
    } finally {
      if (session.current === active) setBusy(false);
    }
  }

  function navigate(view: WorkspaceView) {
    setWorkspaceView(view);
    setSelectedRepository(null);
  }

  if (user && !workspaceReady) return <main className="app-shell is-auth">
    <section className="account-stage">
      <div className="account-card"><p role="status">Memuat workspace…</p><button type="button" className="text-button" onClick={logout}>Keluar</button></div>
    </section>
  </main>;

  return (
    <main className={`app-shell${user ? " is-workspace" : " is-auth"}${selectedRepository ? " has-open-repository" : user && !showLibrary ? " is-wide-canvas" : ""}`}>
      <a className="skip-link" href="#workspace-content">Lewati ke konten</a>

      {!user ? <section className="account-stage" id="workspace-content" tabIndex={-1}>
        {setupRequired === null ? setupStatusError ? <section className="account-card" aria-labelledby="connection-title">
          <h1 id="connection-title">FlowState belum bisa dihubungi</h1>
          <p className="account-description" role="alert">Status instalasi gagal diperiksa. Periksa koneksi, lalu coba lagi.</p>
          <button ref={retryButton} type="button" className="primary-button" onClick={() => { retryingSetup.current = true; setSetupStatusError(false); setSetupCheck(check => check + 1); }}>Coba lagi</button>
        </section> : <p className="account-loading" role="status">Memeriksa status instalasi…</p> : <>
          <MotionSection className="account-card" aria-labelledby="account-title">
            <AuthEmblem><FlowStateMark /></AuthEmblem>
            {setupRequired && <p className="account-context">Khusus operator</p>}
            <h1 id="account-title" ref={authTitle} tabIndex={-1}>{setupRequired ? "Setup instalasi FlowState" : showInviteRegistration ? "Daftar akun" : "Masuk ke FlowState"}</h1>
            {!setupRequired && showInviteRegistration ? <InviteRegistration
              onBack={() => setShowInviteRegistration(false)}
              onCreated={createdUsername => {
                setUsername(createdUsername);
                setShowInviteRegistration(false);
                setNotice("Akun dibuat. Masuk dengan kata sandi yang baru.");
              }}
            /> : <>
            <p className="account-description">{setupRequired ? "Buat akun pemilik pertama dengan secret dari konfigurasi server. Ini bukan pendaftaran publik." : "Masuk untuk membuka workspace dan repo yang dibagikan kepadamu."}</p>
            <form onSubmit={submitAccount} className="form" aria-busy={busy}>
              <label htmlFor="username">Username</label>
              <input id="username" value={username} onChange={event => setUsername(event.target.value.toLowerCase())} autoComplete="username" minLength={1} maxLength={63} pattern={"[a-z0-9][a-z0-9_\\-]*"} required placeholder="nama-kamu" />
              <label htmlFor="password">Kata sandi</label>
              <input id="password" type="password" value={password} onChange={event => setPassword(event.target.value)} autoComplete={setupRequired ? "new-password" : "current-password"} minLength={setupRequired ? 12 : 1} maxLength={256} required placeholder={setupRequired ? "Minimal 12 karakter" : "Kata sandi akun"} />
              {setupRequired && <><label htmlFor="bootstrap-secret">Secret bootstrap operator</label><input id="bootstrap-secret" type="password" value={bootstrapSecret} onChange={event => setBootstrapSecret(event.target.value)} autoComplete="off" spellCheck={false} autoCapitalize="none" minLength={64} maxLength={64} pattern="[0-9a-f]{64}" required aria-describedby="bootstrap-help" /><p id="bootstrap-help" className="fine-print">Gunakan secret dari operator server, bukan kata sandi akun. Secret hanya dikirim saat setup.</p></>}
              {error && <p className="message error" role="alert">{error}</p>}
              {notice && <p className="message success" role="status">{notice}</p>}
              <MotionButton className="primary-button" type="submit" aria-label={setupRequired ? "Buat akun pemilik" : "Masuk ke FlowState"} disabled={busy}>{busy ? "Memproses…" : setupRequired ? "Buat akun pemilik" : "Masuk"}<Icon name="arrowRight" /></MotionButton>
            </form>
            <p className="account-footnote"><Icon name="shield" />{setupRequired ? "Pendaftaran akun dibuka setelah setup selesai." : "Sesi hanya disimpan di halaman ini."}</p>
            {!setupRequired && <button type="button" className="text-button" disabled={busy} onClick={() => {
              setError(""); setNotice(""); setPassword(""); setShowInviteRegistration(true);
            }}>Daftar akun baru</button>}
            </>}
            <p className="account-docs-link"><a href="/docs">Baca dokumentasi</a></p>
          </MotionSection>
        </>}
      </section> : <div className="workspace-layout">
        <aside className="navigation-rail" aria-label="Navigasi utama">
          <button type="button" className="rail-brand" title="FlowState · Beranda" aria-label="FlowState beranda" onClick={() => navigate("repositories")}><FlowStateMark /></button>
          <nav aria-label="Workspace">
            <button className={`rail-link${workspaceView === "repositories" ? " active" : ""}`} title="Repositori" aria-label="Repositori" aria-current={workspaceView === "repositories" ? "page" : undefined} onClick={() => navigate("repositories")}><Icon name="repository" /><span className="rail-label">Repo</span>{workspaceView === "repositories" && <MotionSelection />}</button>
            <button className={`rail-link${workspaceView === "invitations" ? " active" : ""}`} title="Undangan repo" aria-label="Undangan repo" aria-current={workspaceView === "invitations" ? "page" : undefined} onClick={() => navigate("invitations")}><Icon name="inbox" /><span className="rail-label">Inbox</span>{workspaceView === "invitations" && <MotionSelection />}</button>
            <button className={`rail-link${workspaceView === "access" ? " active" : ""}`} title="Akses token CLI" aria-label="Akses token CLI" aria-current={workspaceView === "access" ? "page" : undefined} onClick={() => navigate("access")}><Icon name="key" /><span className="rail-label">Akses</span>{workspaceView === "access" && <MotionSelection />}</button>
            <button className={`rail-link${workspaceView === "downloads" ? " active" : ""}`} title="Unduhan & Onboarding" aria-label="Unduhan & Onboarding" aria-current={workspaceView === "downloads" ? "page" : undefined} onClick={() => navigate("downloads")}><Icon name="download" /><span className="rail-label">Unduh</span>{workspaceView === "downloads" && <MotionSelection />}</button>
            {canManageInvites && <button className={`rail-link${workspaceView === "administration" ? " active" : ""}`} title="Administrasi" aria-label="Administrasi" aria-current={workspaceView === "administration" ? "page" : undefined} onClick={() => navigate("administration")}><Icon name="shield" /><span className="rail-label">Admin</span>{workspaceView === "administration" && <MotionSelection />}</button>}
            <button className={`rail-link${workspaceView === "docs" ? " active" : ""}`} title="Dokumentasi" aria-label="Dokumentasi" aria-current={workspaceView === "docs" ? "page" : undefined} onClick={() => navigate("docs")}><Icon name="book" /><span className="rail-label">Docs</span>{workspaceView === "docs" && <MotionSelection />}</button>
          </nav>
          <div className="rail-footer"><button type="button" className="rail-link" onClick={logout} title="Keluar" aria-label="Keluar"><Icon name="logout" /><span className="rail-label">Keluar</span></button><span className="avatar" title={user.username} aria-label={`Akun: ${user.username}`}>{user.username.slice(0, 1).toUpperCase()}</span></div>
        </aside>
        {showLibrary && <aside className="library-sidebar" aria-label="Daftar repositori">
          <div className="library-title"><Icon name="repository" /><strong>Repositori</strong><span>{repositories.length}</span></div>
          <label className="repository-search"><Icon name="search" /><span className="sr-only">Cari repositori</span><input value={repositoryFilter} onChange={event => setRepositoryFilter(event.target.value)} placeholder="Cari repositori…" type="search" /></label>
          <div className="library-heading"><span>Semua repositori</span><code>{filteredRepositories.length}</code></div>
          <nav aria-label="Repositori">{filteredRepositories.map(repo => <button className={`library-repository${selectedRepository?.owner === repo.owner && selectedRepository.name === repo.name ? " active" : ""}`} key={`${repo.owner}/${repo.name}`} onClick={() => { setWorkspaceView("repositories"); setSelectedRepository(repo); }} aria-label={`Buka repo ${repo.owner}/${repo.name}`} aria-current={selectedRepository?.owner === repo.owner && selectedRepository.name === repo.name ? "page" : undefined}><Icon name="folder" /><span className="library-repository-info"><strong>{repo.name}</strong><span>{repo.owner} · {repoRole(repo, user.username)}</span></span><Icon name="chevronRight" /></button>)}</nav>
          {filteredRepositories.length === 0 && <p className="library-empty">{repositories.length === 0 ? "Belum ada repositori." : "Tidak ada hasil."}</p>}
          <div className="library-foot"><span className="avatar" aria-hidden="true">{user.username.slice(0, 1).toUpperCase()}</span><span><strong>{user.username}</strong><small>Workspace pribadi</small></span><Icon name="shield" /></div>
        </aside>}
        <div className="work-area" id="workspace-content" ref={workAreaRef} tabIndex={-1}>
          <header className="workspace-toolbar"><div className="workspace-location"><Icon name={selectedRepository ? "repository" : workspaceView === "access" ? "key" : workspaceView === "downloads" ? "download" : workspaceView === "docs" ? "book" : workspaceView === "invitations" ? "inbox" : workspaceView === "administration" ? "shield" : "grid"} /><span>{selectedRepository ? `${selectedRepository.owner} / ${selectedRepository.name}` : viewLabel[workspaceView]}</span></div><span className="toolbar-brand">flowstate</span><span className="self-hosted"><Icon name="shield" /> Self-hosted</span></header>
          <div className="workspace-content">
          {error && <p className="message error" role="alert">{error}</p>}
          {notice && <p className="message success" role="status">{notice}</p>}
          {selectedRepository ? <RepoBrowser key={`${selectedRepository.owner}/${selectedRepository.name}`} repository={selectedRepository} token={token} canManage={selectedRepository.owner === user.username} onBack={() => setSelectedRepository(null)} onDeleted={handleRepositoryDeleted} onRenamed={handleRepositoryRenamed} /> : workspaceView === "repositories" ? <RepositoryOverview repositories={repositories} username={user.username} tokenCount={personalTokens.length} filter={repositoryFilter} onFilterChange={setRepositoryFilter} layout={repositoryLayout} onLayoutChange={setRepositoryLayout} onOpen={setSelectedRepository} onCreate={() => setShowRepositoryForm(value => !value)} onAccess={() => navigate("access")} onDocs={() => navigate("docs")} creating={showRepositoryForm} busy={busy} createButtonRef={repoToggleRef}>
            {showRepositoryForm && <MotionForm className="repo-composer" id="repo-composer" onSubmit={createRepository}><div><label htmlFor="repo-name">Nama repo baru</label><p>Repo baru hanya dapat diakses olehmu sampai kamu mengundang kolaborator.</p></div><div className="inline-form"><input id="repo-name" value={repoName} onChange={event => setRepoName(event.target.value.toLowerCase())} pattern={"[a-z0-9][a-z0-9_\\-]*"} maxLength={63} required placeholder="nama-repo" autoFocus /><MotionButton className="dark-button" disabled={busy}>Buat repo<Icon name="plus" /></MotionButton></div></MotionForm>}
          </RepositoryOverview> : workspaceView === "docs" ? <DocsContent headingId="workspace-docs-title" /> : workspaceView === "downloads" ? <DownloadsHub token={token} /> : workspaceView === "invitations" ? <MotionSection className="workspace-settings" aria-labelledby="inbox-title">
            <div className="page-heading"><div><h1 id="inbox-title">Undangan repo</h1><p>Undangan dari pemilik repo yang bisa kamu terima.</p></div></div>
            <RepoInvitationInbox token={token} onAccepted={() => refreshRepositories(token)} />
          </MotionSection> : showAdministration ? null : <MotionSection className="access-home" aria-labelledby="cli-title">
            <div className="page-heading"><div><h1 id="cli-title">Token CLI</h1><p>Akses yang kamu pilih. Untuk perangkat yang kamu percaya.</p></div></div>
            <div className="access-layout"><div className="access-explainer"><Icon name="terminal" /><h2>Dari terminal ke workspace-mu.</h2><p>Satu token berlaku untuk repo dan izin yang dipilih. Read bisa clone dan pull; Write juga bisa push bila akun masih punya izin tulis.</p><ol><li>Buat token untuk perangkatmu.</li><li>Simpan sebagai <code>FORGE_TOKEN</code>.</li><li>Clone repo lewat CLI FlowState.</li></ol><p className="fine-print">Secret hanya ditampilkan saat dibuat. Simpan di password manager atau secret lokal, bukan di dalam repo.</p></div>
              <section className="access-controls token-inventory" aria-labelledby="tokens-title">
                <div className="repo-section-heading"><h2 id="tokens-title">Token aktif <span>{personalTokens.length}</span></h2>
                  <button ref={patTriggerRef} type="button" className={showPatForm ? "text-button" : "primary-button compact"} aria-expanded={showPatForm} disabled={busy || !!newPat || repositories.length === 0} onClick={() => { setError(""); setShowPatForm(open => !open); }}>{showPatForm ? "Batal" : "Buat token"}</button>
                </div>
                {showPatForm && <form className="form repo-action-form" onSubmit={createPersonalToken} aria-busy={busy}>
                <label htmlFor="pat-name">Nama perangkat</label><input id="pat-name" value={patName} onChange={event => setPatName(event.target.value)} maxLength={64} required placeholder="Laptop utama" autoFocus />
                <label htmlFor="pat-repo">Repo yang diizinkan</label><span className="select-control"><select id="pat-repo" value={patRepository} onChange={event => { setPatRepository(event.target.value); setPatScope("repo:read"); }} required><option value="">Pilih repo</option>{repositories.map(repo => <option key={`${repo.owner}/${repo.name}`} value={`${repo.owner}/${repo.name}`}>{repo.owner}/{repo.name}</option>)}</select></span>
                <label htmlFor="pat-scope">Izin token</label><span className="select-control"><select id="pat-scope" value={patCanWrite ? patScope : "repo:read"} onChange={event => setPatScope(event.target.value)}><option value="repo:read">Read</option>{patCanWrite && <option value="repo:write">Write</option>}</select></span>
                <label htmlFor="pat-expiry">Masa berlaku</label><span className="select-control"><select id="pat-expiry" value={patLifetime} onChange={event => setPatLifetime(event.target.value)}><option value="7">7 hari</option><option value="30">30 hari</option><option value="90">90 hari</option></select></span>
                <MotionButton className="primary-button" disabled={busy || repositories.length === 0}>Buat token CLI<Icon name="plus" /></MotionButton>
              </form>}
              {repositories.length === 0 && <p className="fine-print">Buat repo atau terima undangan repo untuk menerbitkan token CLI.</p>}
              {newPat && <div className="new-token" aria-label="Secret token baru"><strong>Salin secret ini sekarang</strong><p>Setelah disembunyikan, kode ini tidak dapat dilihat lagi.</p><textarea ref={patSecretRef} className="secret-text" aria-label="Secret token CLI baru" value={newPat.value} readOnly rows={2} spellCheck={false} /><div className="collaborator-actions"><button type="button" disabled={busy} onClick={copyNewPat}>Salin lalu sembunyikan</button><button type="button" disabled={busy} onClick={() => { restorePatFocus.current = true; setNewPat(null); setError(""); setNotice(""); }}>Sembunyikan</button></div></div>}
              {personalTokens.length === 0 ? <p className="token-empty">Belum ada token CLI.</p> : <ul className="invite-list">{personalTokens.map(item => <li className="token-row" key={item.token_id}><div><strong>{item.name}</strong><p>{item.repositories.join(", ")} · {item.scopes.includes("repo:write") ? "Write" : "Read"} · kedaluwarsa {new Date(item.expires_at).toLocaleDateString("id-ID")}</p></div><button type="button" className="revoke-button" disabled={busy} aria-label={`Cabut token ${item.name}`} onClick={() => { if (window.confirm(`Cabut token ${item.name}? Perangkat dengan token ini kehilangan akses CLI.`)) void revokePersonalToken(item.token_id); }}>Cabut</button></li>)}</ul>}
              </section>
            </div>
          </MotionSection>}
          {canManageInvites && <section hidden={!showAdministration} className="workspace-settings" aria-labelledby="admin-title">
            <div className="page-heading"><div><h1 id="admin-title">Administrasi</h1><p>Kelola akses akun ke instalasi FlowState. Izin repo dikelola terpisah oleh pemilik repo.</p></div></div>
            <AccountInvites token={token} active={showAdministration} />
          </section>}
          </div>
        </div>
      </div>}
    </main>
  );
}
