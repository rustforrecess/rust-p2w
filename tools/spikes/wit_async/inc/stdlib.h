#pragma once
#include <stddef.h>
void *malloc(size_t);
void free(void *);
void *realloc(void *, size_t);
_Noreturn void abort(void);
