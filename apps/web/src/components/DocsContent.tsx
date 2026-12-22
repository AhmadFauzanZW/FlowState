import Icon from "./Icon";

// Static user guide. Keep in sync with crates/cli/src/main.rs, crates/server/src/main.rs and README limits.
const sections = [
  ["docs-pengantar", "Pengantar"],
  ["docs-mulai", "Mulai cepat"],
  ["docs-token", "Token CLI dan sesi"],
  ["docs-cli", "Perintah CLI"],
  ["docs-branch", "Branch dan sinkronisasi"],
  ["docs-ignore", "Flowignore dan hapus riwayat sensitif"],
  ["docs-pemulihan", "Checkout terputus"],
  ["docs-web", "Fitur web"],
  ["docs-batas", "Batas dan akses"],
  ["docs-masalah", "Pemecahan masalah"],
] as const;

const commands: [string, string][] = [
  ["flow init [PATH]", "Membuat workspace lokal baru (membuat folder bila belum ada)."],
  ["flow login", "Meminta token secara tersembunyi, memverifikasinya lewat /api/v1/me, lalu menyimpannya di credential store OS (di luar folder .forge/). Gunakan --server atau FORGE_SERVER untuk memilih server."],
  ["flow logout", "Menghapus token tersimpan untuk server yang dipilih dari credential store OS."],
  ["flow connect [--repo OWNER/NAME]", "Wizard interaktif untuk menginisialisasi (bila perlu), menghubungkan URL server & repo ke .forge/state.json, memverifikasi token yang ada, meminta token secara tersembunyi bila kosong atau 401, dan memberi tahu bila ada commit lokal sebelum remote."],
  ["flow rename NAMA_BARU", "Mengubah nama repo di server (memerlukan session token pemilik, bukan PAT) dan memperbarui remote lokal."],
  ["flow clone OWNER/REPO FOLDER", "Mengambil branch main dari server ke folder baru atau folder yang sudah ada (menolak menimpa file yang berbeda)."],
  ["flow remote [show | add | set] OWNER/REPO", "Melihat atau menghubungkan workspace lokal ke repo server. Hubungkan sebelum commit agar identitas penulis berasal dari server."],
  ["flow status [-u|--untracked] [--tracked-only] [--json]", "Menampilkan branch aktif serta file staged, diubah dan dihapus saja secara default agar cepat saat dipakai berdampingan dengan Git. Gunakan -u untuk menampilkan file untracked."],
  ["flow tracked (alias: flow ls-files)", "Menampilkan daftar seluruh file yang sedang dilacak FlowState (HEAD ditambah perubahan staged)."],
  ["flow add [-f|--force] PATH [PATH ...]", "Menandai file atau folder secara rekursif untuk commit berikutnya. Otomatis melewati .forge, .git dan pola .flowignore; -f memaksa stage file yang diabaikan."],
  ["flow unstage PATH [PATH ...]", "Mengeluarkan file atau folder dari staging tanpa mengubah isi file kerja."],
  ["flow discard PATH [PATH ...]", "Mengembalikan file yang dilacak ke kondisi HEAD dan membersihkannya dari staging (file untracked tidak pernah dihapus)."],
  ["flow ignore [list | add | remove | check | templates | init]", "Mengelola pola .flowignore, melihat daftar template stack (env, os, ide, ai, node, nextjs, flutter, rust, python, go, java, dotnet), atau mengisi otomatis lewat init --detect."],
  ["flow purge PATH", "Khusus pemilik repo: menghapus file/folder sensitif dari seluruh riwayat server & lokal dengan konfirmasi dan password akun, lalu menambahkannya ke .flowignore."],
  ["flow commit -m \"pesan\"", "Membuat commit dari perubahan staged. Pada repo terhubung remote, commit menghubungi server untuk identitas penulis."],
  ["flow log [--json]", "Menampilkan riwayat commit mengikuti parent pertama."],
  ["flow branch", "Menampilkan daftar branch lokal; tanda * menunjukkan branch aktif."],
  ["flow branch NAMA", "Membuat branch lokal baru dari commit saat ini tanpa berpindah."],
  ["flow switch NAMA", "Berpindah ke branch lokal yang sudah ada."],
  ["flow push", "Mengirim branch aktif ke server. Commit yang telanjur dibuat secara lokal sebelum terhubung remote otomatis diberi ulang identitas akun Anda dari server sebelum di-push."],
  ["flow pull", "Mengambil commit baru branch aktif dari server. Hanya berhasil jika lokal tidak punya commit yang belum di-push."],
  ["flow recover", "Melanjutkan checkout yang terputus hingga selesai."],
];

function Command({ children, label }: { children: string; label: string }) {
  return <pre className="docs-code" tabIndex={0} role="region" aria-label={label}><code>{children}</code></pre>;
}

type Props = { headingId?: string };

export default function DocsContent({ headingId = "docs-title" }: Props) {
  return <div className="docs-layout">
    <nav className="docs-toc" aria-label="Daftar isi dokumentasi">
      <p>Daftar isi</p>
      <ol>{sections.map(([id, title]) => <li key={id}><a href={`#${id}`}>{title}</a></li>)}</ol>
    </nav>
    <article className="docs-article" aria-labelledby={headingId}>
      <header className="page-heading docs-heading"><div><h1 id={headingId}>Dokumentasi FlowState</h1><p>Panduan memakai web dan CLI <code>flow</code> untuk repo privat.</p></div></header>

      <section id="docs-pengantar" aria-labelledby="docs-pengantar-title">
        <h2 id="docs-pengantar-title">Pengantar</h2>
        <p>FlowState adalah code forge self-hosted dengan sistem versi khusus bernama <code>forge-v1</code>. Sistem ini <strong>bukan Git</strong>: perintah <code>git clone</code>, <code>git push</code> dan hook Git tidak dapat dipakai.</p>
        <p>Gunakan web untuk membuat repo, mengelola token CLI dan membaca file. Gunakan CLI <code>flow</code> untuk pekerjaan harian: clone, commit, push dan pull.</p>
      </section>

      <section id="docs-mulai" aria-labelledby="docs-mulai-title">
        <h2 id="docs-mulai-title">Mulai cepat</h2>
        <ol className="docs-steps">
          <li><strong>Buat repo.</strong> Buka <em>Repo → Repo baru</em>. Nama memakai huruf kecil, angka, <code>-</code> atau <code>_</code>, diawali huruf/angka, maksimal 63 karakter.</li>
          <li><strong>Buat token CLI.</strong> Buka <em>Akses → Buat token</em>, isi nama perangkat, pilih repo, izin token, dan masa berlaku. Salin secret saat itu juga karena hanya ditampilkan sekali.</li>
          <li><strong>Simpan token atau atur variabel lingkungan.</strong> Cara termudah adalah menjalankan <code>flow connect</code> atau <code>flow login --server https://alamat-flowstate-anda</code> lalu menempelkan token pada input tersembunyi. Token disimpan aman di Windows Credential Manager (DPAPI) atau file JSON <code>0600</code> pada <code>$XDG_CONFIG_HOME/flowstate/credentials.json</code> / <code>~/.config/flowstate/credentials.json</code> (di Linux dan macOS, di luar folder repo). Untuk pemakaian sementara per terminal saja, Anda tetap bisa memakai <code>FORGE_TOKEN</code> (variabel ini diprioritaskan di atas login tersimpan).
            <p className="docs-label">Alternatif sementara: PowerShell (Windows PowerShell 5.1 atau 7)</p>
            <Command label="Contoh PowerShell">{"$env:FORGE_SERVER = \"https://alamat-flowstate-anda\"\n$secret = Read-Host \"Token FlowState\" -AsSecureString\n$env:FORGE_TOKEN = [Net.NetworkCredential]::new(\"\", $secret).Password\nRemove-Variable secret"}</Command>
            <p className="docs-label">Alternatif sementara: Bash</p>
            <Command label="Contoh Bash">{"export FORGE_SERVER=\"https://alamat-flowstate-anda\"\nread -rsp \"Token FlowState: \" FORGE_TOKEN && export FORGE_TOKEN"}</Command>
          </li>
          <li><strong>Clone, atau hubungkan folder yang sudah ada.</strong>
            <Command label="Contoh clone, commit dan push">{"flow clone OWNER/REPO REPO\ncd REPO\nflow add README.md\nflow commit -m \"Tambah README\"\nflow push"}</Command>
            <p className="docs-label">Jika folder sudah ada (misalnya untuk melacak dokumen di samping Git):</p>
            <Command label="Contoh menghubungkan folder yang sudah ada">{"flow connect --repo OWNER/REPO\nflow add AGENTS.md CHANGELOG.md docs/\nflow commit -m \"Inisialisasi dokumentasi\"\nflow push"}</Command>
          </li>
        </ol>
        <p className="docs-note">Di luar komputer lokal, server harus memakai HTTPS. CLI menolak HTTP selain alamat loopback.</p>
      </section>

      <section id="docs-token" aria-labelledby="docs-token-title">
        <h2 id="docs-token-title">Token CLI dan sesi</h2>
        <ul>
          <li>Token CLI hanya berlaku untuk repo dan izin yang dipilih. Read bisa clone dan pull; Write juga bisa push jika akun masih punya akses tulis.</li>
          <li>Masa berlaku yang tersedia di web: 7, 30 atau 90 hari. Token kedaluwarsa harus diganti dengan token baru.</li>
          <li>Simpan token di password manager atau secret lokal. Jangan menaruhnya di repo, file workspace, screenshot atau log.</li>
          <li>Token yang tidak dipakai atau mungkin bocor harus dicabut di halaman <em>Akses</em>.</li>
          <li>Urutan pembacaan token CLI: variabel lingkungan <code>FORGE_TOKEN</code> (jika terisi) lebih diprioritaskan daripada token tersimpan dari <code>flow login</code> atau <code>flow connect</code>. Token tersimpan berada di Windows Credential Manager (DPAPI) atau file JSON <code>0600</code> pada <code>$XDG_CONFIG_HOME/flowstate/credentials.json</code> / <code>~/.config/flowstate/credentials.json</code> (Linux dan macOS), tidak pernah di dalam <code>.forge/</code>. Jalankan <code>flow logout</code> untuk menghapus login tersimpan.</li>
          <li>Login web berlaku maksimal 12 jam dan hanya disimpan di tab yang terbuka. Refresh atau menutup tab berarti login ulang.</li>
        </ul>
      </section>

      <section id="docs-cli" aria-labelledby="docs-cli-title">
        <h2 id="docs-cli-title">Perintah CLI</h2>
        <div className="docs-table-wrap" tabIndex={0} role="region" aria-label="Tabel perintah CLI">
          <table className="docs-table">
            <thead><tr><th scope="col">Perintah</th><th scope="col">Fungsi</th></tr></thead>
            <tbody>{commands.map(([command, description]) => <tr key={command}><th scope="row"><code>{command}</code></th><td>{description}</td></tr>)}</tbody>
          </table>
        </div>
        <p>Alamat server bisa dipilih dengan <code>--server</code> atau <code>FORGE_SERVER</code>. Tanpa keduanya, CLI memakai <code>http://127.0.0.1:8080</code>.</p>
      </section>

      <section id="docs-branch" aria-labelledby="docs-branch-title">
        <h2 id="docs-branch-title">Branch dan sinkronisasi</h2>
        <p>Membuat branch dan berpindah ke sana dilakukan dalam dua langkah; belum ada <code>switch -c</code>.</p>
        <Command label="Contoh membuat dan push branch">{"flow branch fitur-login\nflow switch fitur-login\nflow push"}</Command>
        <ul>
          <li><code>flow clone</code> hanya mengambil branch <code>main</code>. Branch lain dari server hanya bisa diambil dengan membuat branch lokal bernama sama lalu <code>flow pull</code>, jika riwayatnya melanjutkan branch lokal tersebut.</li>
          <li><code>flow pull</code> hanya berhasil jika lokal tidak punya commit yang belum di-push serta tidak ada file staged, file yang diubah atau konflik di folder kerja. Jika riwayat berbeda, muncul <code>pull would overwrite divergent local history</code>. Pull pada branch yang belum ada di server menghasilkan <code>resource not found</code>.</li>
          <li>Jika push ditolak dengan <code>branch changed; fetch and retry</code>, branch di server sudah berisi commit yang tidak ada di lokal. Jika Anda belum membuat commit baru, jalankan <code>flow pull</code>. Jika sudah, CLI belum bisa menggabungkan kedua riwayat; simpan pekerjaan Anda ke branch baru dengan <code>flow branch</code>, <code>flow switch</code> dan <code>flow push</code>, lalu hubungi pengelola.</li>
        </ul>
        <div className="docs-callout" role="note"><strong>Batas riwayat sementara:</strong> setiap push memeriksa seluruh riwayat branch. Push gagal (misalnya <code>transfer exceeds the server limit</code> atau <code>push lookup limit exceeded</code>) jika riwayat branch berisi lebih dari 1.000 objek: commit, struktur folder dan isi file unik, kira-kira beberapa ratus commit. Transfer bertahap untuk riwayat panjang belum tersedia.</div>
        <div className="docs-callout" role="note"><strong>Terbatas:</strong> perintah <code>flow pr create</code>, <code>flow pr list</code>, <code>flow pr show</code> dan <code>flow pr merge</code> tersedia, tetapi belum ada review atau approval, dan penyelesaian konflik belum didukung.</div>
      </section>

      <section id="docs-ignore" aria-labelledby="docs-ignore-title">
        <h2 id="docs-ignore-title">Flowignore dan hapus riwayat sensitif</h2>
        <p>Buat dan kelola daftar file atau folder yang tidak boleh ikut di-stage di file <code>.flowignore</code> (root workspace, UTF-8, maks 1 MiB). Sintaks yang didukung: komentar <code>#</code>, wildcard <code>*</code> / <code>?</code> / <code>**</code>, awalan <code>/</code> (dari root), akhiran <code>/</code> (khusus folder), dan negasi <code>!pola</code> (aturan terakhir menang).</p>
        <Command label="Contoh perintah flow ignore">{"flow ignore templates\nflow ignore init --detect --dry-run\nflow ignore init --detect\nflow ignore add \"node_modules/\" \"*.log\" \"*.zip\"\nflow ignore list\nflow ignore check debug.log\nflow ignore remove \"*.log\""}</Command>
        <p><code>flow add .</code> dan <code>flow add folder/</code> otomatis melewati path yang cocok dengan <code>.flowignore</code> (selain selalu melewati <code>.forge</code> dan <code>.git</code>). Menambahkan file yang diabaikan secara langsung akan ditolak kecuali memakai <code>--force</code>. Bila memakai <code>flow ignore init --detect</code>, template <code>env</code> ikut mengabaikan <code>.env</code> dan <code>.env.*</code>; gunakan <code>flow add -f .env</code> atau <code>flow ignore remove .env .env.*</code> bila Anda sengaja ingin melacak file tersebut.</p>
        <div className="docs-callout" role="note"><strong>Jika file sensitif telanjur ter-push:</strong> memasukkan file ke <code>.flowignore</code> atau menghapusnya di commit baru <em>tidak</em> menghapus isinya dari riwayat lama. Segera <strong>rotate/revoke</strong> kredensial yang bocor, lalu jalankan <code>flow purge PATH</code> sebagai pemilik repo (memerlukan server terbaru yang sudah mendukung purge). CLI akan meminta konfirmasi nama repo, path, dan password akun secara tersembunyi, menghapus objek lama dari server dan lokal, membatalkan approval PR pada commit yang berubah, serta menambahkan path tersebut ke <code>.flowignore</code>. Kolaborator wajib melakukan clone ulang.</div>
      </section>

      <section id="docs-pemulihan" aria-labelledby="docs-pemulihan-title">
        <h2 id="docs-pemulihan-title">Checkout terputus</h2>
        <p>Jika <code>switch</code>, <code>pull</code> atau <code>clone</code> terhenti di tengah, misalnya karena proses dimatikan atau disk penuh, perintah biasa akan menolak berjalan dan meminta pemulihan.</p>
        <Command label="Perintah pemulihan">flow recover</Command>
        <ul>
          <li>Recover melanjutkan checkout ke tujuan awal; tidak ada rollback otomatis.</li>
          <li>Jangan menghapus <code>.forge/checkout.json</code> atau <code>.forge/workspace.lock</code>, dan jangan meng-clone ulang di atas folder yang sama.</li>
          <li>Jangan memakai binary <code>flow</code> versi lama sebelum pemulihan selesai.</li>
          <li>Jika recover menolak dengan <code>checkout conflict</code>, ada file yang isinya tidak terduga. Salin perubahan Anda ke luar workspace sebagai cadangan, lalu selidiki bersama pengelola sebelum mencoba lagi.</li>
        </ul>
      </section>

      <section id="docs-web" aria-labelledby="docs-web-title">
        <h2 id="docs-web-title">Fitur web</h2>
        <ul>
          <li>Buka menu <em>Unduhan</em> (ikon unduh di bilah kiri) untuk memasang CLI <code>flow</code> dan <strong>FlowState Desktop</strong> memakai perintah satu baris (Windows PowerShell, Linux dan macOS) atau unduhan biner langsung dengan verifikasi SHA-256. Semua biner dan skrip hanya dilayani untuk sesi web aktif.</li>
          <li>Pilih repo, lalu branch, untuk menjelajah folder dan membaca file teks dengan pewarnaan sintaks.</li>
          <li><em>Salin isi</em> dan <em>Unduh teks</em> tersedia untuk file teks yang dapat dipratinjau.</li>
          <li><em>Clone repo</em> menyalin perintah <code>flow clone</code> untuk repo yang sedang dibuka. Repo kosong menampilkan panduan <em>Mulai cepat</em> beserta perintah salin-tempel seperti GitHub.</li>
          <li>Khusus pemilik repo: buka <em>Settings → General</em> untuk mengubah nama repositori (token CLI aktif ikut diperbarui; di clone lokal jalankan <code>flow remote set OWNER/NAMA_BARU</code>).</li>
          <li>Khusus pemilik repo: buka <em>Settings → Danger zone</em> untuk menghapus repositori secara permanen dengan konfirmasi exact <code>OWNER/REPO</code> dan password akun. Token CLI yang hanya menunjuk repo tersebut dicabut otomatis.</li>
          <li>Unduh ZIP repo serta unduh file biner atau file besar belum tersedia.</li>
        </ul>
      </section>

      <section id="docs-batas" aria-labelledby="docs-batas-title">
        <h2 id="docs-batas-title">Batas dan akses</h2>
        <div className="docs-table-wrap" tabIndex={0} role="region" aria-label="Tabel batas">
          <table className="docs-table">
            <thead><tr><th scope="col">Batas</th><th scope="col">Nilai</th></tr></thead>
            <tbody>
              <tr><th scope="row">Ukuran satu file</th><td>10 MiB</td></tr>
              <tr><th scope="row">Pratinjau teks di web</th><td>1 MiB</td></tr>
              <tr><th scope="row">Data yang dikirim dalam satu push atau pull</th><td>15 MiB terenkode (sekitar 11 MiB isi file). Push pertama, clone dan pull pertama sebuah branch mengirim seluruh riwayatnya.</td></tr>
              <tr><th scope="row">Riwayat satu branch</th><td>Paling banyak 1.000 objek: commit, struktur folder dan isi file unik</td></tr>
              <tr><th scope="row">Seluruh isi repo dalam satu commit</th><td>100 MiB</td></tr>
              <tr><th scope="row">Masa berlaku login web</th><td>12 jam</td></tr>
            </tbody>
          </table>
        </div>
        <ul>
          <li>Semua repo bersifat privat. Pemilik bisa mengundang akun internal lewat Settings → Collaborators. Penerima membuka Inbox di workspace dan memilih Terima. Write bisa push ke branch yang tidak dilindungi. Pemilik dapat mewajibkan PR, approval, dan merger tertentu lewat Settings → Branches.</li>
          <li>Repo yang tidak ada dan repo yang tidak boleh diakses sama-sama menghasilkan <code>resource not found</code>.</li>
          <li>Symlink dan reparse point tidak didukung di workspace.</li>
        </ul>
      </section>

      <section id="docs-masalah" aria-labelledby="docs-masalah-title">
        <h2 id="docs-masalah-title">Pemecahan masalah</h2>
        <dl className="docs-faq">
          <dt><code>cannot verify token to re-author local commits</code> atau <code>401 Unauthorized</code></dt>
          <dd>Token yang aktif (dari <code>FORGE_TOKEN</code> atau login tersimpan) tidak valid, kedaluwarsa, dicabut, atau dibuat untuk server/repo berbeda. Buat token Write baru di halaman <em>Akses</em>, jalankan <code>flow connect</code> atau <code>flow login --server ...</code> untuk menempelkan token baru secara tersembunyi, dan bila <code>FORGE_TOKEN</code> lama masih terpasang di terminal, hapus dengan <code>Remove-Item Env:FORGE_TOKEN</code> (PowerShell) atau <code>unset FORGE_TOKEN</code> (Bash/Zsh). Commit lokal yang belum pernah di-push tetap aman dan akan otomatis diberi ulang identitas akun saat <code>flow push</code> berhasil.</dd>
          <dt><code>server does not match clone origin</code></dt>
          <dd>Workspace dibuat lewat <code>flow init</code> tanpa remote, atau alamat <code>FORGE_SERVER</code> berbeda. Hubungkan dengan <code>flow connect --repo OWNER/REPO</code> atau <code>flow remote set OWNER/REPO</code> sebelum commit dan push.</dd>
          <dt><code>path is ignored by .flowignore</code></dt>
          <dd>Path tersebut cocok dengan aturan di <code>.flowignore</code>. Cek dengan <code>flow ignore check PATH</code>, hapus aturannya dengan <code>flow ignore remove</code>, atau gunakan <code>flow add --force PATH</code> bila memang disengaja.</dd>
          <dt><code>no token configured for ...</code></dt>
          <dd>Belum ada token tersimpan atau <code>FORGE_TOKEN</code> untuk server ini. Jalankan <code>flow connect</code> atau <code>flow login --server ...</code>.</dd>
          <dt><code>resource not found</code> atau <code>valid credentials required</code></dt>
          <dd>Periksa nama <code>OWNER/REPO</code>, pastikan token mencakup repo tersebut dan belum kedaluwarsa atau dicabut.</dd>
          <dt><code>no staged changes</code></dt>
          <dd>Jalankan <code>flow add</code> untuk file yang ingin di-commit terlebih dahulu.</dd>
          <dt><code>transfer exceeds the server limit</code>, <code>push exceeds transfer limit</code>, <code>push lookup limit exceeded</code> atau <code>snapshot lookup limit exceeded</code></dt>
          <dd>Riwayat, isi repo atau data satu push melewati batas di bagian Batas dan akses. Jika penyebabnya ukuran data satu push pada branch yang sudah ada di server, push perubahan dalam beberapa commit terpisah. Untuk batas jumlah objek riwayat, memecah commit tidak membantu; hubungi pengelola dan sementara gunakan repo yang lebih kecil.</dd>
          <dt>Perintah meminta <code>flow recover</code></dt>
          <dd>Checkout sebelumnya terputus. Lihat bagian Checkout terputus.</dd>
          <dt>Web kembali ke halaman login</dt>
          <dd>Login hanya disimpan di tab yang terbuka. Setelah refresh atau 12 jam, masuk kembali.</dd>
        </dl>
        <p className="docs-note docs-note-icon"><Icon name="shield" /><span>Butuh akun, alamat server atau akses repo? Hubungi pengelola FlowState tim Anda.</span></p>
      </section>
    </article>
  </div>;
}
