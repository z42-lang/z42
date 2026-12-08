#ifndef Z42_COMPRESSION_H
#define Z42_COMPRESSION_H
#ifdef __cplusplus
extern "C" {
#endif
struct Z42NativeModule;
/* Unified module descriptor entry; registration remains lazy until a script uses it. */
const struct Z42NativeModule* z42_compression_module(void);
#ifdef __cplusplus
}
#endif
#endif
