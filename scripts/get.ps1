# Downloads the newest LitEnv release, checks its SHA-256 and runs the installer in it. No administrator
# needed. In PowerShell:
#   irm https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.ps1 | iex
# A given version instead of the newest one: set $env:LITENV_VERSION = '0.1.0' first.
& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell 5.1 draws a progress bar that makes downloads many times slower.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $api = 'https://api.github.com/repos/arrazymuhammad/litenv/releases'
    if ($env:LITENV_VERSION) {
        $release = Invoke-RestMethod "$api/tags/v$($env:LITENV_VERSION)"
    } else {
        try { $release = Invoke-RestMethod "$api/latest" }
        catch {
            # "latest" skips pre-releases, and there may be nothing else yet.
            $release = @(Invoke-RestMethod "$($api)?per_page=1") | ForEach-Object { $_ } | Select-Object -First 1
        }
    }
    if (-not $release) { throw 'no LitEnv release found' }

    $zip = $release.assets | Where-Object { $_.name -like 'litenv-*-windows-x64.zip' } | Select-Object -First 1
    if (-not $zip) { throw "release $($release.tag_name) has no Windows zip" }
    $sum = $release.assets | Where-Object { $_.name -eq "$($zip.name).sha256" } | Select-Object -First 1
    if (-not $sum) { throw "release $($release.tag_name) has no checksum for $($zip.name)" }

    $work = Join-Path ([IO.Path]::GetTempPath()) "litenv-install-$([Guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $file = Join-Path $work $zip.name
        Write-Host "Downloading $($zip.name) ($($release.tag_name))"
        Invoke-WebRequest $zip.browser_download_url -OutFile $file -UseBasicParsing
        Invoke-WebRequest $sum.browser_download_url -OutFile "$file.sha256" -UseBasicParsing
        $want = (-split (Get-Content "$file.sha256" -Raw))[0]
        $got = (Get-FileHash $file -Algorithm SHA256).Hash
        if ($want -ne $got) { throw "checksum mismatch for $($zip.name): expected $want, got $got. Nothing was installed." }

        Expand-Archive -Path $file -DestinationPath (Join-Path $work 'unpacked')
        # A new process, so that a strict execution policy does not stop the script from the zip.
        powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $work 'unpacked\install.ps1')
        if ($LASTEXITCODE -ne 0) { throw 'the installer failed' }
    } finally {
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
