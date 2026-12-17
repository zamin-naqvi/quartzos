# Attach (or detach with -Detach) the host webcam to the running QuartzOS VM.
# VirtualBox presents it as a USB video class (UVC) camera on the VM's USB
# controller. Needs the Oracle Extension Pack.
param([switch]$Detach, [string]$Camera = ".1")
$vbm = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
if ($Detach) {
    & $vbm controlvm QuartzOS webcam detach $Camera
} else {
    & $vbm controlvm QuartzOS webcam attach $Camera
}
& $vbm controlvm QuartzOS webcam list
