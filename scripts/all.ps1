# One script for everything: build QuartzOS, pack the apps archive (Chrome,
# FFmpeg), run ONE quick test in QEMU, print a pass/fail summary and copy the
# result onto the USB stick.
#
#   .\scripts\all.ps1            build + test + copy to the stick
#   .\scripts\all.ps1 -NoTest    build + copy (no QEMU run)
#   .\scripts\all.ps1 -NoStick   build + test only
param([switch]$NoTest, [switch]$NoStick, [string]$Stick = "E:")
$ErrorActionPreference = "Continue"  # compiler warnings go to stderr
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo
$wslRepo = "/mnt/c" + ($repo.Substring(2) -replace '\\', '/')
function Invoke-InWsl([string]$cmd) {
    wsl -d Ubuntu-24.04 -- bash -c "cd '$wslRepo' && export QUARTZ_REPO='$wslRepo' && $cmd"
    if ($LASTEXITCODE -ne 0) { throw "failed: $cmd" }
}
$t0 = Get-Date
Write-Host "== 1/4 build" -ForegroundColor Cyan
& "$repo\scripts\wsl.ps1" build.sh *> "$repo\build\all-build.txt"
if (Select-String -Path "$repo\build\all-build.txt" -Pattern '^error' -Quiet) {
    Select-String -Path "$repo\build\all-build.txt" -Pattern '^error' -Context 0,8 | Select-Object -First 3 | ForEach-Object { $_.Line; $_.Context.PostContext }
    throw "build failed (build\all-build.txt)"
}
Write-Host "== 2/4 apps archive (Chrome, FFmpeg)" -ForegroundColor Cyan
Invoke-InWsl "tr -d '\r' < scripts/fetch-chrome.sh > /tmp/fc.sh && bash /tmp/fc.sh | tail -2 && tr -d '\r' < scripts/make-apps-disk.sh > /tmp/mad.sh && bash /tmp/mad.sh"
if (-not $NoTest) {
    Write-Host "== 3/4 one test run in QEMU (about 4 minutes)" -ForegroundColor Cyan
    wsl -d Ubuntu-24.04 -- pkill -f qemu-system 2>$null
    Invoke-InWsl "tr -d '\r' < scripts/qemu-test.sh > /tmp/q.sh && MEM=4096M NET=1 BOOTDISK=build/disk-apps.img timeout 800 bash /tmp/q.sh 420 @scripts/keys-smoke.txt > /tmp/q.out 2>&1 || true"
    $log = Get-Content "$repo\build\serial.log" -Raw
    $checks = [ordered]@{
        "boots to the desktop"      = 'QuartzOS shell - pid'
        "shell"                     = 'SMOKE-SHELL-OK'
        "Linux programs"            = 'Linux quartz'
        "HTTPS download"            = 'HTTP 200: saved'
        "Wi-Fi command"             = 'Wi-Fi card|wifi:'
        "FFmpeg probes video"       = 'duration=8'
        "FFmpeg decodes video"      = '230400 /home/frame.raw'
        "Chrome renders a page"     = 'chrome.jpeg'
        "Chrome app shows a page"   = 'chrome: frame'
        "no kernel panic"           = '^(?!.*PANIC)'
    }
    $fail = 0
    foreach ($k in $checks.Keys) {
        $ok = if ($k -eq "no kernel panic") { -not ($log -match 'PANIC') } else { $log -match $checks[$k] }
        if ($ok) { Write-Host ("  PASS  " + $k) -ForegroundColor Green } else { Write-Host ("  FAIL  " + $k) -ForegroundColor Red; $fail++ }
    }
    Write-Host "  ($fail failed; full log: build\serial.log)"
    if (-not ($log -match 'QuartzOS shell - pid') -or ($log -match 'PANIC')) {
        Write-Host "  the test system did not boot cleanly: NOT copying to the stick" -ForegroundColor Red
        $NoStick = $true
    }
}
if (-not $NoStick) {
    Write-Host "== 4/4 USB stick ($Stick)" -ForegroundColor Cyan
    if (-not (Test-Path "$Stick\EFI\BOOT\BOOTX64.EFI")) {
        Write-Host "  stick not found at $Stick (plug it in and run: .\scripts\all.ps1 -NoTest)" -ForegroundColor Yellow
    } else {
        Copy-Item build\esp\* build\usb-esp -Recurse -Force
        New-Item -ItemType Directory -Force "$Stick\QUARTZOS" | Out-Null
        $files = @(@("build\usb-esp\EFI\BOOT\BOOTX64.EFI", "$Stick\EFI\BOOT\BOOTX64.EFI"), @("build\usb-esp\kernel.elf", "$Stick\kernel.elf"), @("build\usb-esp\QUARTZOS.LIVE", "$Stick\QUARTZOS.LIVE"), @("build\apps.tar", "$Stick\QUARTZOS\APPS.TAR"))
        foreach ($f in $files) {
            Copy-Item $f[0] $f[1] -Force
            $same = (Get-FileHash $f[0]).Hash -eq (Get-FileHash $f[1]).Hash
            Write-Host ("  " + $(if ($same) { "ok  " } else { "BAD " }) + $f[1])
        }
    }
}
Write-Host ("done in {0:N0} min" -f ((Get-Date) - $t0).TotalMinutes) -ForegroundColor Cyan
