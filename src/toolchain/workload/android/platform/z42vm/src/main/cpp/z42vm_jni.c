/* JNI bridge — `io.z42.vm.Z42VM` Kotlin facade → z42_host_* C ABI.
 *
 * Spec: 变更 add-platform-android/
 *       docs/design/runtime/embedding.md §6.2 (Tier 3 Android)
 *
 * The runtime is a process singleton. Kotlin callers serialize access.
 * Resolver and output callbacks can run on a native VM execution thread.
 *
 * Lifetime: the Kotlin Z42VM instance owns the resolver / sink boxes
 * (Java global refs taken in nativeInitialize, released in
 * nativeShutdown). The runtime holds the C function pointers via
 * Z42HostConfig until z42_host_shutdown.
 */

#include <jni.h>
#include <stdlib.h>
#include <string.h>

#include "z42.h"
#ifdef Z42_STATIC_RUNTIME
#include "z42_selected.h"
#endif

/* ── Cached JavaVM + Kotlin class / method IDs ────────────────────────── */

static JavaVM* g_jvm = NULL;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM* vm, void* reserved) {
    (void)reserved;
#ifdef Z42_STATIC_RUNTIME
    if (z42_selected_init() != 0) { return JNI_ERR; }
#else
    if (z42_component_init_linked() != Z42_COMPONENT_STATUS_OK) { return JNI_ERR; }
#endif
    g_jvm = vm;
    return JNI_VERSION_1_6;
}

/* Per-instance context kept alive for the VM's lifetime. Lives in the
 * runtime's user_data slot; freed in nativeShutdown. */
typedef struct {
    jobject resolver_global;       /* io.z42.vm.FileResolver instance */
    jobject stdout_handler_global; /* kotlin.jvm.functions.Function1<ByteArray, Unit>?, may be NULL */
    jobject stderr_handler_global; /* same */
    jmethodID resolver_resolve;    /* (Ljava/lang/String;I)[B */
    jmethodID function1_invoke;    /* (Ljava/lang/Object;)Ljava/lang/Object; */
} JniContext;

/* Packed handle returned to Kotlin as `nativeHandle: Long`. Carries the
 * runtime VM pointer + this binding's JniContext so nativeLoadBytes /
 * Invoke / Shutdown can recover both with O(1) cost. */
typedef struct {
    Z42HostRef host;
    JniContext* ctx;
} Z42Handle;

/* Helper: throw io.z42.vm.Z42VMException via JNI. */
static void throw_z42_vm_exception(JNIEnv* env, int status, const char* msg) {
    jclass cls = (*env)->FindClass(env, "io/z42/vm/Z42VMException");
    if (cls == NULL) return;
    jmethodID ctor = (*env)->GetMethodID(env, cls, "<init>", "(ILjava/lang/String;)V");
    if (ctor == NULL) return;
    jstring jmsg = (*env)->NewStringUTF(env, msg ? msg : "");
    jobject exc = (*env)->NewObject(env, cls, ctor, (jint)status, jmsg);
    (*env)->Throw(env, (jthrowable)exc);
}

static void throw_last_error(JNIEnv* env) {
    Z42Error err = z42_host_last_error(NULL);
    const char* msg = err.message ? err.message : "";
    throw_z42_vm_exception(env, (int)err.code, msg);
}

static JNIEnv* callback_env(int* attached) {
    JNIEnv* env = NULL;
    jint status = (*g_jvm)->GetEnv(g_jvm, (void**)&env, JNI_VERSION_1_6);
    *attached = status == JNI_EDETACHED;
    if (!*attached) return status == JNI_OK ? env : NULL;
#if defined(__ANDROID__)
    status = (*g_jvm)->AttachCurrentThread(g_jvm, &env, NULL);
#else
    status = (*g_jvm)->AttachCurrentThread(g_jvm, (void**)&env, NULL);
#endif
    return status == JNI_OK ? env : NULL;
}

static int32_t file_resolver_trampoline(
    const Z42FileRequest* request, Z42FileWriter* writer, void* user_data
) {
    JniContext* ctx = (JniContext*)user_data;
    if (!g_jvm || !ctx || !ctx->resolver_global) return Z42_FILE_STATUS_ERROR;

    int attached;
    JNIEnv* env = callback_env(&attached);
    if (!env) return Z42_FILE_STATUS_ERROR;

    int32_t result_code = Z42_FILE_STATUS_ERROR;
    jstring name = (*env)->NewStringUTF(env, request->file_name);
    if (name) {
        jbyteArray result = (jbyteArray)(*env)->CallObjectMethod(
            env, ctx->resolver_global, ctx->resolver_resolve, name, (jint)request->kind);
        (*env)->DeleteLocalRef(env, name);
        if (!(*env)->ExceptionCheck(env)) {
            if (!result) {
                result_code = Z42_FILE_STATUS_NOT_FOUND;
            } else {
                jsize length = (*env)->GetArrayLength(env, result);
                jbyte* bytes = length > 0 ? (*env)->GetByteArrayElements(env, result, NULL) : NULL;
                if ((length == 0 || bytes) &&
                    z42_host_file_write(writer, (const uint8_t*)bytes, (size_t)length) == Z42_HOST_OK) {
                    result_code = Z42_FILE_STATUS_FOUND;
                }
                if (bytes) (*env)->ReleaseByteArrayElements(env, result, bytes, JNI_ABORT);
            }
        }
        if (result) (*env)->DeleteLocalRef(env, result);
    }
    if (attached) {
        if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
        (*g_jvm)->DetachCurrentThread(g_jvm);
    }
    return result_code;
}

/* ── stdout / stderr sink trampolines ──────────────────────────────────── */

static void invoke_sink(jobject handler_global, const char* bytes, size_t length) {
    if (!g_jvm || !handler_global) return;
    int attached;
    JNIEnv* env = callback_env(&attached);
    if (!env) return;

    jbyteArray arr = (*env)->NewByteArray(env, (jsize)length);
    (*env)->SetByteArrayRegion(env, arr, 0, (jsize)length, (const jbyte*)bytes);

    jclass cls = (*env)->GetObjectClass(env, handler_global);
    jmethodID invoke = (*env)->GetMethodID(
        env, cls, "invoke", "(Ljava/lang/Object;)Ljava/lang/Object;");
    jobject result = (*env)->CallObjectMethod(env, handler_global, invoke, arr);
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    if (result) (*env)->DeleteLocalRef(env, result);
    (*env)->DeleteLocalRef(env, arr);
    (*env)->DeleteLocalRef(env, cls);
    if (attached) (*g_jvm)->DetachCurrentThread(g_jvm);
}

static void stdout_sink_trampoline(const char* bytes, size_t length, void* user_data) {
    JniContext* ctx = (JniContext*)user_data;
    if (ctx) invoke_sink(ctx->stdout_handler_global, bytes, length);
}

static void stderr_sink_trampoline(const char* bytes, size_t length, void* user_data) {
    JniContext* ctx = (JniContext*)user_data;
    if (ctx) invoke_sink(ctx->stderr_handler_global, bytes, length);
}

/* ── JNI exports ──────────────────────────────────────────────────────── */

JNIEXPORT jlong JNICALL
Java_io_z42_vm_Z42VM_nativeInitialize(
    JNIEnv* env, jobject self,
    jobject resolver,
    jobject stdoutHandler,
    jobject stderrHandler,
    jint execMode
) {
    (void)self;
    JniContext* ctx = (JniContext*)calloc(1, sizeof(JniContext));
    if (!ctx) {
        throw_z42_vm_exception(env, 99, "calloc(JniContext) failed");
        return 0;
    }
    ctx->resolver_global = (*env)->NewGlobalRef(env, resolver);
    jclass resolver_cls = (*env)->GetObjectClass(env, resolver);
    ctx->resolver_resolve = (*env)->GetMethodID(
        env, resolver_cls, "resolve", "(Ljava/lang/String;I)[B");
    (*env)->DeleteLocalRef(env, resolver_cls);

    if (stdoutHandler != NULL) {
        ctx->stdout_handler_global = (*env)->NewGlobalRef(env, stdoutHandler);
    }
    if (stderrHandler != NULL) {
        ctx->stderr_handler_global = (*env)->NewGlobalRef(env, stderrHandler);
    }

    Z42HostConfig cfg = {0};
    cfg.abi_version = Z42_HOST_ABI_VERSION;
    cfg.struct_size = sizeof cfg;
    cfg.exec_mode = (Z42ExecMode)execMode;
    cfg.file_resolver = file_resolver_trampoline;
    cfg.file_resolver_user_data = ctx;
    cfg.sink_user_data = ctx;
    if (ctx->stdout_handler_global) {
        cfg.stdout_sink = stdout_sink_trampoline;
    }
    if (ctx->stderr_handler_global) {
        cfg.stderr_sink = stderr_sink_trampoline;
    }

    Z42HostRef host = NULL;
    if (z42_host_initialize(&cfg, &host) != Z42_HOST_OK) {
        throw_last_error(env);
        if (ctx->resolver_global) (*env)->DeleteGlobalRef(env, ctx->resolver_global);
        if (ctx->stdout_handler_global) (*env)->DeleteGlobalRef(env, ctx->stdout_handler_global);
        if (ctx->stderr_handler_global) (*env)->DeleteGlobalRef(env, ctx->stderr_handler_global);
        free(ctx);
        return 0;
    }

    /* The Kotlin side stores `nativeHandle: Long`. Keep the host and the JNI
     * callback context together until nativeShutdown. */
    Z42Handle* handle = (Z42Handle*)malloc(sizeof(Z42Handle));
    handle->host = host;
    handle->ctx = ctx;
    return (jlong)(uintptr_t)handle;
}

static Z42HostRef host_of(jlong h) { return ((Z42Handle*)(uintptr_t)h)->host; }

JNIEXPORT jlong JNICALL
Java_io_z42_vm_Z42VM_nativeLoadBytes(
    JNIEnv* env, jobject self,
    jlong handle,
    jstring name,
    jbyteArray bytes
) {
    (void)self;
    Z42HostRef host = host_of(handle);
    jsize len = (*env)->GetArrayLength(env, bytes);
    jbyte* buf = (*env)->GetByteArrayElements(env, bytes, NULL);

    if (!buf && (*env)->ExceptionCheck(env)) return 0;
    const char* file_name = name ? (*env)->GetStringUTFChars(env, name, NULL) : NULL;
    if (name && !file_name) {
        if (buf) (*env)->ReleaseByteArrayElements(env, bytes, buf, JNI_ABORT);
        return 0;
    }

    Z42ModuleRef mod = NULL;
    Z42HostStatus status = z42_host_load_bytes(host, file_name, (const uint8_t*)buf, (size_t)len, &mod);
    if (buf) (*env)->ReleaseByteArrayElements(env, bytes, buf, JNI_ABORT);
    if (file_name) (*env)->ReleaseStringUTFChars(env, name, file_name);

    if (status != Z42_HOST_OK) {
        if (!(*env)->ExceptionCheck(env)) throw_last_error(env);
        return 0;
    }
    return (jlong)(uintptr_t)mod;
}

JNIEXPORT jlong JNICALL
Java_io_z42_vm_Z42VM_nativeResolveEntry(
    JNIEnv* env, jobject self,
    jlong handle,
    jlong module,
    jstring fqn
) {
    (void)self;
    Z42HostRef host = host_of(handle);
    Z42ModuleRef mod = (Z42ModuleRef)(uintptr_t)module;

    const char* fqn_cstr = (*env)->GetStringUTFChars(env, fqn, NULL);
    Z42EntryRef entry = NULL;
    Z42HostStatus status = z42_host_resolve_entry(host, mod, fqn_cstr, &entry);
    (*env)->ReleaseStringUTFChars(env, fqn, fqn_cstr);

    if (status != Z42_HOST_OK) {
        throw_last_error(env);
        return 0;
    }
    return (jlong)(uintptr_t)entry;
}

JNIEXPORT jlongArray JNICALL
Java_io_z42_vm_Z42VM_nativeInvoke(
    JNIEnv* env, jobject self,
    jlong entry,
    jintArray argTags,
    jlongArray argPayloads
) {
    (void)self;
    Z42EntryRef e = (Z42EntryRef)(uintptr_t)entry;
    jsize n = (*env)->GetArrayLength(env, argTags);

    Z42Value* args = NULL;
    if (n > 0) {
        args = (Z42Value*)calloc((size_t)n, sizeof(Z42Value));
        jint* tags = (*env)->GetIntArrayElements(env, argTags, NULL);
        jlong* payloads = (*env)->GetLongArrayElements(env, argPayloads, NULL);
        for (jsize i = 0; i < n; ++i) {
            args[i].tag = (uint32_t)tags[i];
            args[i].reserved = 0;
            args[i].payload = (uint64_t)payloads[i];
        }
        (*env)->ReleaseIntArrayElements(env, argTags, tags, JNI_ABORT);
        (*env)->ReleaseLongArrayElements(env, argPayloads, payloads, JNI_ABORT);
    }

    Z42Value result;
    memset(&result, 0, sizeof(result));
    Z42HostStatus status = z42_host_invoke(e, args, (size_t)n, &result);
    free(args);

    if (status != Z42_HOST_OK) {
        throw_last_error(env);
        return NULL;
    }

    jlongArray out = (*env)->NewLongArray(env, 2);
    jlong tagAndPayload[2] = { (jlong)result.tag, (jlong)result.payload };
    (*env)->SetLongArrayRegion(env, out, 0, 2, tagAndPayload);
    return out;
}

JNIEXPORT void JNICALL
Java_io_z42_vm_Z42VM_nativeShutdown(JNIEnv* env, jobject self, jlong handle) {
    (void)self;
    Z42Handle* h = (Z42Handle*)(uintptr_t)handle;
    if (!h) return;
    z42_host_shutdown(h->host);

    JniContext* ctx = h->ctx;
    if (ctx) {
        if (ctx->resolver_global) (*env)->DeleteGlobalRef(env, ctx->resolver_global);
        if (ctx->stdout_handler_global) (*env)->DeleteGlobalRef(env, ctx->stdout_handler_global);
        if (ctx->stderr_handler_global) (*env)->DeleteGlobalRef(env, ctx->stderr_handler_global);
        free(ctx);
    }
    free(h);
}

static char* copy_app_string(JNIEnv* env, jbyteArray value) {
    jsize len = (*env)->GetArrayLength(env, value);
    if (len <= 0) return NULL;
    char* buffer = malloc((size_t)len);
    if (!buffer) return NULL;
    (*env)->GetByteArrayRegion(env, value, 0, len, (jbyte*)buffer);
    if ((*env)->ExceptionCheck(env) || buffer[len - 1] != '\0') {
        free(buffer);
        return NULL;
    }
    return buffer;
}

JNIEXPORT void JNICALL
Java_io_z42_vm_Z42VM_nativeRunApp(
    JNIEnv* env, jobject self, jlong handle,
    jbyteArray name, jbyteArray entry, jobjectArray args
) {
    (void)self;
    Z42Handle* h = (Z42Handle*)(uintptr_t)handle;
    if (!h) {
        throw_z42_vm_exception(env, Z42_HOST_ERR_NOT_INIT, "VM is closed");
        return;
    }
    char* app = copy_app_string(env, name);
    char* ent = entry ? copy_app_string(env, entry) : NULL;
    jsize argc = (*env)->GetArrayLength(env, args);
    char** argv = argc == 0 ? NULL : calloc((size_t)argc, sizeof(char*));
    jsize count = 0;
    Z42HostStatus status = Z42_HOST_ERR_INTERNAL;
    if (app && (!entry || ent) && (argc == 0 || argv)) {
        for (; count < argc; ++count) {
            jbyteArray arg = (jbyteArray)(*env)->GetObjectArrayElement(env, args, count);
            if (!arg) break;
            argv[count] = copy_app_string(env, arg);
            (*env)->DeleteLocalRef(env, arg);
            if (!argv[count]) break;
        }
        if (count == argc) {
            status = z42_host_run_app(h->host, app, ent, (size_t)argc, (const char* const*)argv);
            if (status != Z42_HOST_OK && !(*env)->ExceptionCheck(env)) throw_last_error(env);
        }
    }
    for (jsize i = 0; i < count; ++i) free(argv[i]);
    free(argv);
    free(ent);
    free(app);
    if (status != Z42_HOST_OK && !(*env)->ExceptionCheck(env)) {
        throw_z42_vm_exception(env, status, "cannot prepare the application arguments");
    }
}

JNIEXPORT void JNICALL
Java_io_z42_vm_Z42TestHost_nativeLimitWorkers(JNIEnv* env, jclass clazz) {
    (void)env;
    (void)clazz;
    // The embedded corpus otherwise starts one VM per emulator core and can exceed its memory budget.
    setenv("Z42_TEST_JOBS", "1", 0);
}
