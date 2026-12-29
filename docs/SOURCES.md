# Where downloads come from

LitEnv reads each vendor's own index when you install, so new versions need no LitEnv update (except
nginx). A download is installed only if its SHA-256 matches the value from the source below.
`litenv install <tool> --dry-run` shows the exact file and hash.

| Tool | Index | SHA-256 from |
|---|---|---|
| PHP (NTS, x64) | `downloads.php.net/~windows/releases/releases.json` | the index |
| Apache httpd (Apache Lounge build) | versions listed in LitEnv | reviewed by hand and pinned, see [PINNING.md](PINNING.md) |
| nginx | versions listed in LitEnv | reviewed by hand and pinned, see [PINNING.md](PINNING.md) |
| MariaDB | `downloads.mariadb.org/rest-api/mariadb/` | the index |
| PostgreSQL | `www.enterprisedb.com/download-postgresql-binaries` | the `.sha256` file at `get.enterprisedb.com` |
| MySQL | versions listed in LitEnv | reviewed by hand and pinned, see [PINNING.md](PINNING.md) |
| phpMyAdmin | `www.phpmyadmin.net/home_page/version.json` | the `.sha256` file at `files.phpmyadmin.net` |
| Redis (community build), cloudflared | the project's GitHub releases | the asset digest in the GitHub API |
| Composer | `getcomposer.org/versions` | the `.sha256sum` file next to it |
| Mailpit, Meilisearch (community edition), Bun, MinGit | the project's GitHub releases | the asset digest in the GitHub API |
| Node.js | `nodejs.org/dist/index.json` | `SHASUMS256.txt` of that version |
| Python | `www.python.org/ftp/python/index-windows.json` | the index |
| Go | `go.dev/dl/?mode=json` | the index |
| Deno | `dl.deno.land` | the `.sha256sum` file next to it |
| Java (Eclipse Temurin) | `api.adoptium.net` | the index |

PHP also gets the Mozilla CA bundle from `curl.se`, checked against the `.sha256` file next to it.

Redis has no official Windows build, so it comes from
[redis-windows](https://github.com/redis-windows/redis-windows). The Apache project publishes no Windows build; LitEnv uses Apache Lounge, where its documentation points
first. Not offered: Memcached.

A new tool needs an official source that publishes a SHA-256, or a hash reviewed as in PINNING.md.
