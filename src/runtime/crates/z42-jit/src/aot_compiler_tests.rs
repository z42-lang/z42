use super::*;
use object::{Object, ObjectSymbol};
use z42_abi::types::{AbiStr, AbiValue};
use z42_rs::engine::ir::{
    AbiU32Span, IrAuxSite, IrBlock, IrCallSite, IrDirectFieldReader, IrInsn, IrStrIntrinsic,
    IrTerm, IrType,
};
use z42_rs::engine::layout::encode_aot_site;

fn test_vm_layout_64() -> VmLayout {
    static KIND_TO_TAG: [u8; 8] = [1, 2, 3, 4, 5, 6, 0, 0];
    static PRIM_TO_TAG: [u8; 16] = [0; 16];
    static TAG_TO_KIND: [u8; 32] = [0; 32];
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.unresolved_token = u32::MAX;
    layout.jit_frame_regs_ptr_offset = 0;
    layout.jit_frame_ret_offset = 24;
    layout.jit_frame_has_ret_offset = 40;
    layout.vm_stack_limit_offset = 0;
    layout.vm_safepoint_skip_offset = 8;
    layout.vm_optimizing_engine_offset = 88;
    layout.vm_aot_engine_offset = 96;
    layout.kind_to_value_tag_ptr = KIND_TO_TAG.as_ptr();
    layout.prim_kind_to_value_tag_ptr = PRIM_TO_TAG.as_ptr();
    layout.value_tag_to_kind_ptr = TAG_TO_KIND.as_ptr();
    layout
}

#[test]
fn cross_target_emission_produces_zero_undefined_external_symbols() {
    let layout = test_vm_layout_64();
    let reg_types = [IrType::I64, IrType::I64, IrType::Str, IrType::Ref];
    let call_args = [0u32, 1u32];
    let call_sites = [IrCallSite {
        func: AbiStr::from_str("Demo.Add$2"),
        args: AbiU32Span::from_slice(&call_args),
        mta: z42_abi::types::AbiOpaqueSpan::EMPTY,
        token_ptr: encode_aot_site(2),
        direct_reader: IrDirectFieldReader::NONE,
        method_id: u32::MAX,
        linear_offset: 2,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        guarded_exclude: 0,
        _pad: [0; 5],
    }];
    let aux_sites = [IrAuxSite::Builtin {
        name: AbiStr::from_str("__async_suspend"),
        args: AbiU32Span::EMPTY,
        builtin_id: u32::MAX,
    }];
    let strs = [AbiStr::from_str("Value")];
    let insns = [
        IrInsn::ConstStr {
            dst: 2,
            idx: (1 << 31),
        },
        IrInsn::Add { dst: 1, a: 0, b: 1 },
        IrInsn::Call { dst: 0, site: 0 },
        IrInsn::FieldGet {
            dst: 0,
            obj: 3,
            ic_ptr: encode_aot_site(3),
            name_idx: 0,
        },
        IrInsn::Builtin { dst: 0, site: 0 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 0 },
    }];
    let ir = IrFunction {
        name: AbiStr::from_str("Demo.Main$4"),
        owner_type: AbiStr::from_str("Demo"),
        max_reg: 3,
        param_count: 4,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        call_sites_ptr: call_sites.as_ptr(),
        call_sites_len: call_sites.len(),
        aux_sites_ptr: aux_sites.as_ptr(),
        aux_sites_len: aux_sites.len(),
        strs_ptr: strs.as_ptr(),
        strs_len: strs.len(),
        ..IrFunction::EMPTY
    };

    let units = [AbiAotCompileUnit {
        local_fn_idx: 0,
        is_async: 1,
        _pad: [0; 3],
        ir_ptr: (&ir as *const IrFunction).cast(),
    }];
    let hash = [0xABu8; 16];

    for (rid, expect_generic) in [
        ("linux-x64", true),
        ("linux-arm64", true),
        ("macos-arm64", false),
        ("windows-x64", false),
        ("ios-arm64", false),
    ] {
        let bytes = unsafe {
            compile_object_bytes(
                rid,
                "demo.app",
                "demo_app",
                expect_generic,
                &hash,
                &layout,
                &units,
            )
        }
        .unwrap_or_else(|e| panic!("compile_object_bytes failed for {rid}: {e}"));
        assert!(!bytes.is_empty(), "{rid} produced empty object");

        let obj = object::File::parse(&*bytes)
            .unwrap_or_else(|e| panic!("object::File::parse failed for {rid}: {e}"));

        // Invariant: ZERO undefined external symbols!
        let undef: Vec<String> = obj
            .symbols()
            .filter(|s| s.is_undefined() && s.name().is_ok_and(|n| !n.is_empty()))
            .map(|s| s.name().unwrap_or("<bad>").to_owned())
            .collect();
        assert!(
            undef.is_empty(),
            "{rid} object had unexpected undefined external symbols: {undef:?}"
        );

        let defined_exports: Vec<String> = obj
            .symbols()
            .filter(|s| s.is_definition() && s.is_global())
            .filter_map(|s| s.name().ok().map(|n| n.trim_start_matches('_').to_owned()))
            .collect();
        assert!(
            defined_exports.iter().any(|n| n == "z42_aot_image_demo_app_v1"),
            "{rid} missing package-scoped descriptor export: {defined_exports:?}"
        );
        assert_eq!(
            defined_exports.iter().any(|n| n == "z42_aot_image_v1"),
            expect_generic,
            "{rid} generic descriptor export mismatch: {defined_exports:?}"
        );
    }
}
