# Make a USB stick boot QuartzOS on a UEFI PC.
# ERASES the stick: GPT, a 1 GB FAT32 boot partition (\EFI\BOOT\BOOTX64.EFI + kernel.elf)
# and a QuartzOS home partition (type 51A27205-...; QuartzOS formats it on first boot
# and keeps home/ there).
# Usage (elevated): powershell -File scripts\make-usb.ps1 -Disk 1 [-Source build\usb-esp] [-Log file]
param(
    [Parameter(Mandatory = $true)][int]$Disk,
    [string]$Source = "$PSScriptRoot\..\build\usb-esp",
    [string]$Log = "$PSScriptRoot\..\build\make-usb.log",
    [int]$HomeMB = 512
)
$ErrorActionPreference = 'Stop'
function Say($m) { $m | Tee-Object -FilePath $Log -Append }
Remove-Item $Log -ErrorAction SilentlyContinue
try {
    $d = Get-Disk -Number $Disk
    Say "disk $Disk : $($d.FriendlyName), $($d.BusType), $([math]::Round($d.Size/1GB,1)) GB"
    # Safety: only a removable USB disk that is not the boot/system disk.
    if ($d.BusType -ne 'USB') { throw "disk $Disk is not a USB disk; refusing" }
    if ($d.IsBoot -or $d.IsSystem) { throw "disk $Disk is a boot/system disk; refusing" }
    if ($d.Size -gt 128GB) { throw "disk $Disk is larger than 128 GB; refusing" }
    $src = (Resolve-Path $Source).Path
    if (-not (Test-Path "$src\EFI\BOOT\BOOTX64.EFI") -or -not (Test-Path "$src\kernel.elf")) { throw "boot files missing in $src" }

    if ($d.IsReadOnly) { Set-Disk -Number $Disk -IsReadOnly $false }
    if ($d.IsOffline) { Set-Disk -Number $Disk -IsOffline $false }
    if ($d.PartitionStyle -ne 'RAW') {
        Say "erasing..."
        Clear-Disk -Number $Disk -RemoveData -RemoveOEM -Confirm:$false
    }
    $d = Get-Disk -Number $Disk
    if ($d.PartitionStyle -eq 'RAW') {
        Initialize-Disk -Number $Disk -PartitionStyle GPT
    } elseif ($d.PartitionStyle -ne 'GPT') {
        Set-Disk -Number $Disk -PartitionStyle GPT
    }
    # anything Windows re-created after the wipe goes too
    Get-Partition -DiskNumber $Disk -ErrorAction SilentlyContinue | Remove-Partition -Confirm:$false -ErrorAction SilentlyContinue
    $p = New-Partition -DiskNumber $Disk -Size 1GB -AssignDriveLetter
    Start-Sleep 2
    $v = Format-Volume -Partition $p -FileSystem FAT32 -NewFileSystemLabel 'QUARTZOS' -Confirm:$false -Force
    $p = Get-Partition -DiskNumber $Disk -PartitionNumber $p.PartitionNumber
    $letter = $p.DriveLetter
    if (-not $letter) { throw "no drive letter was assigned" }
    Say "formatted FAT32 as ${letter}:"
    # home/ partition: QuartzOS's own type, no drive letter, no file system
    $hp = New-Partition -DiskNumber $Disk -Size ($HomeMB * 1MB) -GptType '{51a27205-3d0a-4f2e-9c62-0e5b7a1d4c33}'
    Say "QuartzOS home partition: $([math]::Round($hp.Size / 1MB)) MB"
    New-Item -ItemType Directory -Force "${letter}:\EFI\BOOT" | Out-Null
    Copy-Item "$src\EFI\BOOT\BOOTX64.EFI" "${letter}:\EFI\BOOT\BOOTX64.EFI" -Force
    Copy-Item "$src\kernel.elf" "${letter}:\kernel.elf" -Force
    Set-Content -Path "${letter}:\QUARTZOS.LIVE" -Value "QuartzOS live medium"
    foreach ($f in @('EFI\BOOT\BOOTX64.EFI', 'kernel.elf')) {
        $a = (Get-FileHash "$src\$f").Hash; $b = (Get-FileHash "${letter}:\$f").Hash
        if ($a -ne $b) { throw "verify failed for $f" }
        Say "copied + verified $f"
    }
    Write-VolumeCache -DriveLetter $letter
    Say "DONE: ${letter}: is a bootable QuartzOS stick"
} catch {
    Say "FAILED: $($_.Exception.Message)"
    exit 1
}
