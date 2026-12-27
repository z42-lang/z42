//! Unit tests for lazy per-function ZBC body decoding (`LazyMemberBodies`).

use super::*;

const PACKED_TWO_MODULES: &[u8] = include_bytes!(
    "../../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-multi-module/source.zpkg"
);

#[test]
fn shared_pool_is_the_body_source_and_outlives_the_members() {
    let (members, pool) = ZpkgReader::new(PACKED_TWO_MODULES).unwrap().modules_lazy_shared().unwrap();
    assert_eq!(members.len(), 2);
    for (module, _, bodies) in &members {
        assert!(module.string_pool.is_empty());
        assert!(Arc::ptr_eq(bodies.strings(), &pool));
    }
    drop(members);
    let (_, editable) = ZpkgReader::new(PACKED_TWO_MODULES).unwrap().modules_lazy().unwrap();
    assert!(pool.iter().eq(editable.iter().map(String::as_str)));
}

#[test]
fn lazy_loading_transfers_joined_strings_and_keeps_the_reader_reusable() {
    let mut reader = ZpkgReader::new(PACKED_TWO_MODULES).unwrap();
    let (index, buffer) = reader.pool().unwrap().iter().enumerate().find_map(|(i, text)| {
        match text {
            std::borrow::Cow::Owned(s) => Some((i, s.as_ptr())),
            _ => None,
        }
    }).unwrap();
    let (_, mut literals) = reader.modules_lazy().unwrap();
    assert_eq!(literals[index].as_ptr(), buffer);
    let original = std::mem::take(&mut literals[index]);
    assert_eq!(reader.pool().unwrap()[index], original);
}

#[test]
fn lazy_members_share_strings_after_the_reader_and_input_are_dropped() {
    let (members, mut literals) = {
        let bytes = PACKED_TWO_MODULES.to_vec();
        let mut reader = ZpkgReader::new(&bytes).unwrap();
        let meta = reader.metadata().unwrap();
        let loaded = reader.modules_lazy().unwrap();
        assert_eq!(reader.metadata().unwrap().namespaces, meta.namespaces);
        loaded
    };
    let first = &members[0].2;
    assert!(Arc::ptr_eq(&first.pool, &members[1].2.pool));
    assert_eq!(first.pool.len(), literals.len());
    for (index, entry) in literals.iter().enumerate() {
        assert_eq!(first.pool.lookup(index), Some(entry.as_str()));
    }
    literals.clear();
    for (module, ns, bodies) in members {
        assert!(bodies.contains_string(&ns));
        assert!(!bodies.decode_function(0, &module.functions[0]).unwrap().blocks.is_empty());
    }
}

#[test]
fn modules_lazy_defers_blocks_and_matches_eager_decode() {
    let eager = ZpkgReader::new(PACKED_TWO_MODULES).unwrap().modules().unwrap();
    let (lazy, shared_pool) = ZpkgReader::new(PACKED_TWO_MODULES)
        .unwrap()
        .modules_lazy()
        .unwrap();

    assert_eq!(eager.len(), lazy.len());
    for ((e_mod, e_ns), (l_mod, l_ns, bodies)) in eager.iter().zip(lazy.iter()) {
        assert_eq!(e_ns, l_ns);
        assert_eq!(e_mod.functions.len(), l_mod.functions.len());
        assert_eq!(bodies.len(), l_mod.functions.len());
        for (slot, (ef, lf)) in e_mod.functions.iter().zip(l_mod.functions.iter()).enumerate() {
            assert!(lf.blocks.is_empty(), "lazy stub must not decode blocks eagerly");
            assert_eq!(ef.name, lf.name);
            assert_eq!(ef.param_count, lf.param_count);
            assert_eq!(ef.ret_type, lf.ret_type);

            let decoded = bodies.decode_function(slot, lf).unwrap();
            assert_eq!(decoded.blocks.len(), ef.blocks.len());
            assert_eq!(decoded.branch_targets.len(), ef.branch_targets.len());
            assert_eq!(decoded.max_reg, ef.max_reg);
            assert_eq!(decoded.exception_table().len(), ef.exception_table().len());
            for (db, eb) in decoded.blocks.iter().zip(ef.blocks.iter()) {
                assert_eq!(db.label, eb.label);
                assert_eq!(db.instructions.len(), eb.instructions.len());
                for (di, ei) in db.instructions.iter().zip(eb.instructions.iter()) {
                    if let (
                        Instruction::ConstStr { idx: d_idx, dst: d_dst },
                        Instruction::ConstStr { idx: e_idx, dst: e_dst },
                    ) = (di, ei)
                    {
                        assert_eq!(d_dst, e_dst);
                        assert_eq!(
                            shared_pool[*d_idx as usize],
                            e_mod.string_pool[*e_idx as usize]
                        );
                    }
                }
            }
        }
        assert!(bodies.decode_function(bodies.len(), &l_mod.functions[0]).is_err());
    }
}
