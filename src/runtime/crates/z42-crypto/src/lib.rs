//! Independent native cryptography & TLS module (rustls + ring + webpki-roots).
//! Communicates with z42 Core strictly over the C ABI (`z42_native.h`).
pub mod registration;

#[cfg(feature = "backend")]
mod codec;
#[cfg(feature = "backend")]
mod error;
#[cfg(feature = "backend")]
mod tls;

#[cfg(feature = "backend")]
pub use registration::z42_crypto_module;

#[cfg(all(test, feature = "backend"))]
#[path = "tls_tests.rs"]
mod tls_tests;
