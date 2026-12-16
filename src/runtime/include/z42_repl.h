/* z42_repl.h — C ABI for the desktop interactive REPL native module & line editor. */
#ifndef Z42_REPL_H
#define Z42_REPL_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct Z42NativeModule;

#define Z42_REPL_ABI_VERSION 1u

#define Z42_REPL_LINE      0
#define Z42_REPL_EOF       1
#define Z42_REPL_INTERRUPT 2
#define Z42_REPL_ERROR     3
#define Z42_REPL_NO_EDITOR 4

typedef char* (*Z42ReplCompleteFn)(void* ctx, const char* line, size_t pos);
typedef char* (*Z42ReplKeyEditFn)(void* ctx, const char* key, const char* line, size_t pos);
typedef void  (*Z42ReplFreeStrFn)(char* str);

typedef struct Z42ReplCallbacks {
    void* ctx;
    Z42ReplCompleteFn complete;
    Z42ReplKeyEditFn  key_edit;
    Z42ReplFreeStrFn  free_str;
} Z42ReplCallbacks;

/* Unified module descriptor entry for z42_repl. */
const struct Z42NativeModule* z42_repl_module(void);

/* Standalone desktop line editor C ABI. */
uint32_t z42_repl_abi_version(void);
const char* z42_repl_last_error(void);
void z42_repl_set_keywords(const char* joined);
char* z42_repl_readline(const char* prompt, const Z42ReplCallbacks* cbs, int32_t* out_kind);
void z42_repl_free(char* s);

#ifdef __cplusplus
}
#endif

#endif /* Z42_REPL_H */
