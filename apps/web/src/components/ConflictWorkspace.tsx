"use client";

import { useEffect, useMemo, useState } from "react";
import { ApiRequestError, request } from "../app/request";
import Icon from "./Icon";

type Meta = { present: boolean; blob: string | null; size: number | null; binary: boolean | null };
type DiffOp = { op: "eq" | "del" | "add"; old_line: number | null; new_line: number | null; text: string };
type PathCandidate = {
  ref: string;
  pr: number | null;
  title: string | null;
  creator: string | null;
  status: "same" | "added" | "modified" | "deleted";
  present: boolean;
  blob: string | null;
  size: number | null;
  binary: boolean;
  diff: DiffOp[];
  diff_truncated: boolean;
};
type Union = { available: boolean; reason?: string | null; present?: boolean; size?: number; preview?: string; preview_truncated?: boolean };
type Proposal = { id: string; path: string; proposer: string; rationale: string; updated_at: string; content_preview: string; content_truncated: boolean };
type ChangelogEntry = {
  line: string;
  date: string;
  username: string;
  text: string;
  candidate: string;
  path: string;
  file_line: number;
  cancelled: boolean;
  reason: string | null;
};
type ChangelogError = { candidate: string; path: string; line: number; text: string; message: string };
type PathView = {
  path: string;
  changed_by: string[];
  target: Meta;
  base: Meta | null;
  candidates: PathCandidate[];
  union: Union;
};
type CandidateMeta = { ref: string; head: string; kind: "pr" | "branch"; pr: number | null; title: string | null; creator: string | null; changed_paths: string[] };
type Workspace = {
  repo: string;
  target: string;
  target_head: string;
  common_base: string | null;
  candidates: CandidateMeta[];
  paths: PathView[];
  changelog: { path: string; changed: boolean; target_present: boolean; entries: ChangelogEntry[]; errors: ChangelogError[]; suggested_cancelled: boolean };
  proposals: Proposal[];
  decisions_required: number;
  limits: { max_candidates: number; max_paths: number; diff_budget: number };
};
type Decision = { choice: "target" | "candidate" | "union" | "proposal"; candidate?: string; proposal_id?: string };
type EntryDecision = { cancelled: boolean; reason: string; confirmed: boolean; touched: boolean };

type Props = {
  base: string;
  token: string;
  branches: string[];
  refsStatus: "loading" | "ready" | "error";
  refreshBranches: () => void;
  isOwner: boolean;
  onResolved: () => void;
};

function errorMessage(error: unknown) {
  if (error instanceof ApiRequestError) {
    switch (error.code) {
      case "stale_workspace": return "Target atau kandidat berubah di server. Muat ulang workspace sebelum commit.";
      case "workspace_limit": return "Workspace melebihi batas kandidat, path, atau ukuran diff.";
      case "incomplete_decisions": return "Setiap path yang berbeda perlu diputuskan sebelum commit.";
      case "pr_superseded": return "PR ini sudah digantikan oleh resolusi host.";
      case "busy": return "Server sedang sibuk. Coba lagi sebentar.";
      case "forbidden":
      case "unauthorized": return "Sesi web pemilik repo diperlukan untuk commit resolusi.";
    }
  }
  return error instanceof Error ? error.message : "Permintaan tidak berhasil.";
}

function unionReason(reason?: string | null) {
  switch (reason) {
    case "no_common_base": return "Union butuh satu common base yang sama untuk target dan semua kandidat.";
    case "non_text": return "Union hanya untuk file teks.";
    case "text_too_large": return "File terlalu besar untuk union.";
    case "overlapping_changes": return "Perubahan dua kandidat atau lebih bertumpang tindih di region yang sama.";
    default: return "Keep-all union tidak tersedia untuk path ini.";
  }
}

function sizeLabel(size: number | null) {
  if (size === null) return "";
  return `${new Intl.NumberFormat("id-ID").format(size)} byte`;
}

function DiffView({ ops, truncated, binary }: { ops: DiffOp[]; truncated: boolean; binary: boolean }) {
  if (binary) return <p className="fine-print">File biner: hanya metadata ukuran dan hash yang ditampilkan.</p>;
  if (!ops.length) return <p className="fine-print">Tidak ada perubahan baris teks.</p>;
  return <>
    <div className="conflict-diff" tabIndex={0} aria-label="Diff baris terhadap target">
      {ops.map((op, index) => <div key={index} className={`conflict-diff-line ${op.op}`}>
        <span aria-hidden="true">{op.op === "add" ? "+" : op.op === "del" ? "−" : " "}</span>
        <span className="conflict-diff-lines">{op.new_line ?? op.old_line ?? ""}</span>
        <code>{op.text || "\u00a0"}</code>
      </div>)}
    </div>
    {truncated && <p className="fine-print">Diff dipotong oleh batas ukuran; buka konten lengkap untuk melihat seluruh file.</p>}
  </>;
}

function FullBlob({ base, token, reference, path, label }: { base: string; token: string; reference: string; path: string; label: string }) {
  const [open, setOpen] = useState(false);
  const [data, setData] = useState<{ preview: { kind: "text"; content: string } | { kind: "unavailable"; reason: string }; size: number } | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    setError("");
    const query = new URLSearchParams({ ref: reference, path });
    request<{ preview: { kind: "text"; content: string } | { kind: "unavailable"; reason: string }; size: number }>(`${base}/blob?${query}`, token, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setData(value); })
      .catch(cause => { if (!controller.signal.aborted) setError(errorMessage(cause)); });
    return () => controller.abort();
  }, [open, base, token, reference, path]);
  return <div className="conflict-full">
    <button type="button" className="text-button" aria-expanded={open} disabled={!base} onClick={() => setOpen(value => !value)}>{open ? "Sembunyikan konten lengkap" : "Konten lengkap"}</button>
    {open && <div className="conflict-full-body">
      {error && <p className="message error" role="alert">{error}</p>}
      {!error && !data && <p className="fine-print" role="status">Memuat konten…</p>}
      {data && (data.preview.kind === "text"
        ? <pre className="docs-code conflict-full-text" tabIndex={0} aria-label={label}>{data.preview.content}</pre>
        : <p className="fine-print">{data.preview.reason === "binary" ? "File biner tidak dapat ditampilkan sebagai teks." : "File terlalu besar untuk pratinjau teks."}</p>)}
      {data && <p className="fine-print">{sizeLabel(data.size)}</p>}
    </div>}
  </div>;
}

function ProposalText({ base, token, proposal }: { base: string; token: string; proposal: Proposal }) {
  const [open, setOpen] = useState(false);
  const [content, setContent] = useState("");
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    setError("");
    request<{ content: string }>(`${base}/conflicts/proposals/${proposal.id}`, token, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setContent(value.content); })
      .catch(cause => { if (!controller.signal.aborted) setError(errorMessage(cause)); });
    return () => controller.abort();
  }, [open, base, token, proposal.id]);
  return <>
    <pre className="conflict-proposal-text" tabIndex={0} aria-label={`Pratinjau proposal AI untuk ${proposal.path}`}>{proposal.content_preview}</pre>
    {proposal.content_truncated && <p className="fine-print">Pratinjau proposal dipotong.</p>}
    <button type="button" className="text-button" aria-expanded={open} disabled={!proposal.content_truncated} onClick={() => setOpen(value => !value)}>{open ? "Sembunyikan konten penuh" : "Konten penuh proposal"}</button>
    {open && <div className="conflict-full-body">
      {error && <p className="message error" role="alert">{error}</p>}
      {!error && !content && <p className="fine-print" role="status">Memuat proposal…</p>}
      {content && <pre className="docs-code conflict-full-text" tabIndex={0} aria-label="Konten penuh proposal AI">{content}</pre>}
    </div>}
  </>;
}

function suggestedForEntry(entry: ChangelogEntry, workspace: Workspace, decisions: Record<string, Decision>) {
  const candidate = workspace.candidates.find(item => item.ref === entry.candidate);
  if (!candidate) return false;
  return candidate.changed_paths.some(path => {
    const decision = decisions[path];
    if (!decision) return false;
    if (decision.choice === "union") return false;
    return !(decision.choice === "candidate" && decision.candidate === entry.candidate);
  });
}

export default function ConflictWorkspace({ base, token, branches, refsStatus, refreshBranches, isOwner, onResolved }: Props) {
  const [target, setTarget] = useState("");
  const [extras, setExtras] = useState<string[]>([]);
  const [workspace, setWorkspace] = useState<Workspace | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const [revision, setRevision] = useState(0);
  const [decisions, setDecisions] = useState<Record<string, Decision>>({});
  const [entryDecisions, setEntryDecisions] = useState<Record<string, EntryDecision>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [confirmOpen, setConfirmOpen] = useState(false);

  useEffect(() => {
    if (!target && branches.length) setTarget(branches.includes("main") ? "main" : branches[0]);
    if (target && branches.length && !branches.includes(target)) {
      setTarget(branches.includes("main") ? "main" : branches[0]);
      setExtras([]);
    }
  }, [branches, target]);

  useEffect(() => {
    setExtras(current => current.filter(branch => branches.includes(branch)));
  }, [branches]);

  const extrasKey = useMemo(() => [...extras].sort().join("\u0000"), [extras]);

  useEffect(() => {
    if (!target || refsStatus !== "ready") return;
    const controller = new AbortController();
    setLoading(true);
    setLoadError("");
    setError("");
    setNotice("");
    setConfirmOpen(false);
    const query = new URLSearchParams({ target });
    if (extrasKey) for (const branch of extrasKey.split("\u0000")) query.append("branch", branch);
    request<Workspace>(`${base}/conflicts?${query}`, token, { signal: controller.signal })
      .then(value => {
        if (controller.signal.aborted) return;
        setWorkspace(value);
        setDecisions({});
        const initial: Record<string, EntryDecision> = {};
        for (const entry of value.changelog.entries) {
          initial[entry.line] = entry.cancelled
            ? { cancelled: false, reason: "", confirmed: true, touched: true }
            : { cancelled: false, reason: "", confirmed: false, touched: false };
        }
        setEntryDecisions(initial);
      })
      .catch(cause => {
        if (controller.signal.aborted) return;
        setWorkspace(null);
        setLoadError(errorMessage(cause));
      })
      .finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [base, token, target, extrasKey, revision, refsStatus]);

  useEffect(() => {
    if (!workspace) return;
    setEntryDecisions(current => {
      let changed = false;
      const next = { ...current };
      for (const entry of workspace.changelog.entries) {
        if (entry.cancelled) continue;
        const state = next[entry.line];
        if (!state || state.touched) continue;
        const suggestion = suggestedForEntry(entry, workspace, decisions);
        if (state.cancelled !== suggestion) {
          next[entry.line] = { ...state, cancelled: suggestion, confirmed: false };
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [workspace, decisions]);

  async function commit() {
    if (!workspace || !isOwner || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const body = {
        target: workspace.target,
        target_head: workspace.target_head,
        branches: extrasKey ? extrasKey.split("\u0000") : [],
        candidates: workspace.candidates.map(item => ({ ref: item.ref, head: item.head })),
        decisions: workspace.paths.map(path => {
          const decision = decisions[path.path];
          return {
            path: path.path,
            choice: decision.choice,
            ...(decision.choice === "candidate" ? { candidate: decision.candidate } : {}),
            ...(decision.choice === "proposal" ? { proposal_id: decision.proposal_id } : {}),
          };
        }),
        changelog: workspace.changelog.entries.map(entry => {
          const state = entryDecisions[entry.line];
          return { entry: entry.line, cancelled: state?.cancelled === true, reason: state?.cancelled ? state.reason.trim() : null };
        }),
      };
      const result = await request<{ head: string; superseded_prs: number[] }>(`${base}/conflicts/resolve`, token, {
        method: "POST",
        body: JSON.stringify(body),
      });
      setConfirmOpen(false);
      setDecisions({});
      setEntryDecisions({});
      setNotice(`Resolusi tersimpan sebagai commit ${result.head.slice(0, 12)}${result.superseded_prs.length ? `. PR superseded: ${result.superseded_prs.map(number => `#${number}`).join(", ")}` : ""}.`);
      onResolved();
      refreshBranches();
      setRevision(value => value + 1);
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  if (refsStatus === "loading") return <section className="conflict-workspace collaborator-panel" aria-label="Conflict workspace"><p role="status">Memuat branch…</p></section>;
  if (refsStatus === "error") return <section className="conflict-workspace collaborator-panel" aria-label="Conflict workspace">
    <h2>Conflict workspace</h2>
    <p className="message error" role="alert">Daftar branch tidak dapat dimuat.</p>
    <button type="button" className="text-button" onClick={refreshBranches}>Muat ulang branch</button>
  </section>;

  const autoRefs = new Set(workspace?.candidates.filter(item => item.kind === "pr").map(item => item.ref) ?? []);
  const extraOptions = branches.filter(branch => branch !== target && !autoRefs.has(branch));
  const paths = workspace?.paths ?? [];
  const entries = workspace?.changelog.entries ?? [];
  const changedEntries = workspace?.changelog.changed === true;
  const changelogErrors = workspace?.changelog.errors ?? [];
  const pathsComplete = paths.every(path => Boolean(decisions[path.path]));
  const entriesComplete = entries.every(entry => {
    const state = entryDecisions[entry.line];
    if (!state?.confirmed) return false;
    return !state.cancelled || entry.cancelled || state.reason.trim().length > 0;
  });
  const changelogComplete = !changedEntries || (changelogCompleteOk(entriesComplete, changelogErrors.length));
  const hasWork = paths.length > 0 || changedEntries;
  const complete = Boolean(workspace) && !loading && hasWork && pathsComplete && changelogComplete;
  const cancelledCount = entries.filter(entry => entryDecisions[entry.line]?.cancelled && !entry.cancelled).length;
  const supersededPrs = workspace?.candidates.filter(item => item.pr !== null) ?? [];

  function choose(path: string, decision: Decision) {
    if (!isOwner) return;
    setConfirmOpen(false);
    setError("");
    setDecisions(current => ({ ...current, [path]: decision }));
  }

  function markEntry(entry: ChangelogEntry, cancelled: boolean) {
    if (!isOwner) return;
    setConfirmOpen(false);
    setError("");
    setEntryDecisions(current => {
      const state = current[entry.line] ?? { cancelled: false, reason: "", confirmed: false, touched: false };
      return { ...current, [entry.line]: { ...state, cancelled, confirmed: true, touched: true, reason: cancelled ? state.reason : "" } };
    });
  }

  function setReason(entry: ChangelogEntry, reason: string) {
    if (!isOwner) return;
    setConfirmOpen(false);
    setEntryDecisions(current => ({
      ...current,
      [entry.line]: { ...(current[entry.line] ?? { cancelled: true, reason: "", confirmed: true, touched: true }), cancelled: true, confirmed: true, touched: true, reason },
    }));
  }

  function toggleExtra(branch: string) {
    if (!isOwner) return;
    setError("");
    setExtras(current => current.includes(branch) ? current.filter(item => item !== branch) : [...current, branch]);
  }

  return <section className="collaborator-panel conflict-workspace" aria-labelledby="conflict-title" aria-busy={busy || loading}>
    <div className="repo-section-heading">
      <h2 id="conflict-title">Conflict workspace</h2>
      <div className="collaborator-actions">
        <button type="button" className="text-button" disabled={busy || loading || refsStatus !== "ready" || !target} onClick={() => { setRevision(value => value + 1); refreshBranches(); }}>Muat ulang</button>
      </div>
    </div>
    <p className="fine-print">Bandingkan kandidat per path terhadap target. Semua anggota repo dapat melihat; hanya pemilik repo yang dapat memilih path, menentukan changelog, dan commit resolusi.</p>

    <div className="conflict-toolbar">
      <div className="repo-field form">
        <label htmlFor="conflict-target">Target branch</label>
        <span className="select-control"><select id="conflict-target" value={target} disabled={busy || loading} onChange={event => { setTarget(event.target.value); setExtras([]); setWorkspace(null); setDecisions({}); setEntryDecisions({}); }}>
          {branches.map(branch => <option key={branch} value={branch}>{branch}</option>)}
        </select></span>
      </div>
      {isOwner && extraOptions.length > 0 && <fieldset className="conflict-extras">
        <legend>Branch kandidat tambahan</legend>
        <div className="conflict-extra-list">
          {extraOptions.map(branch => <label key={branch} className="conflict-check">
            <input type="checkbox" checked={extras.includes(branch)} disabled={busy || loading} onChange={() => toggleExtra(branch)} />
            <code>{branch}</code>
          </label>)}
        </div>
        <p className="fine-print">PR terbuka yang tidak bisa auto-merge masuk otomatis; branch lain dapat ditambahkan manual oleh host.</p>
      </fieldset>}
    </div>

    {loadError && <p className="message error" role="alert">{loadError} <button type="button" className="text-button" onClick={() => setRevision(value => value + 1)}>Coba lagi</button></p>}
    {error && <p className="message error" role="alert">{error} <button type="button" className="text-button" onClick={() => setRevision(value => value + 1)}>Muat ulang workspace</button></p>}
    {notice && <p className="message success" role="status">{notice}</p>}
    {loading && <p role="status" className="fine-print">Memuat workspace…</p>}
    {!loading && !workspace && !loadError && <p className="fine-print">Pilih target branch untuk memuat workspace.</p>}

    {workspace && <>
      <div className="conflict-summary" role="status">
        <span><strong>{paths.length}</strong> path berbeda</span>
        <span><strong>{workspace.candidates.length}</strong> kandidat</span>
        <span>{workspace.candidates.filter(item => item.pr !== null).length} PR terbuka tidak auto-merge</span>
        {workspace.common_base ? <span>common base <code>{workspace.common_base.slice(0, 12)}</code></span> : <span>tanpa common base tunggal</span>}
        <span>target head <code>{workspace.target_head.slice(0, 12)}</code></span>
      </div>
      {!isOwner && <p className="fine-print">Mode baca: pemilihan path dan commit hanya untuk pemilik repo ({workspace.repo}).</p>}
      {workspace.candidates.length === 0 && paths.length === 0 && <p className="fine-print">Tidak ada kandidat konflik untuk target ini. PR terbuka yang masih bisa auto-merge tidak masuk workspace.</p>}

      {paths.map((path, pathIndex) => {
        const decision = decisions[path.path];
        const proposals = workspace.proposals.filter(proposal => proposal.path === path.path);
        return <article className="conflict-path" key={path.path} aria-labelledby={`conflict-path-${pathIndex}`}>
          <div className="conflict-path-head">
            <h3 id={`conflict-path-${pathIndex}`}><code>{path.path}</code></h3>
            <span className="section-count">diubah oleh {path.changed_by.join(", ") || "tidak ada kandidat"}</span>
          </div>
          <div className="conflict-grid">
            <section className="conflict-column" aria-label={`Target untuk ${path.path}`}>
              <h4>Target <code>{workspace.target}</code></h4>
              {path.target.present
                ? <><p className="fine-print">{sizeLabel(path.target.size)}{path.target.binary ? " · biner" : ""}</p>{path.target.blob && <code className="conflict-hash">{path.target.blob}</code>}<FullBlob base={base} token={token} reference={workspace.target} path={path.path} label={`Isi target untuk ${path.path}`} /></>
                : <p className="fine-print">File tidak ada di target.</p>}
            </section>
            {path.candidates.map(candidate => {
              return <section className="conflict-column" key={candidate.ref} aria-label={`Kandidat ${candidate.ref} untuk ${path.path}`}>
                <h4><code>{candidate.ref}</code>{candidate.pr !== null ? ` · PR #${candidate.pr}` : ""}</h4>
                <p className="fine-print">{[candidate.title, candidate.creator ? `@${candidate.creator}` : null].filter(Boolean).join(" · ") || "Branch tanpa PR"}</p>
                <p className="conflict-status">{candidate.status === "same" ? "Sama dengan target" : candidate.status === "added" ? "Ditambahkan" : candidate.status === "deleted" ? "Dihapus" : "Diubah"}</p>
                {candidate.present
                  ? <><p className="fine-print">{sizeLabel(candidate.size)}{candidate.binary ? " · biner" : ""}</p>{candidate.blob && <code className="conflict-hash">{candidate.blob}</code>}<FullBlob base={base} token={token} reference={candidate.ref} path={path.path} label={`Isi ${candidate.ref} untuk ${path.path}`} /></>
                  : <p className="fine-print">File tidak ada di kandidat ini.</p>}
                {candidate.status !== "same" && <DiffView ops={candidate.diff} truncated={candidate.diff_truncated} binary={candidate.binary} />}
              </section>;
            })}
            {proposals.map(proposal => <section className="conflict-column conflict-proposal" key={proposal.id} aria-label={`Proposal AI ${proposal.id} untuk ${path.path}`}>
              <h4>AI proposal · @{proposal.proposer}</h4>
              <p className="fine-print">Draf tidak tepercaya · {new Date(proposal.updated_at).toLocaleString("id-ID")}</p>
              {proposal.rationale && <p className="conflict-rationale">{proposal.rationale}</p>}
              <ProposalText base={base} token={token} proposal={proposal} />
            </section>)}
          </div>

          {path.union.available && <details className="review-commits conflict-union-preview">
            <summary>Pratinjau keep-all union{path.union.present === false ? " (file dihapus)" : ""}</summary>
            {path.union.present === false ? <p className="fine-print">Union menghapus file ini.</p> : <>
              <pre className="conflict-proposal-text" tabIndex={0} aria-label={`Pratinjau union untuk ${path.path}`}>{path.union.preview ?? ""}</pre>
              {path.union.preview_truncated && <p className="fine-print">Pratinjau union dipotong.</p>}
            </>}
          </details>}

          <div className="conflict-decisions" role="group" aria-label={`Keputusan untuk ${path.path}`}>
            <span className="conflict-decisions-label">Pilihan host:</span>
            <label className="conflict-choice"><input type="radio" name={`conflict-decision-${pathIndex}`} checked={decision?.choice === "target"} disabled={!isOwner || busy} onChange={() => choose(path.path, { choice: "target" })} /> Target</label>
            {path.candidates.map(candidate => <label className="conflict-choice" key={candidate.ref}>
              <input type="radio" name={`conflict-decision-${pathIndex}`} checked={decision?.choice === "candidate" && decision.candidate === candidate.ref} disabled={!isOwner || busy} onChange={() => choose(path.path, { choice: "candidate", candidate: candidate.ref })} />
              {candidate.ref}{candidate.pr !== null ? ` (#${candidate.pr})` : ""}
            </label>)}
            <label className="conflict-choice" title={path.union.available ? undefined : unionReason(path.union.reason)}>
              <input type="radio" name={`conflict-decision-${pathIndex}`} checked={decision?.choice === "union"} disabled={!isOwner || busy || !path.union.available} onChange={() => choose(path.path, { choice: "union" })} /> Keep-all union
            </label>
            {!path.union.available && <span className="fine-print">{unionReason(path.union.reason)}</span>}
            {proposals.map(proposal => <label className="conflict-choice" key={proposal.id}>
              <input type="radio" name={`conflict-decision-${pathIndex}`} checked={decision?.choice === "proposal" && decision.proposal_id === proposal.id} disabled={!isOwner || busy} onChange={() => choose(path.path, { choice: "proposal", proposal_id: proposal.id })} /> AI proposal @{proposal.proposer}
            </label>)}
            {!decision && <span className="conflict-pending">Belum diputuskan</span>}
          </div>
        </article>;
      })}

      <section className="conflict-changelog" aria-labelledby="conflict-changelog-title">
        <div className="repo-section-heading">
          <h3 id="conflict-changelog-title">CHANGELOG.md</h3>
          <span className="section-count">{changedEntries ? `${entries.length} entri ditambahkan` : "tidak ada perubahan entri"}</span>
        </div>
        {changelogErrors.length > 0 && <div className="message error" role="alert">
          <strong>Entri changelog tidak valid — resolusi diblokir.</strong>
          <ul className="conflict-error-list">{changelogErrors.map((item, index) => <li key={index}>
            {item.candidate && <><code>{item.candidate}</code> di <code>{item.path}</code>{item.line > 0 ? ` baris ${item.line}` : ""}: </>}{item.message}{item.text && <code className="conflict-error-text">{item.text}</code>}
          </li>)}</ul>
        </div>}
        {!changedEntries && <p className="fine-print">Kandidat tidak menambahkan entri changelog dibanding target.</p>}
        {changedEntries && entries.length === 0 && <p className="fine-print">Tidak ada baris entri changelog baru untuk dikonfirmasi; perubahan lain (mis. penghapusan baris) tetap dibawa oleh aturan changelog.</p>}
        {entries.length > 0 && <ul className="conflict-entry-list">
          {entries.map((entry, index) => {
            const state = entryDecisions[entry.line] ?? { cancelled: false, reason: "", confirmed: false, touched: false };
            const suggestion = !entry.cancelled && !state.touched && suggestedForEntry(entry, workspace, decisions);
            return <li key={index} className="conflict-entry">
              <div className="conflict-entry-line">
                <code>{entry.line}</code>
                <p className="fine-print">{entry.candidate} · <code>{entry.path}</code>{entry.file_line > 0 ? ` baris ${entry.file_line}` : ""} · @{entry.username}</p>
              </div>
              {entry.cancelled
                ? <p className="conflict-entry-existing">Sudah dibatalkan di kandidat{entry.reason ? `: ${entry.reason}` : ""}. Baris dipertahankan dengan status DIBATALKAN.</p>
                : <>
                  {suggestion && <p className="conflict-suggestion">Disarankan dibatalkan: kandidat kehilangan path konflik yang diubahnya.</p>}
                  <div className="conflict-entry-actions" role="group" aria-label={`Status entri changelog ${index + 1}`}>
                    <button type="button" className={`text-button${state.confirmed && !state.cancelled ? " active" : ""}`} aria-pressed={state.confirmed && !state.cancelled} disabled={!isOwner || busy} onClick={() => markEntry(entry, false)}>Pertahankan</button>
                    <button type="button" className={`text-button danger-nav${state.confirmed && state.cancelled ? " active" : ""}`} aria-pressed={state.confirmed && state.cancelled} disabled={!isOwner || busy} onClick={() => markEntry(entry, true)}>Batalkan</button>
                    {!state.confirmed && <span className="conflict-pending">Belum dikonfirmasi</span>}
                    {state.confirmed && state.cancelled && <span className="fine-print">Entri ditulis ulang dengan sufiks <code>— DIBATALKAN: alasan</code>.</span>}
                  </div>
                  {state.cancelled && <label className="conflict-reason">
                    Alasan pembatalan
                    <input value={state.reason} maxLength={500} disabled={!isOwner || busy} placeholder="Contoh: versi ini digantikan oleh keputusan host" onChange={event => setReason(entry, event.target.value)} />
                  </label>}
                </>}
            </li>;
          })}
        </ul>}
      </section>

      <div className="conflict-footer">
        <div className="conflict-completeness" role="status">
          <strong>{paths.filter(path => decisions[path.path]).length}/{paths.length}</strong> path diputuskan
          {changedEntries && <> · <strong>{entries.filter(entry => entryDecisions[entry.line]?.confirmed).length}/{entries.length}</strong> entri changelog dikonfirmasi</>}
          {complete && <span> · siap di-commit</span>}
        </div>
        {!isOwner ? <p className="fine-print">Commit resolusi dilakukan pemilik repo.</p> : <>
          <button type="button" className="primary-button compact" disabled={busy || loading || !complete || confirmOpen} onClick={() => { setError(""); setConfirmOpen(true); }}>Commit resolusi…</button>
        </>}
      </div>

      {confirmOpen && <section className="conflict-confirm" aria-labelledby="conflict-confirm-title">
        <h3 id="conflict-confirm-title">Konfirmasi resolusi</h3>
        <p>Commit resolusi akan ditulis ke <code>{workspace.target}</code> di atas <code>{workspace.target_head.slice(0, 12)}</code> sebagai commit single-parent atas nama host (<code>{workspace.repo}</code>).</p>
        <dl className="branch-rule-summary">
          <div><dt>Path diputuskan</dt><dd>{paths.length}</dd></div>
          <div><dt>PR superseded</dt><dd>{supersededPrs.length ? supersededPrs.map(item => `#${item.pr}`).join(", ") : "tidak ada"}</dd></div>
          <div><dt>Entri dibatalkan</dt><dd>{cancelledCount}</dd></div>
          <div><dt>Branch kandidat</dt><dd>{workspace.candidates.map(item => item.ref).join(", ")}</dd></div>
        </dl>
        <p className="fine-print">Source branch semua kandidat tidak diubah. PR kandidat ditandai superseded dan tidak dapat di-merge lagi. Tindakan ini tidak dapat di-undo tanpa commit baru.</p>
        <div className="collaborator-actions">
          <button type="button" className="text-button" disabled={busy} onClick={() => setConfirmOpen(false)}>Batal</button>
          <button type="button" className="primary-button compact" disabled={busy || !complete} onClick={() => void commit()}>{busy ? "Menyimpan…" : "Ya, commit resolusi"}</button>
        </div>
      </section>}
    </>}
  </section>;
}

function changelogCompleteOk(entriesComplete: boolean, errorCount: number) {
  return entriesComplete && errorCount === 0;
}
