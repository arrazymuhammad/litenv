# Panduan pakai LitEnv

LitEnv menjalankan project PHP di laptop lu dengan alamat `https://namaproject.test`, lengkap dengan database. Semua lewat satu perintah: `litenv`.

Perintah di panduan ini jalan di Git Bash maupun PowerShell. Ketik di terminal, di dalam folder project.

## 1. Jalanin project pertama

```bash
cd /d/project/tokoku      # folder yang isinya index.php atau public/index.php
litenv init               # bikin file litenv.toml
litenv trust              # sekali seumur laptop, klik Yes, supaya https jalan
litenv up                 # nyalain; klik Yes kalau Windows minta izin edit hosts
```

Buka `https://tokoku.test`. Selesai.

`litenv up` mendownload PHP dan nginx kalau belum ada. Kalau mau versi PHP tertentu: `litenv init php8.2`.

## 2. Perintah harian

| Mau apa | Perintah |
|---|---|
| Nyalain project ini | `litenv up` |
| Matiin project ini | `litenv down` |
| Matiin semuanya | `litenv down --all` |
| Restart (setelah ubah `litenv.toml`) | `litenv restart` |
| Lihat semua project dan statusnya | `litenv projects` |
| Buka dashboard di browser | `litenv ui` |
| Ada yang error | `litenv doctor` |
| Lihat log error | `litenv logs` |

`up`, `down`, dan `restart` bekerja untuk project di folder tempat lu berada. Project tetap jalan walaupun terminalnya ditutup. Setelah laptop restart, jalankan `litenv up` lagi (atau lihat bagian 9).

Kalau males ngetik, `litenv ui` kasih halaman dengan tombol nyala/mati untuk tiap project.

## 3. Pakai database

Di folder project:

```bash
litenv install mariadb 12.3     # sekali aja; lewati kalau sudah ada
litenv db create                # bikin database bernama sama dengan project
litenv up
```

`db create` otomatis nambahin `[db]` ke `litenv.toml` kalau belum ada, jadi `up` ikut nyalain servernya. Kalau `.env` lu sudah nulis `mysql`, `mariadb`, atau `pgsql`, `litenv init` juga sudah nambahin sendiri.

Isi `litenv.toml` setelah itu:

```toml
name = "tokoku"
domain = "tokoku.test"
root = "public"          # "." kalau index.php ada di folder project langsung

[php]
version = "8.4"

[db]
engine = "mariadb"
```

Data koneksi untuk aplikasi lu:

| | |
|---|---|
| Host | `127.0.0.1` |
| Port | `3306` |
| User | `root` |
| Password | kosong |
| Database | nama project, tanda `-` jadi `_` (`toko-ku` jadi `toko_ku`) |

Contoh di PHP biasa:

```php
$pdo = new PDO('mysql:host=127.0.0.1;port=3306;dbname=tokoku', 'root', '');
```

**Laravel:** project baru defaultnya SQLite. `litenv db create --write-env` mengisi `DB_*` di `.env`; tanpa flag itu, `.env` nggak disentuh dan baris yang perlu diganti cuma ditampilkan. Mau otomatis terus, tambahkan `write_env = true` di bawah `[db]`.

**PostgreSQL:** `litenv install postgres`, lalu `litenv use postgres <versi yang terpasang>`. Port `5432`, user `postgres`.

### Lihat isi database (phpMyAdmin)

```bash
litenv install phpmyadmin
```

Buka `https://phpmyadmin.test`, langsung masuk tanpa login. Kalau suatu saat mati, jalankan perintah yang sama lagi.

### Import, backup, restore

```bash
litenv db restore dump.sql --yes     # masukkan file .sql ke database project
litenv db backup                     # simpan database project ke file .sql
litenv db list                       # daftar database
litenv db drop namadb --yes          # HAPUS database beserta isinya
```

`restore` bisa menimpa tabel yang sudah ada. Jalankan hanya untuk file `.sql` yang lu percaya.

## 4. Banyak project sekaligus

Kalau semua project ada dalam satu folder:

```bash
litenv park /d/project --dry-run     # lihat dulu apa yang bakal dijalankan
litenv park /d/project               # tiap subfolder jadi https://<namafolder>.test
```

Folder yang belum punya `litenv.toml` akan dibuatkan. Jalankan lagi kalau lu nambah project.

## 5. Bikin project baru

WordPress:

```bash
litenv install php 8.4
litenv install nginx
litenv install mariadb
litenv new wordpress blog
```

Laravel (butuh PHP, nginx, dan Composer terpasang):

```bash
litenv install php 8.4
litenv install nginx
litenv install composer
litenv new laravel toko
```

Folder project dibuat di tempat lu berada.

## 6. Composer, artisan, Node

`php` dan `composer` bisa langsung dipanggil di terminal mana pun. Di dalam folder project, versinya ikut `litenv.toml` project itu (mirip virtual env Python, tapi nggak perlu di-activate); di luar project, PHP terbaru yang terpasang.

```bash
php -v
composer install
php artisan migrate
```

`composer` baru muncul setelah `litenv install composer`.

Kalau di PC lu sudah ada PHP lain di PATH (Laragon, XAMPP), PHP itu tetap yang dipakai. Cek dan atur:

```bash
litenv path status      # `php` yang jalan yang mana
litenv path enable      # punya LitEnv didahulukan
litenv path disable     # keluarkan lagi dari PATH
```

PHP yang terdaftar di PATH **sistem** selalu menang dan harus dihapus dari sana. Habis ganti, buka terminal baru (VS Code di-restart). Cara lama `litenv run php -v` tetap jalan.

Node, kalau project butuh:

```bash
litenv install node
litenv use node 24          # sesuaikan dengan versi yang terpasang
litenv run npm install
```

Versi yang terpasang bisa dilihat dengan `litenv status`. Daftar yang bisa diinstall: `litenv install --list`.

## 7. Ganti versi PHP

```bash
litenv install php 8.2
litenv use php 8.2
```

`use` langsung restart project-nya kalau lagi nyala. Restart manual (`litenv restart`) cuma perlu kalau lu ngedit `litenv.toml` sendiri.

## Pakai Apache (untuk project yang butuh .htaccess)

Defaultnya nginx, yang tidak membaca `.htaccess`. Kalau project butuh Apache, tambahkan `server = "apache"` di `litenv.toml`, di atas `[php]`:

```toml
name = "tokoku"
domain = "tokoku.test"
root = "public"
server = "apache"

[php]
version = "8.4"
```

Lalu, di folder project itu:

```bash
litenv restart     # kalau belum pernah dinyalain: litenv up
```

Pertama kali sekalian download Apache, sekitar 15 MB.

Untuk project baru: `litenv init --server apache`.

PHP di sini jalan lewat `php-cgi`, bukan `mod_php`, jadi baris `php_value` dan `php_flag` di `.htaccess` membuat Apache membalas error 500. Hapus barisnya, atau bungkus dengan `<IfModule mod_php.c>`, lalu taruh setelannya di `[php] ini` pada `litenv.toml`, atau di file `.user.ini` di folder web.

Project Apache dan nginx bisa nyala bersamaan, dan alamatnya tetap tanpa nomor port (`https://tokoku.test`). nginx yang memegang port 80 dan 443, lalu meneruskan domain project Apache ke Apache. Balik ke nginx: hapus baris `server`, lalu `litenv restart`.

## 8. Pindahan dari Laragon

```bash
litenv import laragon                          # cuma nampilin rencana
litenv import laragon --apply --databases      # bikin litenv.toml dan dump database MySQL
```

`--databases` butuh MySQL Laragon sedang menyala untuk membuat dump. Dengan `--apply`, dump juga dimasukkan ke MariaDB LitEnv (`litenv install mariadb` dulu): karena keduanya memakai port 3306, matikan Laragon lalu jalankan perintah yang sama sekali lagi. Database yang sudah ada isinya tidak ditimpa. Matikan Laragon sebelum `litenv up`, karena keduanya rebutan port 80.

## 9. Tambahan

| Mau apa | Perintah |
|---|---|
| Project ini nyala otomatis saat login Windows | `litenv autostart enable` |
| Ikon di dekat jam | `litenv tray` |
| Kasih link publik sementara ke orang lain | `litenv install cloudflared`, lalu `litenv share` |
| Matikan link publik | `litenv share --stop` |
| Update LitEnv | `litenv self-update` |
| Info versi | `litenv --version` |

Siapa pun yang punya link dari `share` bisa membuka situs lu. Matikan `APP_DEBUG` dulu.

## 10. Kalau bermasalah

1. `litenv doctor`: nunjukin apa yang salah dan cara benerinnya.
2. `litenv doctor --fix`: benerin yang aman secara otomatis.
3. `litenv logs`: error dari nginx. Log lain: `litenv ps` untuk lihat namanya, lalu `litenv logs <nama>`.

| Gejala | Penyebab yang sering |
|---|---|
| `there is no litenv.toml in this folder` | Salah folder, atau belum `litenv init` |
| Port 80 dipakai | Laragon, IIS, atau Apache lain masih jalan |
| Browser bilang sertifikat tidak aman | Belum `litenv trust` (tutup dan buka lagi browsernya setelah itu) |
| PHP atau Apache gagal start karena DLL | Pasang Visual C++ Redistributable terbaru: https://aka.ms/vc14/vc_redist.x64.exe |
| Halaman 404 | `root` di `litenv.toml` menunjuk folder yang salah |
| Ekstensi PHP kurang | Tambahkan di `litenv.toml`: `[php]` lalu `extensions = ["ldap"]`, lalu `litenv restart` |

Bantuan untuk satu perintah: `litenv <perintah> --help`, misalnya `litenv db --help`.

## Dipakai bareng AI agent

Installer otomatis pasang *skill* `litenv` kalau di PC ada Claude Code, Codex atau Cursor, jadi agent-nya
langsung ngerti cara pakai LitEnv. Kalau mau pasang atau hapus sendiri:

```bash
litenv skill install
litenv skill remove
```
