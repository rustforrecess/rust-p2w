// Minimal libc for -nostdlib wasm32: the role p2w-rt's allocator would play.
#include <stddef.h>
#include <stdint.h>

extern unsigned char __heap_base;
static uintptr_t brk = 0;

void *memcpy(void *d, const void *s, size_t n) {
  unsigned char *dd = d; const unsigned char *ss = s;
  while (n--) *dd++ = *ss++;
  return d;
}
void *memset(void *d, int c, size_t n) {
  unsigned char *dd = d;
  while (n--) *dd++ = (unsigned char)c;
  return d;
}
size_t strlen(const char *s) { size_t n = 0; while (s[n]) n++; return n; }
_Noreturn void abort(void) { __builtin_trap(); }

void *malloc(size_t n) {
  if (!brk) brk = (uintptr_t)&__heap_base;
  brk = (brk + 15) & ~(uintptr_t)15;
  uintptr_t p = brk;
  brk += n + 16;
  size_t have = __builtin_wasm_memory_size(0) * 65536;
  if (brk > have) {
    if (__builtin_wasm_memory_grow(0, (brk - have + 65535) / 65536) == (size_t)-1) return 0;
  }
  *(size_t *)p = n;
  return (void *)(p + 16);
}
void free(void *p) { (void)p; }
void *realloc(void *p, size_t n) {
  void *q = malloc(n);
  if (p && q) {
    size_t old = *(size_t *)((uintptr_t)p - 16);
    memcpy(q, p, old < n ? old : n);
  }
  return q;
}
