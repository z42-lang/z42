//! Runtime identities and stable, append-only lookup tables.
pub(crate) mod seg_vec;
pub(crate) mod func_table;
pub(crate) mod type_table;
pub(crate) mod str_table;
pub use func_table::FuncTable;
pub use seg_vec::SparseSegTable;
pub use type_table::TypeTable;
pub use str_table::StrTable;
