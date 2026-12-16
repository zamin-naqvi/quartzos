/* QuartzOS minimal C library: strings, memory, formatted console output,
 * a thread-safe heap, files, threads and mutexes. Not a full ISO C library yet (no locale, no FILE*
 * buffering, no floating-point formatting). */
#ifndef QLIBC_H
#define QLIBC_H

#include "quartz.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef __builtin_va_list va_list;
#define va_start(ap, last) __builtin_va_start(ap, last)
#define va_arg(ap, type)   __builtin_va_arg(ap, type)
#define va_end(ap)         __builtin_va_end(ap)

void  *memcpy(void *dst, const void *src, size_t n);
void  *memmove(void *dst, const void *src, size_t n);
void  *memset(void *dst, int c, size_t n);
int    memcmp(const void *a, const void *b, size_t n);
size_t strlen(const char *s);
int    strcmp(const char *a, const char *b);
int    strncmp(const char *a, const char *b, size_t n);
char  *strcpy(char *dst, const char *src);
char  *strncpy(char *dst, const char *src, size_t n);
char  *strchr(const char *s, int c);
char  *strdup(const char *s);
long   strtol(const char *s, char **end, int base);
int    atoi(const char *s);

void  *malloc(size_t n);
void  *calloc(size_t n, size_t size);
void  *realloc(void *p, size_t n);
void   free(void *p);

/* Output goes to the program's console (bootstrap channel), else the
 * kernel log. */
int    printf(const char *fmt, ...);
int    vsnprintf(char *buf, size_t cap, const char *fmt, va_list ap);
int    snprintf(char *buf, size_t cap, const char *fmt, ...);
int    puts(const char *s);
int    putchar(int c);
void   fflush_console(void);

/* Read a whole file (boot image or home/). Returns malloc'd bytes or NULL;
 * *len receives the size. */
void  *read_file(const char *path, size_t *len);
int    write_file(const char *path, const void *data, size_t n);
/* Delete a home/ file (or a folder and everything in it). 0 or -E_*. */
int    remove_file(const char *path);

/* Threads. The heap and console output are safe to use from any thread. */
typedef struct q_thread q_thread;
typedef void *(*q_thread_fn)(void *arg);
/* Start fn(arg) on a new thread with a stack of `stack_size` bytes (0 = 256
 * KiB). Returns NULL on failure. Every thread must be joined, which frees it. */
q_thread *q_thread_spawn(q_thread_fn fn, void *arg, size_t stack_size);
void     *q_thread_join(q_thread *t);
/* Futex mutex; initialise with Q_MUTEX_INIT or zero. */
typedef struct { volatile u32 state; } q_mutex;
#define Q_MUTEX_INIT {0}
void q_mutex_lock(q_mutex *m);
int  q_mutex_trylock(q_mutex *m); /* 1 if taken */
void q_mutex_unlock(q_mutex *m);
/* Condition variable; initialise with Q_COND_INIT or zero. */
typedef struct { volatile u32 seq; } q_cond;
#define Q_COND_INIT {0}
void q_cond_wait(q_cond *c, q_mutex *m);
void q_cond_signal(q_cond *c);
void q_cond_broadcast(q_cond *c);
__attribute__((noreturn)) void exit(int code);
__attribute__((noreturn)) void abort(void);

#ifdef __cplusplus
}
#endif
#endif
