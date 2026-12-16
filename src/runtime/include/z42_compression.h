/* z42_compression.h — C ABI for the z42_compression native module and byte-buffer API. */
#ifndef Z42_COMPRESSION_H
#define Z42_COMPRESSION_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct Z42NativeModule;

#define Z42_COMPRESSION_ABI_VERSION 1u

#define Z42_COMPRESSION_OK                0
#define Z42_COMPRESSION_ERR_INVALID_INPUT 1
#define Z42_COMPRESSION_ERR_INVALID_LEVEL 2
#define Z42_COMPRESSION_ERR_INVALID_MODE  3
#define Z42_COMPRESSION_ERR_DECOMPRESS    4
#define Z42_COMPRESSION_ERR_COMPRESS      5
#define Z42_COMPRESSION_ERR_UNKNOWN_SLOT  6
#define Z42_COMPRESSION_ERR_INTERNAL      99

/* Unified module descriptor entry; registration remains lazy until a script uses it. */
const struct Z42NativeModule* z42_compression_module(void);

/* Standalone byte-buffer C ABI version & thread-local last error. */
uint32_t z42_compression_abi_version(void);
const char* z42_compression_last_error(void);

/* One-shot compression / decompression entries. Caller owns returned buffer and
 * must release it via z42_compression_free(out_ptr, out_len). */
int32_t z42_compression_deflate_compress(
    const uint8_t* input_ptr, size_t input_len,
    int32_t level, int32_t mode,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_deflate_decompress(
    const uint8_t* input_ptr, size_t input_len,
    int32_t mode,
    uint8_t** out_ptr, size_t* out_len);

int32_t z42_compression_zstd_compress(
    const uint8_t* input_ptr, size_t input_len,
    int32_t level,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_zstd_decompress(
    const uint8_t* input_ptr, size_t input_len,
    uint8_t** out_ptr, size_t* out_len);

int32_t z42_compression_brotli_compress(
    const uint8_t* input_ptr, size_t input_len,
    int32_t level,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_brotli_decompress(
    const uint8_t* input_ptr, size_t input_len,
    uint8_t** out_ptr, size_t* out_len);

int32_t z42_compression_lz4_compress(
    const uint8_t* input_ptr, size_t input_len,
    int32_t level,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_lz4_decompress(
    const uint8_t* input_ptr, size_t input_len,
    uint8_t** out_ptr, size_t* out_len);

/* Slot-based streaming compressor / decompressor entries. */
int32_t z42_compression_compressor_begin(
    int32_t algo, int32_t level, int32_t is_decompress,
    uint64_t* out_slot_id);
int32_t z42_compression_compressor_feed(
    uint64_t slot_id,
    const uint8_t* chunk_ptr, size_t chunk_len,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_compressor_finish(
    uint64_t slot_id,
    uint8_t** out_ptr, size_t* out_len);
int32_t z42_compression_compressor_dispose(uint64_t slot_id);

/* Release a buffer previously returned by a z42_compression_* entry. */
void z42_compression_free(uint8_t* ptr, size_t len);

#ifdef __cplusplus
}
#endif

#endif /* Z42_COMPRESSION_H */
