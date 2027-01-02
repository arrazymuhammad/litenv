<p align="center">
  <img src="assets/logo.svg" width="96" height="96" alt="Logo LitEnv">
</p>

<h1 align="center">LitEnv</h1>

<p align="center">
  Local development environment yang ringan untuk Windows dan Linux.<br>
  Site PHP di domain <code>.test</code> dengan HTTPS, database, Node, Go, dan Python, cukup satu perintah.
</p>

<p align="center">
  <a href="#instalasi">Instalasi</a> ·
  <a href="#site-pertama">Site pertama</a> ·
  <a href="#php-yang-tepat-di-tiap-folder">PHP per folder</a> ·
  <a href="docs/PANDUAN.md">Panduan</a> ·
  <a href="docs/GUIDE.md">Guide (English)</a> ·
  <a href="README.md">README in English</a>
</p>

## Video

https://github.com/user-attachments/assets/de3384b4-8bcc-4ff2-aa81-946551d877db

![Dashboard LitEnv: daftar project dengan tombol nyala-mati di kiri, litenv.toml milik satu project di kanan beserta status tiap barisnya](docs/images/dashboard.png)

Project yang sama di terminal, lewat `litenv tui`:

![litenv tui: daftar project, detail satu project, dan log queue worker-nya](docs/images/tui.png)

LitEnv adalah alternatif Laragon yang dikendalikan dari terminal, halaman di browser, atau AI agent.
Sejak awal dibuat ramah untuk agent: sudah termasuk MCP server dan skill. Setiap project menjelaskan
dirinya lewat file `litenv.toml` yang bisa ikut di-commit bersama kodenya.

**Versi 0.1.1.** `litenv path` (PHP dan Composer di setiap folder) sekarang jalan juga di Linux, `litenv
share` sudah diverifikasi di sana, dan seluruh port Linux-nya sudah diuji di enam distro, bukan cuma
Debian/Ubuntu.

## PHP yang tepat di tiap folder

`php` dan `composer` di terminal kamu mengikuti `litenv.toml` di folder tempat kamu berada. Mirip virtual
environment di Python, tapi tidak perlu di-activate:

```powershell
cd C:\code\toko-lama; php -v     # PHP 8.2
cd C:\code\toko-baru; php -v     # PHP 8.4
```

Di luar project, yang jalan PHP terbaru yang kamu pasang. Kalau project meminta versi yang belum ada,
yang muncul perintah untuk memasangnya, bukan PHP versi lain. Jalan di Windows dan Linux;
[cara mengaturnya](docs/PANDUAN.md#6-composer-artisan-node).

## Yang kamu dapat

- **Domain dengan HTTPS per project.** `https://myapp.test`, dengan certificate authority lokal yang cukup di-trust sekali.
- **Versi PHP per project.** Satu project di 8.4 dan yang lain di 8.2, jalan bersamaan, di browser maupun
  di terminal.
- **nginx, atau Apache untuk `.htaccess`.** Keduanya jalan berdampingan di port 80 dan 443.
- **Database dan service.** MariaDB, MySQL, PostgreSQL, Redis, Meilisearch, dan Mailpit.
- **Aplikasi dengan server sendiri.** Go, Node, Vite, dan Python dapat domain yang sama, termasuk WebSocket.
- **Background process.** Queue worker dan sejenisnya menyala bersama site dan dinyalakan lagi kalau crash.
- **Link publik saat perlu.** `litenv share` membuka alamat sementara lewat Cloudflare.
- **Download sesuai kebutuhan.** `litenv up` mengambil yang diminta project dan memeriksa SHA-256-nya.
- **Siap untuk AI agent.** Skill yang terpasang bersama programnya, MCP server, dan output `--json`.

## Instalasi

### Windows

Windows 10 atau 11, dengan
[Microsoft Visual C++ runtime (x64)](https://aka.ms/vc14/vc_redist.x64.exe) terbaru, yang dibutuhkan PHP.
Kalau versinya lama, `litenv up` berhenti dengan "php.exe does not run". Di PowerShell:

```powershell
irm https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.ps1 | iex
```

Script ini men-download rilis terbaru, memeriksa SHA-256-nya, lalu memasangnya untuk user kamu tanpa
hak administrator. Buka terminal baru setelahnya. Nanti, `litenv self-update` mengambil rilis yang
lebih baru.

Installer juga memasang [`php` dan `composer`](#php-yang-tepat-di-tiap-folder) ke PATH. Composer muncul
setelah `litenv install composer`. Kalau sudah ada PHP lain di sana (Laragon, XAMPP), PHP itu tetap yang
dipakai sampai kamu menjalankan `litenv path enable`.

<details>
<summary>Pasang manual, atau build dari source</summary>

Download zip dari [Releases](https://github.com/arrazymuhammad/litenv/releases), ekstrak, lalu jalankan
ini di folder tersebut:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1
```

Untuk build sendiri kamu butuh [Rust](https://rustup.rs) dan MSVC Build Tools (workload C++).
`cargo build --release` menghasilkan `target\release\litenv.exe`.

</details>

File exe-nya belum code-signed, jadi Windows mungkin memberi peringatan. SHA-256 tiap zip diterbitkan
di sebelahnya.

### Linux

Dibuat untuk Debian dan Ubuntu. PHP, nginx, database, Redis, Python, dan Git diambil dari distro kamu,
jadi pasang dulu yang dibutuhkan:

```bash
sudo apt install php-cgi php-cli php-curl php-mbstring php-xml php-zip php-mysql \
    nginx mariadb-server curl libnss3-tools
sudo apt install postgresql php-pgsql redis-server git python3 python3-venv python3-pip   # kalau perlu
```

LitEnv menjalankan salinannya sendiri, jadi matikan service sistem yang barusan dipasang, dan izinkan
port 80 dan 443 karena LitEnv tidak jalan sebagai root:

```bash
sudo systemctl disable --now nginx mariadb postgresql redis-server
echo net.ipv4.ip_unprivileged_port_start=80 | sudo tee /etc/sysctl.d/50-litenv.conf && sudo sysctl --system
curl -fsSL https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.sh | sh
```

Terpasang di `~/.local/bin`. Ekstensi PHP datang dari `apt`; `up` dan `doctor` menyebut nama paketnya
kalau ada yang kurang. Tray icon, Apache, dan MySQL untuk sekarang hanya ada di Windows.

## Site pertama

Di folder yang berisi `index.php` atau `public/index.php`:

```sh
litenv init       # membuat litenv.toml
litenv trust      # sekali saja: trust certificate authority lokal
litenv up         # pertama kali akan download PHP dan nginx (sekitar 40 MB)
```

Buka `https://myapp.test`, namanya mengikuti nama folder. Mengubah file hosts mungkin minta izin
administrator di Windows, atau `sudo` di Linux. `litenv down` mematikan project.

Lebih suka klik tombol? `litenv ui` membuka dashboard di browser.

## litenv.toml

```toml
name = "myapp"
domain = "myapp.test"
root = "public"

[php]
version = "8.4"

[db]
engine = "mariadb"

[processes]
queue = "php artisan queue:work"

[services]
mailpit = true
```

Setelah diubah, jalankan `litenv restart`. [Semua pengaturan](docs/GUIDE.md#litenvtoml).

Satu domain dan satu database hanya milik satu folder project. Kalau kamu menyalin folder project,
ganti `domain` dan `name` di `litenv.toml`, juga `DB_DATABASE` di `.env`; kalau tidak, `up` akan ditolak
supaya data project aslinya tidak tertimpa.

## Perintah

| Untuk | Jalankan |
|---|---|
| menyalakan, mematikan, restart project | `litenv up`, `down`, `restart` |
| ganti PHP (site yang jalan ikut di-restart) | `litenv use php 8.3` |
| menjalankan semua folder di dalam satu folder | `litenv park C:\www` |
| membuat aplikasi Laravel atau WordPress | `litenv new laravel shop` |
| membuat dan backup database | `litenv db create`, `litenv db backup` |
| menjalankan perintah dengan tool milik project | `litenv run node -v` |
| `php` dan `composer` di semua terminal, per project | `litenv path enable`, `disable`, `status` |
| melihat apa yang jalan, dan kenapa gagal | `litenv ps`, `litenv logs`, `litenv doctor` |
| membuka dashboard | `litenv ui`, `litenv tui`, `litenv tray` |

`litenv help` menampilkan sisanya. [Panduan](docs/PANDUAN.md) membahas database, Apache, banyak project
sekaligus, dan lainnya.

## Cara kerjanya

```mermaid
flowchart LR
    B[Browser] -->|"https://*.test"| N["nginx<br>port 80, 443"]
    N -->|FastCGI| P["worker php-cgi<br>satu set per project"]
    N -->|proxy| A["Apache<br>untuk project .htaccess"]
    N -->|proxy| G["aplikasimu<br>Go, Node, Vite..."]
    A -->|FastCGI| P
```

Tidak ada daemon yang harus dibiarkan terbuka. LitEnv menyalakan server, mengawasi PHP dan process
kamu, dan semuanya tetap jalan setelah terminal ditutup. Semua hanya mendengarkan di 127.0.0.1.

## Pindah dari Laragon

```powershell
litenv import laragon --root C:\laragon                       # lihat rencananya
litenv import laragon --root C:\laragon --apply --databases   # tulis litenv.toml, dump MySQL
```

| | LitEnv | Laragon |
|---|---|---|
| Antarmuka | command line, halaman web lokal, tray icon, JSON, MCP | window dan tray |
| Konfigurasi project | `litenv.toml` di repo | pengaturan aplikasi dan vhost otomatis |
| `php` di terminal | versi milik folder tempat kamu berada | versi yang dipilih di aplikasi |
| Service | tetap jalan setelah terminal ditutup | jalan selama aplikasinya jalan |
| Web server | nginx atau Apache, bisa sekaligus | Apache atau nginx |

## Untuk AI agent

Perintah tidak berhenti untuk bertanya (kecuali dashboard `tui`, yang memang untuk manusia).
`--json` mengembalikan satu objek, error punya `code` yang stabil, dan `litenv schema` menjelaskan tiap
output.

**Skill.** Installer menulis skill `litenv` ke `~/.claude/skills` dan `~/.agents/skills` kalau kamu punya
agent yang memakainya, jadi agent tahu perintahnya, format `litenv.toml`, dan hal apa yang harus
ditanyakan dulu. `self-update` menjaganya tetap baru. Kalau mau sendiri:

```sh
litenv skill install     # atau: litenv skill show, litenv skill remove
```

**MCP server.** Ini mendaftarkannya di folder saat ini:

```sh
litenv mcp --install claude-code    # atau cursor, vscode
```

## Keterbatasan

- Windows dan hampir semua distro Linux (diuji di Debian, Fedora, Arch, openSUSE, Rocky Linux dan Alpine).
  Belum ada macOS. Di Linux belum ada tray icon, Apache, atau MySQL.
- Untuk development lokal: akun database tidak pakai password.
- Tidak ada wildcard subdomain, karena file hosts tidak mendukungnya.
- Redis-nya build komunitas di Windows (paket bawaan distro di Linux), dan PHP di keduanya tidak punya
  ekstensi `redis` (pakai Predis).
- Yang dinyalakan lagi setelah crash hanya worker PHP, aplikasimu, dan `[processes]`. Sisanya dinyalakan
  oleh `litenv up`.
- PostgreSQL tidak bisa membuat folder datanya kalau path folder user mengandung huruf di luar ASCII
  biasa (`C:\Users\José`). Untuk kasus itu set `LITENV_HOME` ke folder seperti `D:\litenv`.

## Kontribusi

```powershell
cargo fmt; cargo clippy --all-targets; cargo test
powershell -File scripts\package.ps1     # zip rilis dan SHA-256-nya
```

Dashboard ada di `src/ui/`: HTML, CSS, dan JavaScript biasa, tanpa build step. Laporkan masalah keamanan
secara privat, seperti dijelaskan di [SECURITY.md](SECURITY.md).

## Lisensi

[MIT](LICENSE)
