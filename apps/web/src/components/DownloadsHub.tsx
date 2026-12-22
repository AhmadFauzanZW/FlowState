"use client";

import { useEffect, useState } from "react";
import Icon from "./Icon";
import { MotionSection } from "./MotionEffects";
import { request } from "../app/request";

type ReleaseAsset = {
  name: string;
  os: "windows" | "linux" | "macos";
  arch: "x86_64" | "aarch64";
  component: "cli" | "desktop";
  size: number;
  sha256: string;
};

type ReleaseManifest = {
  version: string;
  published_at: string;
  assets: ReleaseAsset[];
};

type ReleasesResponse = {
  configured: boolean;
  latest: ReleaseManifest | null;
};

const PLATFORM_LABEL: Record<string, string> = {
  "windows/x86_64": "Windows (x86_64)",
  "linux/x86_64": "Linux (x86_64)",
  "macos/aarch64": "macOS (Apple Silicon)",
};

async function sha256Hex(buffer: ArrayBuffer): Promise<string> {
  const digest = await window.crypto.subtle.digest("SHA-256", buffer);
  return Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join("");
}

function safeOrigin(): string {
  if (typeof window === "undefined") return "https://flowstate.example.com";
  const raw = window.location.origin;
  return /^https?:\/\/[a-zA-Z0-9.\-:\[\]]+$/.test(raw) ? raw : "https://flowstate.example.com";
}

function formatBytes(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export default function DownloadsHub({ token }: { token: string }) {
  const [data, setData] = useState<ReleasesResponse | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [downloading, setDownloading] = useState("");
  const [copied, setCopied] = useState("");

  useEffect(() => {
    const controller = new AbortController();
    request<ReleasesResponse>("/api/v1/releases", token, { signal: controller.signal })
      .then(payload => {
        if (!controller.signal.aborted) setData(payload);
      })
      .catch(cause => {
        if (!controller.signal.aborted) {
          setError(cause instanceof Error ? cause.message : "Daftar rilis gagal dimuat.");
        }
      });
    return () => controller.abort();
  }, [token]);

  async function downloadProtected(url: string, filename: string, expectedSha?: string) {
    if (downloading) return;
    setDownloading(filename);
    setError("");
    setNotice("");
    try {
      const response = await fetch(url, {
        headers: { authorization: `Bearer ${token}` },
        cache: "no-store",
      });
      if (!response.ok) {
        const body = await response.json().catch(() => ({})) as { error?: { message?: string } };
        throw new Error(body?.error?.message ?? `Unduhan gagal (${response.status}).`);
      }
      const serverSha = response.headers.get("x-flowstate-sha256");
      if (expectedSha) {
        if (!serverSha || serverSha !== expectedSha) {
          throw new Error("Checksum server hilang atau tidak cocok dengan manifest. Unduhan dibatalkan.");
        }
      }
      const blob = await response.blob();
      if (expectedSha) {
        if (!window.crypto?.subtle) {
          throw new Error("Verifikasi SHA-256 di browser membutuhkan konteks aman (HTTPS). Unduhan dibatalkan.");
        }
        const computed = await sha256Hex(await blob.arrayBuffer());
        if (computed !== expectedSha) {
          throw new Error("Verifikasi SHA-256 lokal gagal. Berkas tidak disimpan.");
        }
      }
      const objectUrl = URL.createObjectURL(blob);
      const link = document.createElement("a");
      try {
        link.href = objectUrl;
        link.download = filename;
        document.body.appendChild(link);
        link.click();
      } finally {
        link.remove();
        setTimeout(() => URL.revokeObjectURL(objectUrl), 1000);
      }
      setNotice(expectedSha ? `${filename} selesai diunduh dan SHA-256 terverifikasi.` : `${filename} selesai diunduh.`);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Berkas gagal diunduh.");
    } finally {
      setDownloading("");
    }
  }

  async function copyText(id: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(id);
      setTimeout(() => setCopied(current => (current === id ? "" : current)), 1800);
    } catch {
      setError("Clipboard tidak tersedia. Salin teks secara manual.");
    }
  }

  const origin = safeOrigin();
  const isHttpLoopback = /^http:\/\/(127\.0\.0\.1|localhost|\[::1\])(:[0-9]{1,5})?$/.test(origin);
  const curlProto = isHttpLoopback ? "=http" : "=https";
  const psOneLiner = `$env:FORGE_SERVER = '${origin}'\n$s = Read-Host 'Session token (dari tab ini)' -AsSecureString\n$env:FORGE_SESSION = [Net.NetworkCredential]::new('', $s).Password\ntry { irm -MaximumRedirection 0 -Headers @{ Authorization = "Bearer $env:FORGE_SESSION" } '${origin}/api/v1/releases/scripts/install.ps1' | iex } finally { Remove-Item Env:FORGE_SESSION -ErrorAction SilentlyContinue }`;
  const shOneLiner = `( trap 'unset FORGE_SESSION' EXIT\n  printf 'Session token: '; read -r -s FORGE_SESSION; echo\n  export FORGE_SERVER='${origin}' FORGE_SESSION\n  printf 'Authorization: Bearer %s\\n' "$FORGE_SESSION" | curl -fsS --max-redirs 0 --proto '${curlProto}' -H @- '${origin}/api/v1/releases/scripts/install.sh' | bash -s -- --gui\n)`;

  const grouped = new Map<string, ReleaseAsset[]>();
  for (const asset of data?.latest?.assets ?? []) {
    const key = `${asset.os}/${asset.arch}`;
    grouped.set(key, [...(grouped.get(key) ?? []), asset]);
  }

  return (
    <MotionSection className="downloads-hub" aria-labelledby="downloads-title">
      <div className="page-heading">
        <div>
          <h1 id="downloads-title">Unduhan &amp; Onboarding</h1>
          <p>Unduh CLI dan FlowState Desktop langsung dari server ini. Hanya akun dengan sesi aktif yang dapat mengunduh biner.</p>
        </div>
        {data?.latest && (
          <span className="workspace-format">
            <Icon name="shield" />
            {data.latest.version} · SHA-256 terverifikasi
          </span>
        )}
      </div>

      {error && <p className="message error" role="alert">{error}</p>}
      {notice && <p className="message success" role="status">{notice}</p>}

      <section className="downloads-section" aria-labelledby="oneliner-title">
        <div className="repo-section-heading">
          <h2 id="oneliner-title">Instalasi satu baris (CLI + GUI opsional)</h2>
          <span className="docs-note">Token sesi diminta secara tersembunyi di RAM dan tidak pernah ditulis ke URL.</span>
        </div>
        <div className="downloads-scripts">
          <div className="quick-setup-card">
            <div className="quick-setup-card-head">
              <h3>Windows (PowerShell)</h3>
              <button type="button" className="text-button" onClick={() => copyText("ps", psOneLiner)}>
                {copied === "ps" ? "Tersalin" : "Salin perintah"}
              </button>
            </div>
            <pre><code>{psOneLiner}</code></pre>
            <div className="downloads-inline-actions">
              <button
                type="button"
                className="text-button"
                disabled={Boolean(downloading)}
                onClick={() => downloadProtected("/api/v1/releases/scripts/install.ps1", "install.ps1")}
              >
                <Icon name="download" /> Unduh install.ps1
              </button>
              <span className="fine-print">Tambahkan <code>-Gui</code> jika menjalankan skrip langsung untuk memasang Desktop GUI otomatis.</span>
            </div>
          </div>

          <div className="quick-setup-card">
            <div className="quick-setup-card-head">
              <h3>Linux &amp; macOS (Bash / Zsh)</h3>
              <button type="button" className="text-button" onClick={() => copyText("sh", shOneLiner)}>
                {copied === "sh" ? "Tersalin" : "Salin perintah"}
              </button>
            </div>
            <pre><code>{shOneLiner}</code></pre>
            <div className="downloads-inline-actions">
              <button
                type="button"
                className="text-button"
                disabled={Boolean(downloading)}
                onClick={() => downloadProtected("/api/v1/releases/scripts/install.sh", "install.sh")}
              >
                <Icon name="download" /> Unduh install.sh
              </button>
              <span className="fine-print">Hapus <code>--gui</code> jika kamu hanya memerlukan CLI <code>flow</code>.</span>
            </div>
          </div>
        </div>
      </section>

      <section className="downloads-section" aria-labelledby="binaries-title">
        <div className="repo-section-heading">
          <h2 id="binaries-title">Unduhan biner manual</h2>
          {data?.latest && (
            <span className="docs-note">
              Dipublikasikan {new Date(data.latest.published_at).toLocaleDateString("id-ID")}
            </span>
          )}
        </div>

        {!data && !error && <p className="token-empty" role="status">Memuat daftar rilis…</p>}

        {data && (!data.configured || !data.latest) && (
          <div className="downloads-empty">
            <Icon name="terminal" />
            <div>
              <h3>Belum ada paket rilis di server ini</h3>
              <p>
                Operator dapat membangun paket lintas platform lewat workflow <code>Release Bundles</code> di GitHub Actions,
                lalu menempatkan isi <code>latest/</code> (beserta <code>manifest.json</code>) ke direktori <code>FORGE_RELEASES_DIR</code>.
              </p>
            </div>
          </div>
        )}

        {data?.latest && (
          <div className="downloads-grid">
            {Array.from(grouped.entries()).map(([platform, assets]) => (
              <article key={platform} className="downloads-card">
                <h3>{PLATFORM_LABEL[platform] ?? platform}</h3>
                <ul>
                  {assets.map(asset => (
                    <li key={asset.name} className="downloads-asset-row">
                      <div>
                        <strong>{asset.component === "desktop" ? "FlowState Desktop (GUI)" : "FlowState CLI (flow)"}</strong>
                        <p><code>{asset.name}</code> · {formatBytes(asset.size)}</p>
                        <p className="downloads-sha">
                          SHA-256: <code>{asset.sha256.slice(0, 16)}…{asset.sha256.slice(-8)}</code>{" "}
                          <button type="button" className="link-inline" onClick={() => copyText(asset.name, asset.sha256)}>
                            {copied === asset.name ? "tersalin" : "salin"}
                          </button>
                        </p>
                      </div>
                      <button
                        type="button"
                        className={asset.component === "desktop" ? "primary-button compact" : "dark-button compact"}
                        disabled={Boolean(downloading)}
                        onClick={() => downloadProtected(`/api/v1/releases/latest/${encodeURIComponent(asset.name)}`, asset.name, asset.sha256)}
                      >
                        <Icon name="download" />
                        {downloading === asset.name ? "Mengunduh…" : "Unduh"}
                      </button>
                    </li>
                  ))}
                </ul>
              </article>
            ))}
          </div>
        )}
      </section>

      <section className="downloads-section" aria-labelledby="tutorial-title">
        <div className="repo-section-heading">
          <h2 id="tutorial-title">Panduan mulai cepat sampai push pertama</h2>
        </div>
        <ol className="downloads-steps">
          <li><strong>Pasang CLI &amp; GUI</strong> menggunakan perintah satu baris di atas atau unduh biner sesuai OS perangkatmu.</li>
          <li><strong>Buat Token CLI</strong> di menu <em>Akses</em> (ikon kunci di bilah kiri). Pilih scope <code>Write</code> untuk repo yang ingin kamu ubah.</li>
          <li><strong>Siapkan folder proyek lokal</strong> lalu hubungkan ke repo server: <code>flow init</code>, <code>flow ignore init --detect</code>, dan <code>flow connect</code>.</li>
          <li><strong>Buat commit dan kirim ke server</strong>: <code>flow add .</code>, <code>flow commit -m &quot;initial commit&quot;</code>, lalu <code>flow push</code>. Commit beridentitas <code>local</code> akan disesuaikan otomatis saat push diterima.</li>
          <li><strong>Buka di FlowState Desktop</strong> untuk memeriksa diff Unified/Split, staging berbasis pohon folder, riwayat commit, dan Pull Request.</li>
        </ol>
        <p className="fine-print">
          Catatan keamanan Windows: biner saat ini belum ditandatangani dengan sertifikat EV, jadi pastikan selalu mencocokkan SHA-256 sebelum memilih <em>More info &rarr; Run anyway</em> bila SmartScreen muncul.
        </p>
      </section>
    </MotionSection>
  );
}
