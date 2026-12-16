//! Compression signatures and optional algorithm implementation.
pub mod registration;
#[cfg(feature = "backend")]
mod ffi;
#[cfg(feature = "backend")]
pub use ffi::{
    z42_compression_abi_version, z42_compression_brotli_compress,
    z42_compression_brotli_decompress, z42_compression_compressor_begin,
    z42_compression_compressor_dispose, z42_compression_compressor_feed,
    z42_compression_compressor_finish, z42_compression_deflate_compress,
    z42_compression_deflate_decompress, z42_compression_free, z42_compression_last_error,
    z42_compression_lz4_compress, z42_compression_lz4_decompress, z42_compression_zstd_compress,
    z42_compression_zstd_decompress, Z42_COMPRESSION_ABI_VERSION, Z42_COMPRESSION_ERR_COMPRESS,
    Z42_COMPRESSION_ERR_DECOMPRESS, Z42_COMPRESSION_ERR_INTERNAL,
    Z42_COMPRESSION_ERR_INVALID_INPUT, Z42_COMPRESSION_ERR_INVALID_LEVEL,
    Z42_COMPRESSION_ERR_INVALID_MODE, Z42_COMPRESSION_ERR_UNKNOWN_SLOT, Z42_COMPRESSION_OK,
};
#[cfg(feature = "backend")]
pub use registration::z42_compression_module;
