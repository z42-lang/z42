use super::*;

#[test]
fn jit_abi_symbol_and_layout_invariants() {
    extern "C" fn dummy() {}
    let sym = JitSymbol::new("jit_dummy", dummy as *const c_void);
    assert_eq!(unsafe { sym.name() }, Some("jit_dummy"));
    let slice = [sym];
    let span = JitSymbolSpan::from_slice(&slice);
    assert_eq!(span.len, 1);
    assert_eq!(JitSymbolSpan::EMPTY.len, 0);
    assert_eq!(core::mem::offset_of!(JitVmLayout, abi_version), 0);
    assert_eq!(core::mem::offset_of!(JitVmLayout, struct_size), 4);
    assert_eq!(JitPackedArrayMode::I32.shift(), 2);
    assert_eq!(JitPackedArrayMode::Chars.shift(), 2);
    assert_eq!(JitPackedArrayMode::I64.shift(), 3);
    assert_eq!(JitPackedArrayMode::F64.shift(), 3);
    assert_eq!(JIT_GET_BOOL_ERR, 255);
    assert_eq!(tparam_prim_word(1), 16);
    assert_eq!(tparam_prim_word(4), 64);
}
