# Give the QuartzOS VM Intel HD Audio (host speakers and microphone) and a
# USB 3 (xHCI) controller for webcam pass-through. The VM must be off.
# After booting: scripts\vbox-webcam.ps1 attaches the host camera.
$vbm = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
& $vbm modifyvm QuartzOS --audio-enabled on --audio-controller hda --audio-driver default --audio-in on --audio-out on
& $vbm modifyvm QuartzOS --usb-xhci on
& $vbm showvminfo QuartzOS --machinereadable | Select-String -Pattern '^(audio|audio_in|audio_out|audio_controller|xhci)='
