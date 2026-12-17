# Install the Oracle VirtualBox Extension Pack (run elevated) and log the
# result to build\extpack-install.log. Accepts the Oracle PUEL license
# (free for personal and evaluation use) on the user's behalf; the user
# approved this.
param([string]$Pack)
$log = Join-Path (Split-Path -Parent $PSScriptRoot) "build\extpack-install.log"
$vbm = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$license = "eb31505e56e9b4d0fbca139104da41ac6f6b98f8e78968bdf01b1f3da3c4f9ae"
& $vbm extpack install --replace --accept-license=$license $Pack *> $log
"exit: $LASTEXITCODE" | Add-Content $log
& $vbm list extpacks *>> $log
