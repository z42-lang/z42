/* Native TLS module entry point for static/shared link composition. */
#ifndef Z42_TLS_H
#define Z42_TLS_H

#ifdef __cplusplus
extern "C" {
#endif

struct Z42NativeModule;

/**
 * Returns the static descriptor for the z42_tls native module.
 * Pass to z42_native_register_static("z42_tls", z42_tls_module) or
 * z42_native_register_shared("z42_tls", z42_tls_module).
 */
const struct Z42NativeModule* z42_tls_module(void);

#ifdef __cplusplus
}
#endif

#endif /* Z42_TLS_H */
