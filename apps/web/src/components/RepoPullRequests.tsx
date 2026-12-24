import { useEffect, useRef, useState, type FormEvent } from "react";
import { ApiRequestError, request } from "../app/request";

type BranchList = { branches: string[]; refsStatus: "loading" | "ready" | "error"; refreshBranches: () => void };
type Props = BranchList & { base: string; token: string; isOwner: boolean; canWrite: boolean; onMerged: () => void };
type RuleInput = { minimum_approvals: number; reviewers: string[]; mergers: string[] };
type Rule = RuleInput & { revision: string };
type Review = { source_head: string; target_head: string | null; rule_revision: string; minimum_approvals: number; approval_count: number; legacy: boolean; can_approve: boolean; can_merge: boolean };
type Pr = { number: number; title: string; source: string; target: string; status: "open" | "merged" | "superseded"; changed_paths?: string[]; review?: Review };
function statusLabel(status: Pr["status"]) {
  return status === "open" ? "Terbuka" : status === "merged" ? "Digabung" : "Superseded";
}
function message(error: unknown) {
  if (error instanceof ApiRequestError) {
    switch (error.code) {
      case "stale_review": return "Commit atau aturan branch berubah. Muat versi terbaru sebelum melanjutkan.";
      case "review_required": return "Approval untuk versi ini belum cukup. Muat ulang detail untuk melihat jumlah terbaru.";
      case "merge_conflict": return "Merge diblokir karena ada konflik. Buka tab Konflik untuk resolusi oleh pemilik repo.";
      case "ambiguous_merge_base": return "Merge diblokir karena server tidak menemukan satu dasar merge yang pasti. Buka tab Konflik.";
      case "pr_superseded": return "PR ini sudah digantikan oleh resolusi host dan tidak dapat di-merge.";
      case "premerged_source": return "Branch terlindungi tidak menerima riwayat merge lokal yang belum ada di branch tujuan.";
      case "protected_branch": return "Aksi ini ditolak oleh aturan branch. Periksa apakah akunmu ditunjuk sebagai reviewer atau merger.";
    }
  }
  return error instanceof Error ? error.message : "Permintaan tidak berhasil.";
}
const usernames = (value: string) => value.split(/[\s,]+/).filter(Boolean);

function BranchRule({ base, token, branch }: { base: string; token: string; branch: string }) {
  const url = `${base}/branch-rule?branch=${encodeURIComponent(branch)}`;
  const [rule, setRule] = useState<Rule | null | undefined>(undefined);
  const [reviewers, setReviewers] = useState("");
  const [mergers, setMergers] = useState("");
  const [minimum, setMinimum] = useState("1");
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    request<{ rule: Rule | null }>(url, token, { signal: controller.signal }).then(({ rule }) => {
      if (controller.signal.aborted) return;
      setRule(rule);
      setEditing(false);
    }).catch(cause => { if (!controller.signal.aborted) setError(message(cause)); });
    return () => controller.abort();
  }, [url, token, reload]);

  async function save(value: RuleInput | null) {
    if (busy || rule === undefined) return;
    setBusy(true); setError(""); setNotice("");
    try {
      const result = await request<{ rule: Rule | null }>(url, token, { method: "PUT", body: JSON.stringify({ rule: value, expected_revision: rule?.revision ?? null }) });
      setRule(result.rule);
      setEditing(false);
      setNotice(value ? "Proteksi tersimpan. Approval lama perlu diperbarui." : "Proteksi dinonaktifkan. Push langsung kembali diizinkan untuk akun berizin.");
    } catch (cause) { setError(message(cause)); }
    finally { setBusy(false); }
  }

  return <section className="collaborator-panel" aria-label={`Proteksi branch ${branch}`} aria-busy={busy}>
    <div className="repo-section-heading"><h3>Aturan untuk <code>{branch}</code></h3>
      {rule !== undefined && <button type="button" className={editing ? "text-button" : "primary-button compact"} aria-expanded={editing} disabled={busy} onClick={() => {
        setError(""); setNotice("");
        if (!editing) {
          setMinimum(String(rule?.minimum_approvals ?? 1));
          setReviewers(rule?.reviewers.join(", ") ?? "");
          setMergers(rule?.mergers.join(", ") ?? "");
        }
        setEditing(!editing);
      }}>{editing ? "Batal" : rule ? "Edit aturan" : "Atur proteksi"}</button>}
    </div>
    <p className="fine-print">{rule === undefined ? (error ? "Aturan belum dimuat." : "Memuat aturan…") : rule ? "Terlindungi: wajib lewat PR yang disetujui." : "Belum terlindungi: pengguna Write bisa push langsung."}</p>
    {!editing && rule && <dl className="branch-rule-summary">
      <div><dt>Approval minimum</dt><dd>{rule.minimum_approvals}</dd></div>
      <div><dt>Reviewer</dt><dd>{rule.reviewers.join(", ")}</dd></div>
      <div><dt>Merger</dt><dd>{rule.mergers.join(", ")}</dd></div>
    </dl>}
    {editing && <form className="form repo-action-form" onSubmit={event => { event.preventDefault(); void save({ minimum_approvals: Number(minimum), reviewers: usernames(reviewers), mergers: usernames(mergers) }); }}>
      <label htmlFor="rule-minimum">Approval minimum</label>
      <input id="rule-minimum" type="number" min={1} max={10} required value={minimum} onChange={e => setMinimum(e.target.value)} disabled={busy} autoFocus />
      <label htmlFor="rule-reviewers">Reviewer (username, pisahkan dengan koma)</label>
      <input id="rule-reviewers" value={reviewers} onChange={e => setReviewers(e.target.value)} required maxLength={1300} disabled={busy || rule === undefined} />
      <label htmlFor="rule-mergers">Pihak yang boleh merge (username)</label>
      <input id="rule-mergers" value={mergers} onChange={e => setMergers(e.target.value)} required maxLength={1300} disabled={busy || rule === undefined} />
      <button className="primary-button compact" disabled={busy || rule === undefined}>Simpan proteksi</button>
    </form>}
    {!editing && rule && <button type="button" className="revoke-button" disabled={busy} onClick={() => {
      if (window.confirm(`Nonaktifkan proteksi ${branch}? Push langsung akan diizinkan kembali.`)) void save(null);
    }}>Nonaktifkan proteksi</button>}
    {notice && <p role="status" className="message success">{notice}</p>}
    {error && <p role="alert" className="message error">{error} <button type="button" className="text-button" onClick={() => { setError(""); setRule(undefined); setReload(x => x + 1); }}>Muat aturan terbaru</button></p>}
  </section>;
}

type FilePreview = { kind: "text"; content: string } | { kind: "absent" } | { kind: "unavailable"; reason: string };

function SnapshotFiles({ url, token, review, paths }: { url: string; token: string; review: Review; paths: string[] }) {
  const [path, setPath] = useState("");
  const [data, setData] = useState<{ before: FilePreview; after: FilePreview } | null>(null);
  const [error, setError] = useState("");
  const { source_head, target_head, rule_revision } = review;
  useEffect(() => {
    if (!path) return;
    const controller = new AbortController();
    const query = new URLSearchParams({ path, source_head, rule_revision });
    if (target_head !== null) query.set("target_head", target_head);
    request<{ before: FilePreview; after: FilePreview }>(`${url}/review-file?${query}`, token, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setData(value); })
      .catch(cause => { if (!controller.signal.aborted) setError(message(cause)); });
    return () => controller.abort();
  }, [url, token, path, source_head, target_head, rule_revision]);
  if (!paths.length) return <p className="fine-print">Tidak ada perubahan path pada kedua snapshot.</p>;
  const preview = (value: FilePreview, label: string) => value.kind === "text"
    ? <pre className="docs-code" tabIndex={0} aria-label={label}>{value.content}</pre>
    : <p className="fine-print">{value.kind === "absent" ? "File tidak ada." : value.reason === "binary" ? "File biner tidak bisa dipratinjau." : "File terlalu besar untuk pratinjau."}</p>;
  return <div>
    <div className="form repo-field">
      <label htmlFor="review-file">Bandingkan file pada dua commit yang ditampilkan</label>
      <span className="select-control"><select id="review-file" value={path} onChange={e => { setPath(e.target.value); setData(null); setError(""); }}>
        <option value="">Pilih file</option>{paths.map(file => <option key={file} value={file}>{JSON.stringify(file).replaceAll(" ", "\\u0020")}</option>)}
      </select></span>
    </div>
    {error && <p role="alert" className="message error">{error}</p>}
    {path && !error && !data && <p role="status">Memuat isi snapshot…</p>}
    {data && <><h4>Target</h4>{preview(data.before,"Isi di commit target")}<h4>Source</h4>{preview(data.after,"Isi di commit source")}</>}
  </div>;
}

export function RepoBranchSettings({ base, token, branches, refsStatus, refreshBranches }: BranchList & Pick<Props, "base" | "token">) {
  const [branch, setBranch] = useState("");
  return <section className="collaborator-panel" aria-labelledby="repo-branches-title">
    <div className="repo-section-heading"><h2 id="repo-branches-title">Branches</h2>
      <button type="button" className="text-button" disabled={refsStatus === "loading"} onClick={refreshBranches}>Muat ulang branch</button>
    </div>
    <p className="fine-print">Atur persetujuan dan izin merge untuk masing-masing branch.</p>
    {refsStatus === "loading" && <p className="fine-print" role="status">Memuat branch…</p>}
    {refsStatus === "error" && <p className="message error" role="alert">Daftar branch tidak dapat dimuat. Coba muat ulang.</p>}
    <div className="form repo-field">
      <label htmlFor="pr-rule-branch">Branch</label>
      <span className="select-control"><select id="pr-rule-branch" value={branch} disabled={refsStatus !== "ready"} onChange={e => setBranch(e.target.value)}>
        <option value="">Pilih branch</option>{branches.map(name => <option key={name} value={name}>{name}</option>)}
      </select></span>
    </div>
    {branch && <BranchRule key={branch} base={base} token={token} branch={branch} />}
  </section>;
}

export default function RepoPullRequests({ base, token, branches, refsStatus, refreshBranches, isOwner, canWrite, onMerged }: Props) {
  const [items, setItems] = useState<Pr[] | null>(null);
  const [selected, setSelected] = useState<Pr | null>(null);
  const [source, setSource] = useState("");
  const [target, setTarget] = useState(branches.includes("main") ? "main" : branches[0] ?? "");
  const [creating, setCreating] = useState(false);
  const [title, setTitle] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const detailTitle = useRef<HTMLHeadingElement>(null);
  const listTitle = useRef<HTMLHeadingElement>(null);
  const shouldFocusList = useRef(false);
  const selectedNumber = selected?.number;
  const url = `${base}/prs`;
  useEffect(() => {
    if (selectedNumber !== undefined) detailTitle.current?.focus();
    else if (!creating && shouldFocusList.current) {
      listTitle.current?.focus();
      shouldFocusList.current = false;
    }
  }, [selectedNumber, creating]);
  useEffect(() => {
    const controller = new AbortController();
    request<{ items: Pr[] }>(url, token, { signal: controller.signal }).then(({ items }) => {
      if (!controller.signal.aborted) setItems(items);
    }).catch(cause => { if (!controller.signal.aborted) setError(message(cause)); });
    return () => controller.abort();
  }, [url, token, revision]);

  async function detail(number: number) { setSelected(await request<Pr>(`${url}/${number}`, token)); }
  function returnToList() {
    shouldFocusList.current = true;
    setSelected(null); setCreating(false); setError(""); setNotice("");
  }
  async function perform(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true); setError(""); setNotice("");
    try { await action(); }
    catch (cause) { setError(message(cause)); }
    finally { setBusy(false); }
  }
  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    void perform(async () => {
      const made = await request<Pr>(url, token, { method: "POST", body: JSON.stringify({ source, target, title }) });
      setTitle(""); setCreating(false); setRevision(x => x + 1); setNotice(`PR #${made.number} dibuat.`);
      await detail(made.number);
    });
  }
  function decide(pr: Pr, merge: boolean) {
    const review = pr.review;
    if (merge && !window.confirm(`Merge PR #${pr.number} ke ${pr.target}?`)) return;
    void perform(async () => {
      await request(`${url}/${pr.number}/${merge ? "merge" : "approval"}`, token, {
        method: merge ? "POST" : "PUT",
        body: review ? JSON.stringify({ source_head: review.source_head, target_head: review.target_head, rule_revision: review.rule_revision }) : undefined,
      });
      setNotice(merge ? `PR #${pr.number} digabung.` : "Approval dicatat untuk versi yang ditampilkan.");
      if (merge) { onMerged(); setRevision(x => x + 1); }
      await detail(pr.number);
    });
  }
  const review = selected?.review;
  return <section className="collaborator-panel repo-pr-panel" aria-labelledby="repo-pr-title" aria-busy={busy}>
    <div className="repo-section-heading">
      <h2 id="repo-pr-title" ref={selected ? detailTitle : listTitle} tabIndex={-1}>{selected ? `#${selected.number} ${selected.title}` : creating ? "Pull request baru" : "Pull requests"}</h2>
      {selected || creating ? <button type="button" className="text-button" disabled={busy} onClick={returnToList}>{creating ? "Batal" : "Kembali ke daftar PR"}</button> : <div className="collaborator-actions">
        <button type="button" className="text-button" disabled={busy || (!items && !error) || refsStatus === "loading"} onClick={() => { setError(""); setItems(null); setRevision(x => x + 1); refreshBranches(); }}>Muat ulang</button>
        {canWrite && refsStatus === "ready" && branches.length > 1 && <button type="button" className="primary-button compact" disabled={busy} onClick={() => { setError(""); setNotice(""); setCreating(true); }}>PR baru</button>}
      </div>}
    </div>
    {!selected && !creating && <>
      {refsStatus === "error" && <p className="message error" role="alert">Daftar branch tidak dapat dimuat. Coba muat ulang.</p>}
      {canWrite && refsStatus === "ready" && branches.length <= 1 && <p className="fine-print">Push branch lain, lalu pilih Muat ulang untuk membuka PR.</p>}
    </>}
    {canWrite && branches.length > 1 && creating && <form className="form repo-action-form" onSubmit={create}>
      <label htmlFor="pr-title">Judul PR</label><input id="pr-title" value={title} onChange={e => setTitle(e.target.value)} maxLength={256} required autoFocus />
      <label htmlFor="pr-source">Branch sumber</label><span className="select-control"><select id="pr-source" value={source} onChange={e => setSource(e.target.value)} required><option value="">Pilih sumber</option>{branches.map(branch => <option key={branch} value={branch}>{branch}</option>)}</select></span>
      <label htmlFor="pr-target">Branch tujuan</label><span className="select-control"><select id="pr-target" value={target} onChange={e => setTarget(e.target.value)} required>{branches.map(branch => <option key={branch} value={branch}>{branch}</option>)}</select></span>
      <button className="primary-button compact" disabled={busy || !source || source === target}>Buat PR</button>
    </form>}
    {error && <p role="alert" className="message error">{error}</p>}
    {notice && <p role="status" className="message success">{notice}</p>}
    {!creating && !selected && (items === null ? (!error && <p role="status">Memuat PR…</p>) : items.length === 0 ? <p className="fine-print">Belum ada PR.</p> : <ul className="invite-list">{items.map(pr => <li className="token-row" key={pr.number}>
      <div><strong>#{pr.number} {pr.title}</strong><p>{pr.source} → {pr.target} · {statusLabel(pr.status)}</p></div>
      <button type="button" className="text-button" disabled={busy} onClick={() => perform(() => detail(pr.number))}>Lihat #{pr.number}</button>
    </li>)}</ul>)}
    {selected && <div className="pr-review-content">
      <div className="repo-section-heading"><p><code>{selected.source}</code> → <code>{selected.target}</code></p>
        <button type="button" className="text-button" disabled={busy} onClick={() => perform(() => detail(selected.number))}>Muat versi terbaru</button>
      </div>
      {selected.status === "merged" ? <p>Sudah digabung.</p> : selected.status === "superseded" ? <p>PR ini digantikan oleh komit resolusi host (superseded) dan tidak dapat di-merge lagi.</p> : <>
        {review && <><p><strong>{review.approval_count}/{review.minimum_approvals} approval</strong></p>
          <details className="review-commits"><summary>Commit yang diperiksa</summary><dl className="branch-rule-summary">
            <div><dt>Source</dt><dd><code>{review.source_head}</code></dd></div>
            <div><dt>Target</dt><dd><code>{review.target_head ?? "belum ada commit"}</code></dd></div>
          </dl></details>
        </>}
        {review?.legacy && <p>PR ini dibuat sebelum proteksi tersedia. Buat PR baru untuk meminta review.</p>}
        {!review && !isOwner && <p className="fine-print">Hanya pemilik repo yang bisa merge ke branch tanpa proteksi.</p>}
        {review && !review.legacy && (!review.can_merge || review.approval_count < review.minimum_approvals) && <p className="fine-print">
          {!review.can_merge ? "Hanya pengguna yang ditunjuk di aturan branch yang boleh merge." : `Merge menunggu ${review.minimum_approvals - review.approval_count} approval lagi.`}
        </p>}
        {review ? <>
          <p className="fine-print">Periksa perubahan sebelum menyetujui. Pratinjau terikat ke kedua commit di atas, bukan ke HEAD branch terbaru.</p>
          <SnapshotFiles key={`${selected.number}:${review.source_head}:${review.target_head}:${review.rule_revision}`} url={`${url}/${selected.number}`} token={token} review={review} paths={selected.changed_paths ?? []} />
        </> : !!selected.changed_paths?.length && <ul>{selected.changed_paths.slice(0, 50).map(path => <li key={path}><code>{path}</code></li>)}</ul>}
        {review?.can_approve && <button type="button" className="text-button" disabled={busy} onClick={() => decide(selected, false)}>Setujui versi ini</button>}{" "}
        {((!review && isOwner) || (review?.can_merge && review.approval_count >= review.minimum_approvals)) && <button type="button" className="primary-button compact" disabled={busy} onClick={() => decide(selected, true)}>Merge PR</button>}
      </>}
    </div>}
  </section>;
}
