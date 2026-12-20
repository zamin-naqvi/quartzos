# Repair the QuartzOS install on the internal disk (run elevated).
#  1. The firmware's "QuartzOS" boot entry starts the OLD boot partition
#     (256 MiB): put the new loader there.
#  2. The newer QuartzOS boot partition (937 MiB) keeps the apps
#     (Chrome, FFmpeg); refresh APPS.TAR on it. The loader finds it there.
#  3. The home partition is missing: create it in the free space right after
#     the QuartzOS partitions (QuartzOS formats it at the next start).
# Nothing outside these QuartzOS areas is written. No firmware (NVRAM) writes.
$ErrorActionPreference = "Stop"
$repo = "C:\Users\zaman\Documents\operating_system"
$log = "$repo\build\fix-install.log"
"started $(Get-Date)" | Out-File $log
function Say($m) { $m | Out-File $log -Append; Write-Host $m }
function Invoke-Dp([string[]]$lines) {
    $f = "$repo\build\dp.txt"
    $lines | Out-File $f -Encoding ascii
    $o = diskpart /s $f 2>&1 | Out-String
    $o | Out-File $log -Append
    if ($LASTEXITCODE -ne 0) { throw "diskpart failed: $o" }
}
try {
    $d = Get-Disk -Number 0
    if ($d.FriendlyName -notmatch 'SAMSUNG MZALQ512') { throw "disk 0 is not the Samsung NVMe ($($d.FriendlyName))" }
    $p5 = Get-Partition -DiskNumber 0 -PartitionNumber 5
    $p8 = Get-Partition -DiskNumber 0 -PartitionNumber 8
    if ($p5.Guid -ne '{8e83a38e-424d-48d5-98c2-1b8c5f0a9d3c}' -or $p5.Offset -ne 72888MB -or $p5.Size -ne 256MB) { throw "partition 5 is not the old QuartzOS boot partition" }
    if ($p8.Guid -ne '{56e2b4c8-5315-4f76-b451-d20fbea71d6b}' -or $p8.Offset -ne 73144MB) { throw "partition 8 is not the new QuartzOS boot partition" }
    $homeStart = $p8.Offset + $p8.Size
    $next = Get-Partition -DiskNumber 0 | Where-Object { $_.Offset -ge $homeStart } | Sort-Object Offset | Select-Object -First 1
    $free = $next.Offset - $homeStart
    Say "free space after QuartzOS: $([math]::Round($free/1GB,1)) GB (up to partition $($next.PartitionNumber))"
    if ($free -lt 1GB) { throw "no free space after the QuartzOS partitions" }

    # 1. new loader on the old boot partition
    Invoke-Dp @("select disk 0", "select partition 5", "assign letter=Q")
    try {
        if (-not (Test-Path "Q:\EFI\BOOT\BOOTX64.EFI")) { throw "Q: has no \EFI\BOOT\BOOTX64.EFI" }
        Copy-Item "$repo\build\esp\EFI\BOOT\BOOTX64.EFI" "Q:\EFI\BOOT\BOOTX64.EFI" -Force
        $ok = (Get-FileHash "$repo\build\esp\EFI\BOOT\BOOTX64.EFI").Hash -eq (Get-FileHash "Q:\EFI\BOOT\BOOTX64.EFI").Hash
        Say "1. new loader on partition 5: $(if ($ok) {'ok'} else {'MISMATCH'})"
        if (Test-Path "Q:\QUARTZOS.LIVE") { Remove-Item "Q:\QUARTZOS.LIVE" -Force }
    } finally {
        Invoke-Dp @("select disk 0", "select partition 5", "remove letter=Q")
    }
    # 2. apps on the second boot partition
    Invoke-Dp @("select disk 0", "select partition 8", "assign letter=R")
    try {
        New-Item -ItemType Directory -Force "R:\QUARTZOS" | Out-Null
        Copy-Item "$repo\build\apps.tar" "R:\QUARTZOS\APPS.TAR" -Force
        $ok = (Get-FileHash "$repo\build\apps.tar").Hash -eq (Get-FileHash "R:\QUARTZOS\APPS.TAR").Hash
        Say "2. apps on partition 8: $(if ($ok) {'ok'} else {'MISMATCH'})"
        if (Test-Path "R:\QUARTZOS.LIVE") { Remove-Item "R:\QUARTZOS.LIVE" -Force }
    } finally {
        Invoke-Dp @("select disk 0", "select partition 8", "remove letter=R")
    }
    # 3. home partition in the free space (QuartzOS home type)
    $kb = [int64]($homeStart / 1KB)
    Invoke-Dp @("select disk 0", "create partition primary offset=$kb id=51a27205-3d0a-4f2e-9c62-0e5b7a1d4c33")
    $h = Get-Partition -DiskNumber 0 | Where-Object { $_.GptType -eq '{51a27205-3d0a-4f2e-9c62-0e5b7a1d4c33}' }
    Say "3. home partition: $(if ($h) { "ok, $([math]::Round($h.Size/1GB,1)) GB at $($h.Offset/1MB) MiB" } else {'NOT CREATED'})"
    Say "done"
} catch {
    Say "ERROR: $_"
}
