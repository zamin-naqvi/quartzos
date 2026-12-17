/* QuartzOS C/C++ SDK — system calls (ABI v3).
 *
 * Mirrors abi/src/lib.rs (the source of truth) and docs/ABI.md.
 * Freestanding: no host headers needed. Link with crt0.o and libquartz-c.a.
 */
#ifndef QUARTZ_H
#define QUARTZ_H

#ifdef __cplusplus
extern "C" {
#endif

typedef unsigned char      u8;
typedef unsigned short     u16;
typedef unsigned int       u32;
typedef unsigned long long u64;
typedef signed int         i32;
typedef signed long long   i64;
typedef unsigned long      size_t;
typedef long               ssize_t;
#ifndef __cplusplus
typedef _Bool              bool;
#define true  1
#define false 0
#endif
#ifndef NULL
#define NULL ((void *)0)
#endif

#define QUARTZ_ABI_VERSION 3

/* syscall numbers */
enum {
    SYS_DEBUG_LOG = 0, SYS_EXIT = 1, SYS_YIELD = 2, SYS_SLEEP_MS = 3, SYS_CLOCK_MS = 4,
    SYS_GETPID = 5, SYS_SPAWN = 6, SYS_WAIT = 7, SYS_KILL = 8, SYS_PROC_LIST = 9,
    SYS_SYS_INFO = 10, SYS_VM_MAP = 11, SYS_VM_UNMAP = 12,
    SYS_THREAD_CREATE = 13, SYS_THREAD_EXIT = 14, SYS_FUTEX_WAIT = 15, SYS_FUTEX_WAKE = 16,
    SYS_CHANNEL_CREATE = 20, SYS_CHANNEL_SEND = 21, SYS_CHANNEL_RECV = 22,
    SYS_HANDLE_CLOSE = 23, SYS_HANDLE_DUP = 24, SYS_PORT_CREATE = 25,
    SYS_PORT_CONNECT = 26, SYS_PORT_ACCEPT = 27, SYS_SHM_CREATE = 28, SYS_SHM_MAP = 29,
    SYS_OBJECT_WAIT = 30,
    SYS_FS_LIST = 40, SYS_FS_READ = 41, SYS_FS_WRITE = 42, SYS_FS_DELETE = 43, SYS_FS_MKDIR = 44,
};

/* error codes (syscalls return -code) */
enum {
    E_INVALID_ARGUMENT = 1, E_BAD_ADDRESS = 2, E_NO_MEMORY = 3, E_NOT_FOUND = 4,
    E_BAD_HANDLE = 5, E_WOULD_BLOCK = 6, E_PEER_CLOSED = 7, E_QUEUE_FULL = 8,
    E_BUFFER_TOO_SMALL = 9, E_ALREADY_EXISTS = 10, E_NOT_EXECUTABLE = 11,
    E_NO_SUCH_PROCESS = 12, E_PERMISSION_DENIED = 13, E_UNKNOWN_SYSCALL = 14,
    E_LIMIT_REACHED = 15, E_WRONG_HANDLE_TYPE = 16, E_INTERRUPTED = 17, E_TOO_LARGE = 18,
};

#define Q_NONBLOCK     1ull
#define Q_VM_WRITE     1ull
#define Q_FS_APPEND    1ull
#define Q_WAIT_FOREVER (~0ull)
#define Q_MAX_MESSAGE  4096
#define Q_MAX_THREADS  32

typedef struct {
    u32 abi_version, cores, tick_hz, process_count;
    u64 uptime_ms, mem_total, mem_free, kernel_heap_used, kernel_heap_total;
    u8  cpu_vendor[12];
    u32 display;   /* screen width << 16 | height (0 before the desktop runs) */
    u64 cpu_features;
} q_sysinfo;

typedef struct { u32 kind; i32 code; u64 fault_addr; } q_exit_status;
typedef struct { u64 len; u64 handle; } q_recv_info;

static inline i64 q_syscall(u64 n, u64 a0, u64 a1, u64 a2, u64 a3, u64 a4) {
    i64 r;
    register u64 r10 __asm__("r10") = a3;
    register u64 r8 __asm__("r8") = a4;
    __asm__ volatile("syscall"
                     : "=a"(r)
                     : "a"(n), "D"(a0), "S"(a1), "d"(a2), "r"(r10), "r"(r8)
                     : "rcx", "r11", "memory");
    return r;
}

/* Negative results are -E_* codes. */
static inline int q_is_error(i64 r) { return r < 0 && r >= -4095; }

static inline __attribute__((noreturn)) void q_exit(int code) {
    q_syscall(SYS_EXIT, (u64)(i64)code, 0, 0, 0, 0);
    for (;;) {}
}
static inline void q_yield(void) { q_syscall(SYS_YIELD, 0, 0, 0, 0, 0); }
static inline void q_sleep_ms(u64 ms) { q_syscall(SYS_SLEEP_MS, ms, 0, 0, 0, 0); }
static inline u64 q_clock_ms(void) { return (u64)q_syscall(SYS_CLOCK_MS, 0, 0, 0, 0, 0); }
static inline u64 q_getpid(void) { return (u64)q_syscall(SYS_GETPID, 0, 0, 0, 0, 0); }
static inline void q_debug_log(const char *s, size_t n) { q_syscall(SYS_DEBUG_LOG, (u64)s, n, 0, 0, 0); }
static inline i64 q_sys_info(q_sysinfo *out) { return q_syscall(SYS_SYS_INFO, (u64)out, 0, 0, 0, 0); }

/* Spawn: args are NUL-separated. handle = bootstrap handle to move (0 = none). */
static inline i64 q_spawn(const char *path, size_t plen, const char *args, size_t alen, u64 handle) {
    return q_syscall(SYS_SPAWN, (u64)path, plen, (u64)args, alen, handle);
}
static inline i64 q_wait(u64 pid, q_exit_status *st) { return q_syscall(SYS_WAIT, pid, (u64)st, 0, 0, 0); }
static inline i64 q_kill(u64 pid) { return q_syscall(SYS_KILL, pid, 0, 0, 0, 0); }

static inline i64 q_channel_create(u64 out[2]) { return q_syscall(SYS_CHANNEL_CREATE, (u64)out, 0, 0, 0, 0); }
static inline i64 q_channel_send(u64 h, const void *p, size_t n, u64 handle) {
    return q_syscall(SYS_CHANNEL_SEND, h, (u64)p, n, handle, 0);
}
static inline i64 q_channel_recv(u64 h, void *p, size_t cap, q_recv_info *info, u64 flags) {
    return q_syscall(SYS_CHANNEL_RECV, h, (u64)p, cap, (u64)info, flags);
}
static inline i64 q_handle_close(u64 h) { return q_syscall(SYS_HANDLE_CLOSE, h, 0, 0, 0, 0); }
static inline i64 q_object_wait(const u64 *hs, size_t n, u64 timeout_ms) {
    return q_syscall(SYS_OBJECT_WAIT, (u64)hs, n, timeout_ms, 0, 0);
}

/* Threads (v3). Prefer q_thread_spawn/q_thread_join from qlibc.h, which
 * manage the stack. THREAD_CREATE enters `entry` with rdi = arg and
 * rsp = stack_top (16-byte aligned, no return address). */
static inline i64 q_thread_create(u64 entry, u64 stack_top, u64 arg) {
    return q_syscall(SYS_THREAD_CREATE, entry, stack_top, arg, 0, 0);
}
static inline __attribute__((noreturn)) void q_thread_exit(int code) {
    q_syscall(SYS_THREAD_EXIT, (u64)(i64)code, 0, 0, 0, 0);
    for (;;) {}
}
/* Sleep while *addr == expected: 0 woken, 1 timeout, -E_WOULD_BLOCK if it
 * already differs. */
static inline i64 q_futex_wait(volatile u32 *addr, u32 expected, u64 timeout_ms) {
    return q_syscall(SYS_FUTEX_WAIT, (u64)addr, expected, timeout_ms, 0, 0);
}
static inline i64 q_futex_wake(volatile u32 *addr, u32 count) {
    return q_syscall(SYS_FUTEX_WAKE, (u64)addr, count, 0, 0, 0);
}

static inline i64 q_fs_read(const char *path, size_t plen, void *buf, size_t cap, u64 off) {
    return q_syscall(SYS_FS_READ, (u64)path, plen, (u64)buf, cap, off);
}
static inline i64 q_fs_delete(const char *path, size_t plen) {
    return q_syscall(SYS_FS_DELETE, (u64)path, plen, 0, 0, 0);
}
static inline i64 q_fs_write(const char *path, size_t plen, const void *data, size_t n, u64 flags) {
    return q_syscall(SYS_FS_WRITE, (u64)path, plen, (u64)data, n, flags);
}

/* ---- startup ---- */
/* argc/argv as passed by the kernel; the bootstrap handle (console) is
 * available as q_bootstrap(). */
u64 q_bootstrap(void);
const char *q_strerror(i64 err);

#ifdef __cplusplus
}
#endif
#endif
