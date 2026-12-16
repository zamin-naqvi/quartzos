# Testing

Every subsystem has a test that runs on a booted system, in both QEMU and the
VirtualBox VM. Results are read from the serial port, so runs are scriptable.

## Layers

1. **Kernel boot self-tests** (every boot, results on serial):
   - PMM: 2,000,000 alloc/free cycles, no leak; contiguous allocation.
   - VMM: map / write / translate / protect / unmap.
   - Heap: `Vec`/`Box`/`String`, 1 MiB allocation, reuse.
   - `#BP` is caught and execution continues.
   - Boot image indexed (lists every file).
   - ELF loader accepts a real program and rejects: non-ELF data, a truncated
     file, ELFCLASS32, a segment in kernel space, a W+X segment.
   - IPC: send/recv, `WouldBlock`, `BufferTooSmall`, `QueueFull`, `TooLarge`,
     refusing to send an endpoint through itself, messages still readable after
     the sender closes, then `PeerClosed`; ports (duplicate names refused, name
     released on close); shared memory sizing and freeing.
   - Address spaces: 64 mappings, double-map, W+X and kernel-half requests
     refused, cross-page writes, unmap, shared-memory mapping, and every frame
     returned on destruction.

   Any failure panics the kernel with the reason, so a passing boot means all
   of them passed.

2. **`selftest`** (user program; type `test` in the terminal): 97 checks.
   - *System calls:* ABI version, sleep accuracy, unknown syscall, kernel / null
     / unmapped / overflowing / read-only pointers rejected, bogus handles.
   - *Memory:* `VM_MAP` zeroed and writable, unmap, refused mappings into
     kernel space or over program code, refused unmapping of code, heap growth
     to 8 MB, oversized request refused.
   - *Isolation:* 11 deliberate crashes in a child process (`fault` modes: null,
     kernel read, kernel write, write to code, `cli`, `mov cr3`, `int 0x80`,
     `in` from a port, `ud2`, divide by zero, stack overflow). Each must end the
     child with the expected exception vector while the kernel and the test
     keep running.
   - *IPC:* channel semantics, 200 round trips with a child, shared memory
     handed to a child with writes visible both ways, a named-port service in a
     separate program, unknown and invalid port names, a failed send keeping
     its handle, the 256-handle limit and handle reuse.
   - *Processes:* argv and exit codes, child output, missing program and
     non-ELF errors, three CPU-bound processes running concurrently
     (overlapping time ranges), killing a running child, kill/wait permission
     checks, and 20 spawn/exit cycles with **zero** physical frames leaked.
   - *ABI v2:* OBJECT_WAIT timeout / readiness index / peer close / bad
     arguments; `home/` mkdir, write, append, read, list, recursive delete,
     writes outside `home/`, path traversal and missing folders refused;
     window protocol create + settings + close, undersized buffers refused.
   - *ABI v3:* `TIME_NOW` validity and bad pointer, `CPU_TIMES`
     consistency; spawn + join; 8 threads x 5000 locked increments; 4 threads
     allocating at once; a Condvar producer/consumer; futex `WouldBlock`,
     timeout, unaligned and unmapped addresses, wake-one then wake-all;
     invalid `THREAD_CREATE` arguments; the 32-thread limit and the thread
     count in `PROC_LIST`; 40 thread lifetimes leaving no stack mapped; a
     process ending when `main` returns with threads alive, the last
     `THREAD_EXIT` setting the exit code, a fault in a second thread killing
     the process, `KILL` of a 5-thread process, and no memory leaked by it.
   - *Other languages:* the C program (argv, exit code, printf, heap, files),
     the C++ program (classes, virtual calls, templates, lambdas, global
     constructors) and the C threads program (mutex counter, condition
     variable queue).

3. **GUI apps** (QEMU, mouse-driven): `scripts/keys-gui.txt` opens Files,
   Settings and Notes from the dock and types into Notes;
   `keys-settings.txt` changes the accent and cursor theme live;
   `keys-files.txt` exercises the shell file commands and the wheel;
   `keys-apps.txt` opens Calculator (types `12+30*2=`, expects 84), Clock
   and Monitor.

4. **Storage and power** (QEMU and VirtualBox): `keys-persist-1.txt` writes a
   file with the shell, `keys-persist-2.txt` boots again and reads it back;
   `keys-shutdown.txt` writes a file and runs `shutdown` (the VM must end up
   powered off); `keys-restart.txt` reads that file and runs `restart` (the
   serial log shows a second boot); `keys-cc.txt` toggles Do Not Disturb and
   restarts from the Control Center (arm, then confirm). QEMU gets a 64 MiB
   `build/home.img` data disk automatically (`HOME_IMG=none` to boot
   without); the VirtualBox VM gets `build/home.vdi` from
   `scripts/vbox-attach-home.ps1`. The boot disk, which has a partition table,
   is detected and never written.
5. **Interactive shell tour** (`scripts/keys-shell-tour.txt`): every built-in,
   a program crash reported in the shell, background jobs, `ps`, an IPC client
   and server, Ctrl-C on a foreground program, an unknown command, `exit` and
   restarting the shell from the terminal.

## Running

From Windows PowerShell in the repo root:

```powershell
.\scripts\wsl.ps1 build.sh                                   # build everything
.\scripts\vbox-test.ps1 -Keys scripts\keys-selftest.txt -Seconds 50
.\scripts\vbox-test.ps1 -Keys scripts\keys-shell-tour.txt -Seconds 80
.\scripts\vbox-test.ps1 -Keys scripts\keys-soak.txt -Seconds 75   # suite x3
.\scripts\wsl.ps1 qemu-test.sh 60 '@scripts/keys-selftest.txt'    # same in QEMU
```

- VirtualBox: the VM's serial port writes `build\vbox-serial.log`; a screenshot
  goes to `build\vbox-shot.png`.
- QEMU: `build/serial.log` and `build/qemu-shot.png`. Key files may contain
  `{click:x,y}` and `{shot:name}` for mouse tests (QEMU only; VirtualBox has no
  mouse injection from the command line).
- The terminal mirrors every finished line to serial as `[tty] ...`, and
  `selftest` logs `selftest: PASS|FAIL <name>` and a `SUMMARY` line.

Useful filters:

```powershell
Select-String build\vbox-serial.log -Pattern 'selftest: (FAIL|SUMMARY)|PANIC|EXCEPTION'
Select-String build\vbox-serial.log -Pattern '^\[tty\]'
Select-String build\vbox-serial.log -Pattern '^\[perf\]'   # desktop loop rate and redraw cost
```

## Latest results

VirtualBox 7.2 (4 vCPU, 1 GiB) and QEMU/KVM (q35, 4 vCPU, 1 GiB):

- All kernel boot self-tests pass.
- `selftest`: 97 passed, 0 failed, in both. Three consecutive runs in one boot
  (soak) also pass.
- Shell tour: every command behaves as documented.
- Desktop under load (three CPU-bound processes): the desktop loop keeps
  running and drawing; redraws slow while all three compete for the single
  scheduling CPU.

## Known gaps in testing

- No automated mouse-driven UI test in VirtualBox (QEMU only).
- No fuzzing of the syscall interface yet; the pointer and argument checks are
  covered by targeted cases only.
- Real-hardware boots are untested for user mode.
