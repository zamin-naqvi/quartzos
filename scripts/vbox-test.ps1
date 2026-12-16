# Boot the QuartzOS VirtualBox VM from build/quartzos.iso, type a key script
# into the desktop terminal, and collect the serial log + a screenshot.
#
#   .\scripts\vbox-test.ps1 -Keys scripts\keys-shell-tour.txt -Seconds 60
#
# Key file: one item per line. Plain text is typed; {enter}, {ctrl-c},
# {wait:N} (seconds) are special. Serial output: build\vbox-serial.log
# (the VM's UART1 is routed there). Screenshot: build\vbox-shot.png.
param(
    [string]$Keys = "",
    [int]$Seconds = 60,
    [string]$Vm = "QuartzOS"
)
# VBoxManage prints progress on stderr; don't treat that as an error.
$ErrorActionPreference = "Continue"
$vbm = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$repo = Split-Path $PSScriptRoot -Parent
$log = Join-Path $repo "build\vbox-serial.log"
$shot = Join-Path $repo "build\vbox-shot.png"

$state = (& $vbm showvminfo $Vm --machinereadable | Select-String '^VMState=').ToString()
if ($state -notmatch 'poweroff|aborted') {
    & $vbm controlvm $Vm poweroff 2>&1 | Out-Null
    Start-Sleep -Seconds 3
}
Remove-Item $log -ErrorAction SilentlyContinue
& $vbm startvm $Vm --type gui | Out-Null
$t0 = Get-Date

# Wait for the desktop to come up.
$deadline = (Get-Date).AddSeconds(90)
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 500
    if ((Test-Path $log) -and (Select-String -Path $log -Pattern 'starting desktop' -Quiet)) { break }
}
Start-Sleep -Seconds 4

function Send-Enter { & $vbm controlvm $Vm keyboardputscancode 1c 9c | Out-Null; Start-Sleep -Milliseconds 150 }

if ($Keys -ne "") {
    foreach ($line in Get-Content (Join-Path $repo $Keys)) {
        if ($line -eq "") { continue }
        if ($line -eq "{enter}") { Send-Enter }
        elseif ($line -eq "{ctrl-c}") { & $vbm controlvm $Vm keyboardputscancode 1d 2e ae 9d | Out-Null; Start-Sleep -Milliseconds 150 }
        elseif ($line -match '^\{wait:(\d+(\.\d+)?)\}$') { Start-Sleep -Milliseconds ([double]$Matches[1] * 1000) }
        else { & $vbm controlvm $Vm keyboardputstring $line | Out-Null; Start-Sleep -Milliseconds 150 }
    }
}
while (((Get-Date) - $t0).TotalSeconds -lt $Seconds) { Start-Sleep -Milliseconds 500 }
& $vbm controlvm $Vm screenshotpng $shot | Out-Null
Write-Output ("vbox-test: done after {0:N0} s; log {1} lines" -f ((Get-Date) - $t0).TotalSeconds, (Get-Content $log).Count)
