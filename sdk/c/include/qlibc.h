/* QuartzOS minimal C library: strings, memory, formatted console output,
 * heap, and files. Not a full ISO C library yet (no locale, no FILE*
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

__attribute__((noreturn)) void exit(int code);
__attribute__((noreturn)) void abort(void);

#ifdef __cplusplus
}
#endif
#endif
