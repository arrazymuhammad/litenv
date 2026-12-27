# Official download sources (research)

Read on 2026-12-21 from the vendors' own pages/APIs. Nothing was downloaded. Versions change: the installer must
resolve them at install time from the index named below, never from this file. "UNVERIFIED" = not confirmed from a page we read.

## Trust tiers (how we verify a download)
- **A: machine-readable SHA-256 from the vendor index**: PHP, Node, Go, MariaDB, PostgreSQL (EDB .sha256), Mailpit (GitHub API digest), Meilisearch (API digest), Temurin, Caddy (checksums.txt), Composer, MongoDB, Git for Windows (release table), Apache Lounge (.txt with SHA1-512).
- **B: weaker or manual**: nginx (PGP signature only, no sha256 published), MySQL (MD5 only), .NET (SHA-512), Python (windows manifest not read), Bun/Deno (checksum files exist but not read), Ruby (hash rendered by JS, PGP .asc exists).
- Rule: A is verified automatically. B needs a decision (verify PGP, pin a hash we computed once and reviewed, or skip) before the tool is enabled.

## Web servers and PHP
| Tool | Source and index | Windows asset | Checksum | Notes |
|---|---|---|---|---|
| PHP | php.net/downloads.php?os=windows, index `https://downloads.php.net/~windows/releases/releases.json` | `php-X.Y.Z-nts-Win32-vsNN-x64.zip` (~33-38 MB) | sha256 + size in releases.json | Branches seen: 8.6.1 (vs18), 8.5.14, 8.4.29 (vs17), 8.3.38 (vs16), 8.2.37, 8.1.34, 8.0.30, 7.4.33. Use **NTS** for nginx + php-cgi. Needs the VC++ redistributable (could need admin: check in `doctor`). Support status per branch UNVERIFIED |
| nginx | nginx.org/en/download.html | `https://nginx.org/download/nginx-<ver>.zip` (stable 1.30.9, mainline 1.31.11) | **only PGP `.asc`**, no sha256 | Tier B. Licence UNVERIFIED |
| Apache httpd | Apache Lounge `https://www.apachelounge.com/download/` (third-party binary provider) | `httpd-2.4.72-261209-Win64-VS18.zip` (~14 MB) | `.zip.txt` (SHA1-SHA512), `.asc` | httpd.apache.org timed out, ASF stance UNVERIFIED. Needs VC++ redist |
| Caddy | github.com/caddyserver/caddy/releases | `caddy_2.11.9_windows_amd64.zip` (17.5 MB) | `caddy_2.11.9_checksums.txt` (+ .sig/.pem) | Licence UNVERIFIED |
| FrankenPHP | frankenphp.dev, github.com/php/frankenphp | Windows archive, asset names UNVERIFIED | GitHub attestation (rebuilt daily) | Backlog; install script not read |
| Composer | getcomposer.org/download | `composer.phar` (no zip, no installer) | `https://getcomposer.org/download/<ver>/composer.phar.sha256sum` | 2.11.4 current |

## Databases and services
| Tool | Source and index | Windows asset | Checksum | Notes |
|---|---|---|---|---|
| MariaDB | `https://downloads.mariadb.org/rest-api/mariadb/<release>/` | `mariadb-12.3.4-winx64.zip` | sha256 in the JSON | LTS: 12.3, 11.8, 11.4, 10.11. Portable (no-admin) behaviour UNVERIFIED |
| PostgreSQL | postgresql.org/download/windows, EDB binaries | `postgresql-19.0-4-windows-x64-binaries.zip` | `.zip.sha256` at get.enterprisedb.com | 19.0, 18.7, 17.12, 16.16, 15.20. EDB says the zip is for bundling in other installers |
| MySQL | dev.mysql.com/downloads/mysql | `mysql-<ver>-winx64.zip` (~367 MB) | **MD5 only** + GPG sig | Tier B. LTS 9.7.4.1 and 8.4.13.1 |
| Mailpit | github.com/axllent/mailpit | `mailpit-windows-amd64.zip` (11.4 MB) | sha256 from GitHub API `digest` | v1.35.1 |
| MongoDB | `https://downloads.mongodb.org/current.json` | `mongodb-windows-x86_64-<ver>.zip` | sha256 in JSON | Version conflict inside the report (9.0.9 vs 8.3.18): re-check before use |
| Meilisearch | github.com/meilisearch/meilisearch | bare `meilisearch-windows-amd64.exe` (352 MB) | API digest | Not an officially supported Windows setup for 10 or older |
| Redis | **no official Windows build** | n/a | n/a | Options: Memurai (commercial; Developer Edition needs a restart every 10 days, no production use), `tporadowski/redis` 5.0.14.1 (community, last release Feb 2022), Valkey (Linux only), Docker/WSL. **Owner decision needed** |
| Memcached | **no official Windows build** | n/a | n/a | Skip |
| MinIO | min.io is now the commercial AIStor product | no community binary found | n/a | Skip |

## Language runtimes
| Tool | Source and index | Windows asset | Checksum | Notes |
|---|---|---|---|---|
| Node.js | `https://nodejs.org/dist/index.json` | `node-vX.Y.Z-win-x64.zip` | `SHASUMS256.txt` in the version dir | LTS lines: 26.15.1, 24.24.0, 22.24.0. Corepack ships only up to Node 24; Node 25+ needs `npm i -g corepack` |
| Python | python.org/ftp/python/ | `python-X.Y.Z-embed-amd64.zip` (~14 MB) | per-release `windows-X.Y.Z.json` manifest (content UNVERIFIED) | 3.15.3, 3.14.11. Embeddable build has no pip by default (from general knowledge, UNVERIFIED): bootstrap needed |
| Go | `https://go.dev/dl/?mode=json` | `go1.27.5.windows-amd64.zip` (79 MB) | sha256 in JSON | go1.27.5, go1.26.12 |
| Bun | github.com/oven-sh/bun/releases | `bun-windows-x64.zip` (name UNVERIFIED) | `SHASUMS256.txt` (not read) | v1.5.0, MIT |
| Deno | github.com/denoland/deno/releases | `deno-x86_64-pc-windows-msvc.zip` (UNVERIFIED) | `.sha256sum` (not read) | v2.9.9 |
| Java | `https://api.adoptium.net/v3/assets/latest/<n>/hotspot?architecture=x64&image_type=jdk&os=windows&vendor=eclipse` | `OpenJDK21U-jdk_x64_windows_hotspot_*.zip` (205 MB) | sha256 in API | LTS: 8, 11, 17, 21, 25 |
| .NET SDK | `https://builds.dotnet.microsoft.com/dotnet/release-metadata/releases-index.json` | `dotnet-sdk-<ver>-win-x64.zip` | **SHA-512** in per-channel releases.json | 10.0 LTS (10.0.405), 11.0 STS |
| Ruby | rubyinstaller.org/downloads | `rubyinstaller-<ver>-x64.7z` | PGP `.asc`, hash not read | Needs 7z extraction |
| Git | github.com/git-for-windows/git/releases | `MinGit-<ver>-64-bit.zip` (plain zip) | sha256 table on the release page | 2.56.1.2 |

## Open points
- Licences were mostly not read. Read each before bundling/redistributing anything.
- Which zips need admin or touch the registry was not tested; test each on first install.
- Install scripts (`irm ... | iex`) from any vendor were not read and must not be run.
