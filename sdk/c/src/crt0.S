/* QuartzOS C runtime entry. The kernel enters with rdi=argc, rsi=argv,
 * rdx=bootstrap handle and a 16-byte aligned stack without a return address
 * (docs/ABI.md, "Process entry"). */
    .section .text._start, "ax"
    .global _start
_start:
    and  $-16, %rsp
    call __qc_start      /* (argc, argv, bootstrap) -> never returns */
    ud2
