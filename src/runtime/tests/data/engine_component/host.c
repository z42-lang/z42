/* Real C consumers of independently packaged static/dynamic components. */
#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
#include "z42.h"
#include "../c_file_resolver.h"
#ifdef Z42_COMPONENT_SHARED
#define z42_native_register_static z42_native_register_shared
#define z42_component_register_static z42_component_register_shared
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef Z42_COMPONENT_DYNAMIC
#ifdef _WIN32
#include <windows.h>
/* Win32 loader paths use backslashes; dependencies live beside the core DLL. */
static int native_path(const char* path, char* absolute, DWORD capacity) {
    DWORD length = GetFullPathNameA(path, capacity, absolute, NULL);
    if (length == 0) return 0;
    if (length >= capacity) { SetLastError(ERROR_INSUFFICIENT_BUFFER); return 0; }
    for (char* p = absolute; *p; ++p) if (*p == '/') *p = '\\';
    return 1;
}
static HMODULE open_library(const char* path) {
    char absolute[32768];
    if (!native_path(path, absolute, sizeof(absolute))) return NULL;
    return LoadLibraryExA(absolute, NULL,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
}
#define OPEN(path) open_library(path)
#define SYMBOL(lib, name) GetProcAddress(lib, name)
#else
#include <dlfcn.h>
#define OPEN(path) dlopen(path, RTLD_NOW | RTLD_LOCAL)
#define SYMBOL(lib, name) dlsym(lib, name)
#endif
#endif

typedef Z42HostStatus (*Initialize)(const Z42HostConfig*, Z42HostRef*);
typedef Z42HostStatus (*Load)(Z42HostRef, const char*, const uint8_t*, size_t, Z42ModuleRef*);
typedef Z42HostStatus (*Resolve)(Z42HostRef, Z42ModuleRef, const char*, Z42EntryRef*);
typedef Z42HostStatus (*Invoke)(Z42EntryRef, const Z42Value*, size_t, Z42Value*);
typedef Z42HostStatus (*Shutdown)(Z42HostRef);
typedef Z42Error (*LastError)(Z42HostRef);
typedef Z42ComponentStatus (*Register)(Z42ComponentId, Z42ComponentInitFn);
#define REQUIRE(condition) do { if (!(condition)) { fprintf(stderr, "C host check failed at line %d: %s\n", __LINE__, #condition); return 1; } } while (0)
typedef Z42NativeStatus (*RegisterNative)(const char*, Z42NativeModuleEntryFn);
struct Api { RegisterNative native; Initialize initialize; Load load; Resolve resolve; Invoke invoke;
    Shutdown shutdown; LastError error; Register reg; TestFileWrite write; };
static const Z42ComponentDescriptor* conflicting_factory(void) { return NULL; }
static const Z42NativeModule* empty_module(void) { return NULL; }

#ifdef Z42_COMPONENT_DYNAMIC
static int module_loaded(const char* path) {
#ifdef _WIN32
    char absolute[32768];
    return native_path(path, absolute, sizeof(absolute)) && GetModuleHandleA(absolute) != NULL;
#else
    void* module = dlopen(path, RTLD_NOW | RTLD_NOLOAD);
    if (!module) return 0;
    dlclose(module); return 1;
#endif
}
#endif
static int failure(struct Api* api, Z42HostRef host, int expect_missing) {
    Z42Error error = api->error(host);
    const char* message = error.message ? error.message : "no error message";
    fprintf(stderr, "component host: %s\n", message);
    int missing = expect_missing == 4 ? strstr(message, "disabled by this VM") != NULL
        : expect_missing == 3 ? strstr(message, "profiler") != NULL
        : expect_missing == 2 ? strstr(message, "compression") != NULL
        : expect_missing && (strstr(message, "JIT") || strstr(message, "jit") || strstr(message, "Jit"));
    if (host) api->shutdown(host);
    return missing ? 0 : 1;
}
#ifdef Z42_STATIC_DEBUG
static int interpreter_selected, observed;
static const Z42ComponentDescriptor* tracked_interp(void) {
    interpreter_selected = 1;
    return z42_interp_init();
}
static void breakpoint(uintptr_t cookie, const uint8_t* file, size_t len, uint32_t line,
                       uint32_t column, const uint8_t* name, size_t name_len) {
    const char expected[] = "engine:/source.z42";
    if (cookie == 42 && line == 9 && column && name_len && name
        && len == sizeof(expected) - 1 && !memcmp(file, expected, len)) observed++;
}
#endif

int main(int argc, char** argv) {
    if (argc < 5) return 2; /* core path, bytecode, libs, mode, [expect-missing] */
    int expect_missing = argc > 5 && strcmp(argv[5], "expect-missing") == 0;
    if (argc > 5 && (strcmp(argv[5], "source-denied") == 0 || strcmp(argv[5], "sampling-source-denied") == 0)) expect_missing = 4;
    int sampling = argc > 5 && strncmp(argv[5], "sampling", 8) == 0;
    if (sampling && strcmp(argv[5], "sampling-missing") == 0) expect_missing = 3;
    const char* sample_hz = getenv("Z42_SAMPLE_HZ");
    REQUIRE(sampling ? sample_hz && strcmp(sample_hz, "1000") == 0 : sample_hz == NULL);
    struct Api api;
#ifdef Z42_COMPONENT_DYNAMIC
    /* Retain the core image through process/TLS teardown. */
#ifdef _WIN32
    HMODULE library = OPEN(argv[1]);
#else
    void* library = OPEN(argv[1]);
#endif
    if (!library) {
#ifdef _WIN32
        DWORD code = GetLastError();
        char message[1024] = {0};
        FormatMessageA(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            NULL, code, 0, message, sizeof(message), NULL);
        fprintf(stderr, "cannot open core: %s (Win32 %lu: %s)\n", argv[1], (unsigned long)code, message);
#else
        fprintf(stderr, "cannot open core: %s (%s)\n", argv[1], dlerror());
#endif
        return 1;
    }
#define BIND(field, type, name) api.field = (type)SYMBOL(library, name); if (!api.field) return 1
    REQUIRE(SYMBOL(library, "z42_host_register_static_component") == NULL);
    BIND(native, RegisterNative, "z42_native_register_static");
    BIND(write, TestFileWrite, "z42_host_file_write");
    BIND(initialize, Initialize, "z42_host_initialize");
    BIND(load, Load, "z42_host_load_bytes");
    BIND(resolve, Resolve, "z42_host_resolve_entry");
    BIND(invoke, Invoke, "z42_host_invoke");
    BIND(shutdown, Shutdown, "z42_host_shutdown");
    BIND(error, LastError, "z42_host_last_error");
    BIND(reg, Register, "z42_component_register_static");
    typedef Z42ComponentStatus (*LinkedInit)(void);
    LinkedInit linked_init = (LinkedInit)SYMBOL(library, "z42_component_init_linked");
    if (!linked_init || linked_init() != Z42_COMPONENT_STATUS_OK) return 1;
#else
    api = (struct Api){ z42_native_register_static, z42_host_initialize, z42_host_load_bytes, z42_host_resolve_entry,
        z42_host_invoke, z42_host_shutdown, z42_host_last_error, z42_component_register_static, z42_host_file_write };
    (void)conflicting_factory;
#ifdef Z42_STATIC_DEBUG
    REQUIRE(api.reg(Z42_COMPONENT_ID_INTERP, tracked_interp) == Z42_COMPONENT_STATUS_OK);
    REQUIRE(api.reg(Z42_COMPONENT_ID_DEBUGGER, z42_debugger_init) == Z42_COMPONENT_STATUS_OK);
#elif defined(Z42_COMPONENT_HAS_INTERP)
    REQUIRE(api.reg(Z42_COMPONENT_ID_INTERP, z42_interp_init) == Z42_COMPONENT_STATUS_OK);
#endif
#ifdef Z42_COMPONENT_HAS_JIT
    if (api.reg(Z42_COMPONENT_ID_JIT, NULL) != Z42_COMPONENT_STATUS_INVALID_ARGUMENT) return 1;
    if (api.reg(Z42_COMPONENT_ID_JIT, z42_jit_init) != Z42_COMPONENT_STATUS_OK) return 1;
    if (api.reg(Z42_COMPONENT_ID_JIT, z42_jit_init) != Z42_COMPONENT_STATUS_OK) return 1;
    if (api.reg(Z42_COMPONENT_ID_JIT, conflicting_factory) != Z42_COMPONENT_STATUS_ERROR) return 1;
#endif
#ifdef Z42_COMPONENT_HAS_PROFILER
    REQUIRE(api.reg(Z42_COMPONENT_ID_PROFILER, NULL) == Z42_COMPONENT_STATUS_INVALID_ARGUMENT);
    REQUIRE(api.reg(Z42_COMPONENT_ID_PROFILER, z42_profiler_init) == Z42_COMPONENT_STATUS_OK);
    REQUIRE(api.reg(Z42_COMPONENT_ID_PROFILER, z42_profiler_init) == Z42_COMPONENT_STATUS_OK);
    REQUIRE(api.reg(Z42_COMPONENT_ID_PROFILER, conflicting_factory) == Z42_COMPONENT_STATUS_ERROR);
#endif
#ifdef Z42_COMPONENT_HAS_COMPRESSION
    REQUIRE(api.native("z42_compression", z42_compression_module) == Z42_NATIVE_STATUS_OK);
    REQUIRE(api.native("z42_compression", z42_compression_module) == Z42_NATIVE_STATUS_OK);
    REQUIRE(api.native("z42_compression", empty_module) == Z42_NATIVE_STATUS_ERROR);
#endif
#endif
#ifdef Z42_COMPONENT_DYNAMIC
    if (argc > 6) REQUIRE(!module_loaded(argv[6]));
    if (argc > 7) REQUIRE(!module_loaded(argv[7]));
#endif
    REQUIRE(api.native(NULL, empty_module) == Z42_NATIVE_STATUS_ERROR);
    REQUIRE(api.native("z42_compression", NULL) == Z42_NATIVE_STATUS_ERROR);
    REQUIRE(api.native("../invalid_library", empty_module) == Z42_NATIVE_STATUS_ERROR);
    TestFileResolver files = { argv[3], api.write };
    Z42HostConfig cfg = {0};
    cfg.abi_version = Z42_HOST_ABI_VERSION; cfg.struct_size = sizeof(cfg);
    cfg.exec_mode = strcmp(argv[4], "jit") == 0 ? Z42_EXEC_MODE_JIT : Z42_EXEC_MODE_INTERP;
    cfg.file_resolver = test_resolve_file;
    cfg.file_resolver_user_data = &files;
    Z42HostRef host = NULL;
    if (api.initialize(&cfg, &host) != Z42_HOST_OK) return failure(&api, host, expect_missing);
#ifdef Z42_STATIC_DEBUG
    REQUIRE(z42_host_add_breakpoint(host, "engine:/source.z42", 0, breakpoint, 42) == Z42_HOST_ERR_BAD_CONFIG);
    REQUIRE(z42_host_add_breakpoint(host, "engine:/source.z42", 9, breakpoint, 42) == Z42_HOST_OK);
#ifndef __wasm__
    REQUIRE(z42_host_debug_connect(host, 4711, 15000, "0123456789abcdef0123456789abcdef") == Z42_HOST_ERR_BAD_CONFIG);
#endif
#endif
    FILE* file = fopen(argv[2], "rb");
    if (!file || fseek(file, 0, SEEK_END)) return 1;
    long length = ftell(file);
    if (length <= 0 || fseek(file, 0, SEEK_SET)) return 1;
    uint8_t* bytes = malloc((size_t)length);
    if (!bytes || fread(bytes, 1, (size_t)length, file) != (size_t)length) return 1;
    fclose(file);
    Z42ModuleRef module = NULL;
    if (api.load(host, argv[2], bytes, (size_t)length, &module) != Z42_HOST_OK) return failure(&api, host, expect_missing);
    if (expect_missing == 1 || expect_missing == 3 || expect_missing == 4) { fprintf(stderr, "missing component unexpectedly loaded\n"); return 1; }
#ifdef Z42_STATIC_DEBUG
    REQUIRE(interpreter_selected);
    REQUIRE(z42_host_add_breakpoint(host, "engine:/source.z42", 10, breakpoint, 42) == Z42_HOST_ERR_BAD_CONFIG);
#endif
    Z42EntryRef entry = NULL;
    if (api.resolve(host, module, "EngineComponentProbe.Echo", &entry) != Z42_HOST_OK) return failure(&api, host, 0);
    for (uint64_t i = 40; i < 43; ++i) {
        Z42Value arg = { Z42_VALUE_TAG_I64, 0, i }, result = {0};
        if (api.invoke(entry, &arg, 1, &result) != Z42_HOST_OK) return failure(&api, host, 0);
        REQUIRE(result.tag == Z42_VALUE_TAG_I64 && result.payload == i + (i - 39));
#ifdef Z42_STATIC_DEBUG
        REQUIRE(observed == (int)i - 39);
#endif
    }
#ifdef Z42_COMPONENT_DYNAMIC
    if (argc > 6) REQUIRE(!module_loaded(argv[6]));
    if (argc > 7) REQUIRE(module_loaded(argv[7]) == sampling);
#endif
    if (argc > 5 && strncmp(argv[5], "compression", 11) == 0) {
        REQUIRE(api.resolve(host, module, "EngineComponentProbe.CompressionRoundtrip", &entry) == Z42_HOST_OK);
        Z42Value result = {0};
        Z42HostStatus compressed = api.invoke(entry, NULL, 0, &result);
        int missing = strcmp(argv[5], "compression-missing") == 0;
        if (compressed != Z42_HOST_OK) return failure(&api, host, missing ? 2 : 0);
        REQUIRE(!missing && result.tag == Z42_VALUE_TAG_I64 && result.payload == 36);
#ifdef Z42_COMPONENT_DYNAMIC
        if (argc > 6) REQUIRE(module_loaded(argv[6]));
#endif
    }
    if (argc > 5 && strncmp(argv[5], "profiler", 8) == 0) {
        REQUIRE(api.resolve(host, module, "EngineComponentProbe.HeapInspection", &entry) == Z42_HOST_OK);
        Z42Value result = {0};
        Z42HostStatus inspected = api.invoke(entry, NULL, 0, &result);
        int missing = strcmp(argv[5], "profiler-missing") == 0;
        if (inspected != Z42_HOST_OK) return failure(&api, host, missing ? 3 : 0);
        REQUIRE(!missing && result.tag == Z42_VALUE_TAG_I64 && result.payload == 42);
#ifdef Z42_COMPONENT_DYNAMIC
        if (argc > 7) REQUIRE(module_loaded(argv[7]));
#endif
    }
    if (api.shutdown(host) != Z42_HOST_OK) return failure(&api, host, 0);
    free(bytes);
    puts("component C host: ok");
    return 0;
}
