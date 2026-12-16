# Run a repo script inside WSL Ubuntu-24.04 without PowerShell mangling `$`.
# Strips CRLF first (files are edited on Windows).
#   .\scripts\wsl.ps1 check-kernel.sh 200
#   .\scripts\wsl.ps1 build.sh
param(
    [Parameter(Mandatory = $true, Position = 0)][string]$Script,
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest
)
$repo = "/mnt/c/Users/zaman/Documents/operating_system"
$tmp = "/tmp/wsl-run-" + [IO.Path]::GetFileNameWithoutExtension($Script) + ".sh"
$argsJoined = ($Rest | ForEach-Object { "'" + ($_ -replace "'", "'\''") + "'" }) -join " "
wsl -d Ubuntu-24.04 -- bash -c "tr -d '\r' < $repo/scripts/$Script > $tmp && cd $repo && QUARTZ_REPO=$repo bash $tmp $argsJoined"
exit $LASTEXITCODE
