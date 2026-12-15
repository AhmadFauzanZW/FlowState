import { useState, type FormEvent } from "react";
import { ApiRequestError, request } from "../app/request";

export default function InviteRegistration({ onBack, onCreated }: { onBack: () => void; onCreated: (username: string) => void }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function redeem(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const invited = code.trim() !== "";
      await request(invited ? "/api/v1/account-invites/redeem" : "/api/v1/register", undefined, {
        method: "POST", body: JSON.stringify(invited ? { username, password, invite_code: code.trim() } : { username, password }),
      });
      onCreated(username);
    } catch (cause) {
      if (cause instanceof ApiRequestError && cause.status === 409) {
        setError("Username sudah dipakai atau sedang dipesan undangan. Pilih username lain.");
      } else if (cause instanceof ApiRequestError && cause.status === 403) {
        setError("Pendaftaran belum tersedia atau kode undangan tidak cocok. Jika akun sudah dibuat, coba masuk.");
      } else if (cause instanceof ApiRequestError && cause.status === 400) {
        setError("Periksa kembali username (huruf kecil, angka, - atau _) dan kata sandi (minimal 12 karakter).");
      } else if (cause instanceof ApiRequestError && cause.status === 429) {
        setError("Server sedang sibuk. Coba lagi sebentar lagi.");
      } else {
        setError("Hasil pendaftaran belum pasti. Coba masuk sebelum mendaftar ulang.");
      }
    } finally {
      setPassword("");
      setCode("");
      setBusy(false);
    }
  }

  return <>
    <p className="account-description" id="invite-help">Buat akun baru. Akun baru belum punya akses ke repo orang lain sampai diundang sebagai kolaborator. Punya kode undangan? Isi juga kolomnya.</p>
    <form className="form" onSubmit={redeem} aria-describedby="invite-help" aria-busy={busy}>
      <label htmlFor="invite-username">Username</label>
      <input id="invite-username" autoComplete="username" autoCapitalize="none" spellCheck={false} required maxLength={63} pattern={"[a-z0-9][a-z0-9_\\-]*"} value={username} onChange={e => setUsername(e.target.value)} disabled={busy} />
      <label htmlFor="invite-code">Kode undangan (opsional)</label>
      <input id="invite-code" type="password" autoComplete="off" maxLength={84} value={code} onChange={e => setCode(e.target.value)} disabled={busy} />
      <label htmlFor="invite-password">Kata sandi baru</label>
      <input id="invite-password" type="password" autoComplete="new-password" required minLength={12} maxLength={256} value={password} onChange={e => setPassword(e.target.value)} disabled={busy} />
      {error && <p className="message error" role="alert">{error}</p>}
      <button className="primary-button" disabled={busy}>{busy ? "Memproses…" : "Buat akun"}</button>
      <button className="text-button" type="button" disabled={busy} onClick={onBack}>Kembali ke login</button>
    </form>
  </>;
}
