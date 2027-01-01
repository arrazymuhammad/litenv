# Copies litenv.exe into your user folder and adds it to your user PATH. No administrator needed.
#   powershell -ExecutionPolicy Bypass -File install.ps1
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall
# -NoPhpPath: do not make `php` and `composer` work in every terminal (`litenv path enable` does it later).
# -NoSkill: do not write the LitEnv skill into the folders of your AI agents.
param(
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\LitEnv'),
    [switch]$NoPath,
    [switch]$NoSkill,
    [switch]$NoPhpPath,
    [switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
# A relative folder would end up on PATH as it is and only work from here.
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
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
            # Tells Explorer to reload the environment; without it new terminals keep the old PATH until
            # the next login. Removing a variable that does not exist does nothing else.
            [Environment]::SetEnvironmentVariable('LITENV_REFRESH', $null, 'User')
            'Updated your PATH. Open a new terminal.'
        }
    } finally { $key.Close() }
}

if ($Uninstall) {
    # First, so that nothing below can leave a PATH entry behind.
    if (-not $NoPath) { Set-LitEnvPath $false }
    if (Test-Path $exe) {
        if (-not $NoPath) { & $exe path disable | Out-Null }
        # The tray and the page run from the file. A litenv too old or broken for this still goes.
        & $exe skill remove
        & $exe tray --stop
        & $exe ui --stop
        try {
            Remove-Item $exe -Force
            "Removed $exe"
        } catch {
            # Running programs (a site's watcher, an AI agent) lock it against deleting, not against renaming.
            Move-Item $exe "$exe.$PID.old" -Force
            "litenv is still running, so the file was renamed to $exe.$PID.old. Delete $Destination after closing it (``litenv down --all``, your AI agents)."
        }
    }
    'Your LitEnv home (%USERPROFILE%\.litenv) was not touched; run "litenv purge" before uninstalling to remove it.'
    return
}

$source = Join-Path $PSScriptRoot 'litenv.exe'
if (-not (Test-Path $source)) { throw "litenv.exe is not next to this script ($PSScriptRoot)" }
New-Item -ItemType Directory -Force $Destination | Out-Null
# A running litenv (tray, ui, an MCP client) locks the file against writing, not against renaming.
# What an earlier install set aside goes away once nothing runs from it any more.
Get-ChildItem $Destination -Filter 'litenv.exe*.old' | Remove-Item -Force -ErrorAction SilentlyContinue
$old = "$exe.old"
if (Test-Path $old) { $old = "$exe.$PID.old" }
if (Test-Path $exe) { Move-Item $exe $old -Force }
Copy-Item $source $exe -Force
Remove-Item $old -Force -ErrorAction SilentlyContinue
"Installed $exe"
if (-not $NoSkill) { & $exe skill install }
if (-not $NoPath) { Set-LitEnvPath $true }
# At the end of PATH: a PHP that is there already stays the one that runs, and `litenv path` says so.
if ($NoPath -or $NoPhpPath) { & $exe path enable --refresh | Out-Null }
else { & $exe path enable --last }
# PHP 8.4 for Windows is built with Visual C++ 14.44; an older runtime stops `litenv up` later.
$dll = Get-Item (Join-Path $env:windir 'System32\vcruntime140.dll') -ErrorAction SilentlyContinue
if (-not $dll -or [version]('{0}.{1}' -f $dll.VersionInfo.FileMajorPart, $dll.VersionInfo.FileMinorPart) -lt [version]'14.44') {
    Write-Warning 'PHP needs a newer Microsoft Visual C++ runtime than this PC has. Install it before `litenv up`: https://aka.ms/vc14/vc_redist.x64.exe'
}
