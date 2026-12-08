/* Native cryptography & TLS module entry point for static/shared link composition. */
#ifndef Z42_CRYPTO_H
#define Z42_CRYPTO_H

#ifdef __cplusplus
extern "C" {
#endif

struct Z42NativeModule;

/**
 * Returns the static descriptor for the z42_crypto native module.
 * Pass to z42_native_register_static("z42_crypto", z42_crypto_module) or
 * z42_native_register_shared("z42_crypto", z42_crypto_module).
 */
const struct Z42NativeModule* z42_crypto_module(void);

#ifdef __cplusplus
}
#endif

#endif /* Z42_CRYPTO_H */
