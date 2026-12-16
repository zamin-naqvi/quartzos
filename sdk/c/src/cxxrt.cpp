// Minimal C++ runtime for QuartzOS (freestanding, -fno-exceptions -fno-rtti):
// operator new/delete over malloc, and the hooks the compiler emits calls to.
#include "qlibc.h"

void *operator new(size_t n) { void *p = malloc(n); if (!p) abort(); return p; }
void *operator new[](size_t n) { void *p = malloc(n); if (!p) abort(); return p; }
void operator delete(void *p) noexcept { free(p); }
void operator delete[](void *p) noexcept { free(p); }
void operator delete(void *p, size_t) noexcept { free(p); }
void operator delete[](void *p, size_t) noexcept { free(p); }

extern "C" {
// Pure virtual call with no override: a program bug.
void __cxa_pure_virtual() { printf("pure virtual call\n"); abort(); }
// Static destructors never run (processes end with EXIT); accept registration.
int __cxa_atexit(void (*)(void *), void *, void *) { return 0; }
void *__dso_handle = nullptr;
// Function-local statics: processes are single-threaded (ABI v2).
int __cxa_guard_acquire(u64 *g) { return *(u8 *)g == 0; }
void __cxa_guard_release(u64 *g) { *(u8 *)g = 1; }
void __cxa_guard_abort(u64 *) {}
}
