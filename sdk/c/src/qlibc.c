/* QuartzOS minimal C library implementation. */
#include "qlibc.h"

/* ------------------------------------------------------------ startup */

static u64 g_bootstrap;
u64 q_bootstrap(void) { return g_bootstrap; }

/* C programs define main; C++ programs compiled -ffreestanding get the
 * mangled name _Z4mainiPPc. Both are weak so either one links. */
extern int main(int argc, char **argv) __attribute__((weak));
extern int _Z4mainiPPc(int argc, char **argv) __attribute__((weak));
typedef void (*ctor_fn)(void);
extern ctor_fn __init_array_start[] __attribute__((weak));
extern ctor_fn __init_array_end[] __attribute__((weak));

__attribute__((noreturn)) void __qc_start(int argc, char **argv, u64 boot) {
    g_bootstrap = boot;
    /* C++ global constructors */
    if (__init_array_start && __init_array_end)
        for (ctor_fn *f = __init_array_start; f < __init_array_end; f++) (*f)();
    int r = main ? main(argc, argv) : _Z4mainiPPc ? _Z4mainiPPc(argc, argv) : 127;
    exit(r);
}

/* ------------------------------------------------------------ strings */

void *memcpy(void *d, const void *s, size_t n) {
    u8 *dp = (u8 *)d; const u8 *sp = (const u8 *)s;
    while (n--) *dp++ = *sp++;
    return d;
}
void *memmove(void *d, const void *s, size_t n) {
    u8 *dp = (u8 *)d; const u8 *sp = (const u8 *)s;
    if (dp < sp) { while (n--) *dp++ = *sp++; }
    else { dp += n; sp += n; while (n--) *--dp = *--sp; }
    return d;
}
void *memset(void *d, int c, size_t n) {
    u8 *dp = (u8 *)d;
    while (n--) *dp++ = (u8)c;
    return d;
}
int memcmp(const void *a, const void *b, size_t n) {
    const u8 *x = (const u8 *)a, *y = (const u8 *)b;
    for (; n; n--, x++, y++) if (*x != *y) return *x - *y;
    return 0;
}
size_t strlen(const char *s) { size_t n = 0; while (s[n]) n++; return n; }
int strcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (u8)*a - (u8)*b;
}
int strncmp(const char *a, const char *b, size_t n) {
    for (; n; n--, a++, b++) { if (*a != *b || !*a) return (u8)*a - (u8)*b; }
    return 0;
}
char *strcpy(char *d, const char *s) { char *r = d; while ((*d++ = *s++)) {} return r; }
char *strncpy(char *d, const char *s, size_t n) {
    size_t i = 0;
    for (; i < n && s[i]; i++) d[i] = s[i];
    for (; i < n; i++) d[i] = 0;
    return d;
}
char *strchr(const char *s, int c) {
    for (; *s; s++) if (*s == (char)c) return (char *)s;
    return c ? NULL : (char *)s;
}
char *strdup(const char *s) {
    size_t n = strlen(s) + 1;
    char *p = (char *)malloc(n);
    if (p) memcpy(p, s, n);
    return p;
}
long strtol(const char *s, char **end, int base) {
    while (*s == ' ' || *s == '\t') s++;
    int neg = 0;
    if (*s == '-' || *s == '+') neg = *s++ == '-';
    if ((base == 0 || base == 16) && s[0] == '0' && (s[1] == 'x' || s[1] == 'X')) { s += 2; base = 16; }
    if (base == 0) base = 10;
    long v = 0;
    for (;; s++) {
        int d = (*s >= '0' && *s <= '9') ? *s - '0'
              : (*s >= 'a' && *s <= 'z') ? *s - 'a' + 10
              : (*s >= 'A' && *s <= 'Z') ? *s - 'A' + 10 : 99;
        if (d >= base) break;
        v = v * base + d;
    }
    if (end) *end = (char *)s;
    return neg ? -v : v;
}
int atoi(const char *s) { return (int)strtol(s, NULL, 10); }

const char *q_strerror(i64 e) {
    static const char *names[] = {"ok", "invalid argument", "bad address", "out of memory", "not found",
        "bad handle", "would block", "peer closed", "queue full", "buffer too small", "already exists",
        "not an executable", "no such process", "permission denied", "unknown syscall", "limit reached",
        "wrong handle type", "interrupted", "too large"};
    i64 c = e < 0 ? -e : e;
    return c < (i64)(sizeof(names) / sizeof(names[0])) ? names[c] : "unknown error";
}

/* --------------------------------------------------------------- heap
 * First-fit free list over chunks from VM_MAP. Each block has a 16-byte
 * header (size incl. header, free flag). Adjacent free blocks inside one
 * chunk are merged on free. */

typedef struct block { size_t size; struct block *next; } block;
#define HDR ((size_t)16)
static block *free_list;

static void add_chunk(size_t need) {
    size_t sz = need + HDR < 256 * 1024 ? 256 * 1024 : ((need + HDR + 4095) & ~(size_t)4095);
    i64 r = q_syscall(SYS_VM_MAP, 0, sz, Q_VM_WRITE, 0, 0);
    if (q_is_error(r)) return;
    block *b = (block *)(u64)r;
    b->size = sz;
    b->next = free_list;
    free_list = b;
}

void *malloc(size_t n) {
    if (n == 0) n = 1;
    n = (n + 15) & ~(size_t)15;
    for (int attempt = 0; attempt < 2; attempt++) {
        block **pp = &free_list;
        for (block *b = free_list; b; pp = &b->next, b = b->next) {
            if (b->size >= n + HDR) {
                if (b->size >= n + HDR + 64) { /* split */
                    block *rest = (block *)((u8 *)b + n + HDR);
                    rest->size = b->size - n - HDR;
                    rest->next = b->next;
                    *pp = rest;
                    b->size = n + HDR;
                } else {
                    *pp = b->next;
                }
                return (u8 *)b + HDR;
            }
        }
        add_chunk(n);
    }
    return NULL;
}

void free(void *p) {
    if (!p) return;
    block *b = (block *)((u8 *)p - HDR);
    /* keep the list address-ordered and merge neighbours */
    block **pp = &free_list;
    while (*pp && *pp < b) pp = &(*pp)->next;
    b->next = *pp;
    *pp = b;
    if (b->next && (u8 *)b + b->size == (u8 *)b->next) { b->size += b->next->size; b->next = b->next->next; }
    block *prev = free_list;
    if (prev != b) {
        while (prev && prev->next != b) prev = prev->next;
        if (prev && (u8 *)prev + prev->size == (u8 *)b) { prev->size += b->size; prev->next = b->next; }
    }
}

void *calloc(size_t n, size_t size) {
    size_t t = n * size;
    if (size && t / size != n) return NULL;
    void *p = malloc(t);
    if (p) memset(p, 0, t);
    return p;
}

void *realloc(void *p, size_t n) {
    if (!p) return malloc(n);
    block *b = (block *)((u8 *)p - HDR);
    size_t old = b->size - HDR;
    if (n <= old) return p;
    void *q = malloc(n);
    if (q) { memcpy(q, p, old); free(p); }
    return q;
}

/* ------------------------------------------------------------- output */

static char obuf[1024];
static size_t olen;

void fflush_console(void) {
    if (!olen) return;
    if (g_bootstrap) {
        for (int tries = 0; tries < 1000; tries++) {
            i64 r = q_channel_send(g_bootstrap, obuf, olen, 0);
            if (r != -E_QUEUE_FULL) break;
            q_sleep_ms(1);
        }
    } else {
        q_debug_log(obuf, olen);
    }
    olen = 0;
}

int putchar(int c) {
    if (olen == sizeof(obuf)) fflush_console();
    obuf[olen++] = (char)c;
    if (c == '\n') fflush_console();
    return c;
}

int puts(const char *s) {
    while (*s) putchar(*s++);
    putchar('\n');
    return 0;
}

static void emit(char *buf, size_t cap, size_t *n, char c) {
    if (*n + 1 < cap) buf[*n] = c;
    (*n)++;
}

int vsnprintf(char *buf, size_t cap, const char *f, va_list ap) {
    size_t n = 0;
    for (; *f; f++) {
        if (*f != '%') { emit(buf, cap, &n, *f); continue; }
        f++;
        int left = 0, zero = 0, width = 0, lng = 0;
        for (;; f++) { if (*f == '-') left = 1; else if (*f == '0') zero = 1; else break; }
        while (*f >= '0' && *f <= '9') width = width * 10 + (*f++ - '0');
        while (*f == 'l') { lng++; f++; }
        if (*f == 'z') { lng = 1; f++; }
        char tmp[32]; const char *s = tmp; int len = 0;
        switch (*f) {
        case 'd': case 'i': {
            i64 v = lng ? va_arg(ap, i64) : va_arg(ap, int);
            u64 u = v < 0 ? (u64)(-v) : (u64)v;
            char *e = tmp + sizeof(tmp); char *p = e;
            do { *--p = '0' + u % 10; u /= 10; } while (u);
            if (v < 0) *--p = '-';
            s = p; len = (int)(e - p); break;
        }
        case 'u': case 'x': case 'X': case 'p': {
            u64 u; int base = *f == 'u' ? 10 : 16;
            if (*f == 'p') { u = (u64)va_arg(ap, void *); lng = 1; }
            else u = lng ? va_arg(ap, u64) : va_arg(ap, unsigned);
            const char *dig = *f == 'X' ? "0123456789ABCDEF" : "0123456789abcdef";
            char *e = tmp + sizeof(tmp); char *p = e;
            do { *--p = dig[u % base]; u /= base; } while (u);
            if (*f == 'p') { *--p = 'x'; *--p = '0'; }
            s = p; len = (int)(e - p); break;
        }
        case 's': s = va_arg(ap, const char *); if (!s) s = "(null)"; len = (int)strlen(s); break;
        case 'c': tmp[0] = (char)va_arg(ap, int); len = 1; break;
        case '%': tmp[0] = '%'; len = 1; break;
        default: tmp[0] = '%'; tmp[1] = *f; len = 2; if (!*f) f--; break;
        }
        int pad = width > len ? width - len : 0;
        if (!left) while (pad--) emit(buf, cap, &n, zero ? '0' : ' ');
        for (int i = 0; i < len; i++) emit(buf, cap, &n, s[i]);
        if (left) while (pad-- > 0) emit(buf, cap, &n, ' ');
    }
    if (cap) buf[n < cap ? n : cap - 1] = 0;
    return (int)n;
}

int snprintf(char *buf, size_t cap, const char *fmt, ...) {
    va_list ap; va_start(ap, fmt);
    int r = vsnprintf(buf, cap, fmt, ap);
    va_end(ap);
    return r;
}

int printf(const char *fmt, ...) {
    char tmp[1024];
    va_list ap; va_start(ap, fmt);
    int r = vsnprintf(tmp, sizeof(tmp), fmt, ap);
    va_end(ap);
    for (int i = 0; tmp[i]; i++) putchar(tmp[i]);
    return r;
}

/* -------------------------------------------------------------- files */

void *read_file(const char *path, size_t *len) {
    size_t pl = strlen(path);
    i64 size = q_fs_read(path, pl, NULL, 0, 0);
    if (q_is_error(size)) return NULL;
    u8 *buf = (u8 *)malloc((size_t)size + 1);
    if (!buf) return NULL;
    size_t off = 0;
    while (off < (size_t)size) {
        i64 r = q_fs_read(path, pl, buf + off, (size_t)size - off, off);
        if (q_is_error(r) || r == 0) break;
        off += (size_t)r;
    }
    buf[off] = 0;
    if (len) *len = off;
    return buf;
}

int write_file(const char *path, const void *data, size_t n) {
    i64 r = q_fs_write(path, strlen(path), data, n, 0);
    return q_is_error(r) ? (int)r : 0;
}

/* --------------------------------------------------------------- exit */

void exit(int code) {
    fflush_console();
    q_exit(code);
}

void abort(void) {
    printf("abort() called\n");
    exit(134);
}
