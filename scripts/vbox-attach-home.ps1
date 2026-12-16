# Create build\home.vdi (128 MiB, dynamic) if missing and attach it to the
# QuartzOS VM's SATA controller, slot 1, as the data disk for home/.
# The VM must be powered off.
$ErrorActionPreference = "Stop"
$vbm = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$repo = Split-Path -Parent $PSScriptRoot
$hd = Join-Path $repo "build\home.vdi"
if (-not (Test-Path $hd)) {
    & $vbm createmedium disk --filename $hd --size 128 --format VDI | Out-Null
}
$slot = 1
& $vbm storageattach QuartzOS --storagectl SATA --port $slot --device 0 --type hdd --medium $hd
& $vbm showvminfo QuartzOS --machinereadable | Select-String "SATA-$slot-0"
