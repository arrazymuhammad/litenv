# Copies litenv.exe into your user folder and adds it to your user PATH. No administrator needed.
#   powershell -ExecutionPolicy Bypass -File install.ps1
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall
param(
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\LitEnv'),
    [switch]$NoPath,
    [switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $Destination 'litenv.exe'

# Read and write the raw value, so entries like %USERPROFILE%\bin stay unexpanded.
function Set-LitEnvPath([bool]$Add) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $old = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $parts = @($old -split ';' | Where-Object { $_ -and $_.TrimEnd('\') -ne $Destination.TrimEnd('\') })
        if ($Add) { $parts += $Destination }
        $new = $parts -join ';'
        if ($new -ne $old) {
            $kind = if ($old) { $key.GetValueKind('Path') } else { 'ExpandString' }
            $key.SetValue('Path', $new, $kind)
            'Updated your PATH. Open a new terminal.'
        }
    } finally { $key.Close() }
}

if ($Uninstall) {
    if (Test-Path $exe) { Remove-Item $exe -Force; "Removed $exe" }
    if (-not $NoPath) { Set-LitEnvPath $false }
    'Your LitEnv home (%USERPROFILE%\.litenv) was not touched; run "litenv purge" before uninstalling to remove it.'
    return
}

$source = Join-Path $PSScriptRoot 'litenv.exe'
if (-not (Test-Path $source)) { throw "litenv.exe is not next to this script ($PSScriptRoot)" }
New-Item -ItemType Directory -Force $Destination | Out-Null
Copy-Item $source $exe -Force
"Installed $exe"
if (-not $NoPath) { Set-LitEnvPath $true }
