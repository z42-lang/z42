/* Native module registration ABI. Mirrors crates/z42-abi/src/module.rs.
 * Descriptor spans are immutable and retained with module code. Call spans are
 * borrowed only for a synchronous, same-thread invocation. No Rust containers,
 * managed object addresses or unwind may cross this boundary.
 */
#ifndef Z42_NATIVE_H
#define Z42_NATIVE_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

#define Z42_NATIVE_MODULE_ABI_VERSION 1u

typedef uint32_t Z42NativeStatus;
#define Z42_NATIVE_STATUS_OK     0u
#define Z42_NATIVE_STATUS_ERROR  1u
#define Z42_NATIVE_STATUS_THROWN 2u

#define Z42_NATIVE_VALUE_NULL      0u
#define Z42_NATIVE_VALUE_I64       1u
#define Z42_NATIVE_VALUE_F64       2u
#define Z42_NATIVE_VALUE_BOOL      3u
#define Z42_NATIVE_VALUE_STR       4u
#define Z42_NATIVE_VALUE_OPT_STR   5u
#define Z42_NATIVE_VALUE_BYTES     6u
#define Z42_NATIVE_VALUE_STR_ARRAY 7u
#define Z42_NATIVE_VALUE_VOID      8u

#define Z42_NATIVE_FLAG_PURE     1u
#define Z42_NATIVE_FLAG_BLOCKING 2u
#define Z42_NATIVE_FLAG_REENTERS 4u

#define Z42_NATIVE_CAP_LOADING       UINT64_C(1)
#define Z42_NATIVE_CAP_TERMINAL      UINT64_C(2)
#define Z42_NATIVE_CAP_FILESYSTEM    UINT64_C(4)
#define Z42_NATIVE_CAP_CONSOLE_INPUT UINT64_C(8)

typedef struct Z42NativeText { const uint8_t* data; size_t len; } Z42NativeText;
typedef struct Z42NativeValue {
    uint32_t kind;
    uint32_t reserved;
    uint64_t bits;
    const uint8_t* data;
    size_t len;
} Z42NativeValue;
typedef struct Z42NativeParameters { const uint32_t* data; size_t len; } Z42NativeParameters;
typedef struct Z42NativeHostApi Z42NativeHostApi;
typedef struct Z42NativeCall {
    const Z42NativeHostApi* host;
    void* context;
    void* state;
} Z42NativeCall;
typedef Z42NativeStatus (*Z42NativeInvokeFn)(Z42NativeCall*);
typedef struct Z42NativeFunction {
    Z42NativeText name;
    Z42NativeParameters parameters;
    uint32_t result;
    uint32_t flags;
    Z42NativeInvokeFn invoke;
} Z42NativeFunction;
typedef struct Z42NativeModule {
    uint32_t abi_version;
    uint32_t struct_size;
    Z42NativeText name;
    const Z42NativeFunction* functions;
    size_t function_count;
    void* (*create_state)(void);
    void (*destroy_state)(void*);
} Z42NativeModule;
typedef const Z42NativeModule* (*Z42NativeModuleEntryFn)(void);

struct Z42NativeHostApi {
    uint32_t abi_version;
    uint32_t struct_size;
    uint64_t capabilities;
    Z42NativeStatus (*argument)(Z42NativeCall*, size_t, Z42NativeValue*);
    Z42NativeStatus (*return_value)(Z42NativeCall*, const Z42NativeValue*);
    Z42NativeStatus (*raise)(Z42NativeCall*, Z42NativeText, Z42NativeText);
    Z42NativeStatus (*invoke_script)(Z42NativeCall*, Z42NativeText, const Z42NativeValue*, size_t, Z42NativeValue*);
    Z42NativeStatus (*resolve_symbol)(Z42NativeCall*, Z42NativeText, Z42NativeText, void**);
};

/* Export z42_<short_name>_module from a dynamic library (e.g. z42_compression_module),
 * or register the same entry directly from a statically/shared linked host. Stateful
 * modules provide paired create/destroy callbacks; only their own code dereferences state.
 * Host return_value copies borrowed data before returning. STR_ARRAY data points
 * to len Z42NativeValues, each with kind Z42_NATIVE_VALUE_STR. VOID and NULL remain distinct.
 */
/* Final-link composition. Registration is lazy and never modifies host errors.
 * The entry and returned descriptor/code must remain valid through process exit.
 * Returns Z42_NATIVE_STATUS_OK or Z42_NATIVE_STATUS_ERROR for invalid/conflicting registration. */
Z42NativeStatus z42_native_register_static(const char* name, Z42NativeModuleEntryFn entry);
Z42NativeStatus z42_native_register_shared(const char* name, Z42NativeModuleEntryFn entry);

#ifdef __cplusplus
}
#endif
#endif
