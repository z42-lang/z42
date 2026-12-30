use super::*;

#[test]
fn vm_layout_and_helper_symbol_invariants() {
    extern "C" fn dummy() {}
    let sym = HelperSymbol::new("jit_dummy", dummy as *const c_void);
    assert_eq!(unsafe { sym.name() }, Some("jit_dummy"));
    let slice = [sym];
    let span = HelperSymbolSpan::from_slice(&slice);
    assert_eq!(span.len, 1);
    assert_eq!(HelperSymbolSpan::EMPTY.len, 0);
    assert_eq!(core::mem::offset_of!(VmLayout, abi_version), 0);
    assert_eq!(core::mem::offset_of!(VmLayout, struct_size), 4);
    assert_eq!(PackedArrayMode::Bytes.shift(), 0);
    assert_eq!(PackedArrayMode::I32.shift(), 2);
    assert_eq!(PackedArrayMode::Chars.shift(), 2);
    assert_eq!(PackedArrayMode::I64.shift(), 3);
    assert_eq!(PackedArrayMode::F64.shift(), 3);
    assert_eq!(GET_BOOL_ERR, 255);
    assert_eq!(tparam_prim_word(1), 16);
    assert_eq!(tparam_prim_word(4), 64);
    assert_eq!(NATIVE_FRAME_REGS_PTR_OFFSET, 0);
    assert_eq!(NATIVE_FRAME_RET_OFFSET % 8, 0);
    assert!(NATIVE_FRAME_HAS_RET_OFFSET >= NATIVE_FRAME_RET_OFFSET + 16);
    for off in [0u32, 1, 0x0002_0005, 0x7FFF_FFFF] {
        let cookie = encode_aot_site(off);
        assert!(is_aot_site(cookie));
        assert_eq!(decode_aot_site(cookie), Some(off));
    }
    assert!(!is_aot_site(core::ptr::null()));
    assert_eq!(decode_aot_site(core::ptr::null()), None);
    let aligned: u64 = 0;
    assert!(!is_aot_site((&aligned as *const u64).cast()));
    assert_eq!(AOT_LOCAL_STR_BIT, 0x8000_0000);
}
