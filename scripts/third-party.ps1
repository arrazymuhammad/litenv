# Writes the license notices of everything that is compiled into litenv.exe: the Rust crates and the C code
# some of them carry. The texts come from the crate sources cargo has already downloaded for the build.
#   powershell -File scripts\third-party.ps1 [-Out <file>]
param([string]$Out = 'dist/THIRD-PARTY-LICENSES.txt', [string]$Target = 'x86_64-pc-windows-msvc')
$ErrorActionPreference = 'Stop'
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
Set-Location (Split-Path -Parent $PSScriptRoot)
$target = $Target

# Normal dependencies only: build scripts, proc macros and test crates do not end up in the exe.
$lines = cargo tree --locked --target $target -e 'normal,no-proc-macro' --prefix none --format '{p}'
if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed' }
$linked = @{}
foreach ($line in $lines) {
    # "name v1.2.3", sometimes followed by " (*)" for a crate listed before.
    $name, $version = ($line -split ' ')[0, 1]
    if ($name -and $name -ne 'litenv') { $linked["$name $($version.TrimStart('v'))"] = $true }
}

$json = cargo metadata --locked --format-version 1 --filter-platform $target
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$packages = @(($json | ConvertFrom-Json).packages |
    Where-Object { $linked.ContainsKey("$($_.name) $($_.version)") } | Sort-Object name, version)
if ($packages.Count -ne $linked.Count) { throw "cargo tree lists $($linked.Count) crates, metadata matches $($packages.Count)" }

# License files that sit below the crate root and belong to code that is compiled in.
$nested = @{ 'ring' = 'third_party/fiat/LICENSE'; 'zstd-sys' = 'zstd/LICENSE' }

$index = @()
$texts = [ordered]@{}
foreach ($p in $packages) {
    $id = "$($p.name) $($p.version)"
    $dir = Split-Path -Parent $p.manifest_path
    $files = @(Get-ChildItem $dir -File | Where-Object Name -match '^(licen[sc]e|copying|copyright|notice|unlicense)' |
        Sort-Object Name | ForEach-Object Name)
    if ($nested.ContainsKey($p.name)) { $files += $nested[$p.name] }
    if (-not $files) { throw "$id has no license file; add its text here before releasing" }
    # The link also covers MPL-2.0 (option-ext), which asks where the source can be had.
    $index += "$id | $($p.license) | https://crates.io/crates/$($p.name)/$($p.version)"
    foreach ($f in $files) {
        $text = [IO.File]::ReadAllText((Join-Path $dir $f)).Replace("`r`n", "`n").Trim()
        if (-not $texts.Contains($text)) { $texts[$text] = @() }
        $texts[$text] += "$id ($($f.Replace('\', '/')))"
    }
}

$rule = '=' * 78
$body = @(
    'Third-party software in litenv'
    ''
    'The Rust standard library is covered in RUST-STANDARD-LIBRARY.html, next to this file.'
    'Crate | license | source'
    ''
    $index
)
foreach ($entry in $texts.GetEnumerator()) {
    $body += '', $rule, ($entry.Value -join "`n"), $rule, '', $entry.Key
}

New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
[IO.File]::WriteAllText($Out, ($body -join "`n") + "`n")
"$Out ($($packages.Count) crates)"
