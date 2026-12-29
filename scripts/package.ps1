# Builds a release zip and its SHA-256 file under dist\.
#   powershell -File scripts\package.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# crt-static: the exe runs on a PC without the Visual C++ runtime. The remap keeps the name of the user who
# builds it out of the exe. Separated by 0x1f, because a profile path may contain spaces.
$flags = '-Ctarget-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=~", "--remap-path-prefix=$root=litenv"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
try { cargo build --release --locked } finally { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS }
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$name = "litenv-$version-windows-x64"
$stage = Join-Path $root "dist\$name"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item target\release\litenv.exe, README.md, LICENSE, scripts\install.ps1 $stage
& (Join-Path $PSScriptRoot 'third-party.ps1') -Out (Join-Path $stage 'THIRD-PARTY-LICENSES.txt')
# The notices of the standard library ship with the toolchain that built the exe.
$sysroot = rustc --print sysroot
Copy-Item (Join-Path $sysroot 'share\doc\rust\COPYRIGHT-library.html') (Join-Path $stage 'RUST-STANDARD-LIBRARY.html')

$zip = "dist\$name.zip"
Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
# A Unix line ending: `sha256sum -c` takes a carriage return for part of the file name.
[IO.File]::WriteAllText((Join-Path $root "$zip.sha256"), "$hash  $name.zip`n")
Remove-Item $stage -Recurse -Force
"$zip`nsha256 $hash"
