use super::*;

// A function with three parameters. The middle parameter optionally has
// a string default and an attribute, so both padding and positions matter.
fn parameter_metadata_signature(annotated: bool) -> FuncSig {
    let pool = ["Example", "void", "string", "value", "Tag", "make_tag"];
    let mut bytes = Vec::new();
    bytes.extend(1u32.to_le_bytes()); // one SIGS row
    let flags: u8 = 1 | if annotated { 16 | 64 } else { 0 }; // is_static + [opt|attrs]
    bytes.push(flags);
    bytes.push(0); // function name (varint)
    bytes.push(3); // parameter count (varint)
    bytes.push(1); // return type (varint)
    if annotated {
        bytes.push(3); // min_arg (varint)
        bytes.push(0xff); // no params array
    }
    for index in 0..3 {
        bytes.push(2); // parameter type (varint)
        bytes.push(3); // parameter name (varint)
        if annotated {
            if index == 1 {
                bytes.push(5); // str default
                bytes.push(3); // pool[3] = "value"
            } else {
                bytes.push(0);
            }
        }
    }
    if annotated {
        bytes.push(0); // no method attributes
        for index in 0..3 {
            if index == 1 {
                bytes.push(1); // 1 param attr
                bytes.push(4); // Tag
                bytes.push(5); // make_tag
            } else {
                bytes.push(0);
            }
        }
    }
    let mut shared_pool = SharedStrPool::new(pool.len());
    read_sigs(&bytes, &pool, &mut shared_pool).unwrap().pop().unwrap()
}

#[test]
fn signature_elides_absent_parameter_metadata() {
    let signature = parameter_metadata_signature(false);
    assert_eq!(signature.param_count, 3);
    assert!(signature.param_defaults.is_empty());
    assert!(signature.param_attributes.is_empty());
}

#[test]
fn populated_parameter_metadata_preserves_all_positions() {
    let signature = parameter_metadata_signature(true);
    assert_eq!(signature.param_defaults, [
        (0, 0, String::new()), (5, 0, "value".into()), (0, 0, String::new()),
    ]);
    assert_eq!(signature.param_attributes.len(), 3);
    assert!(signature.param_attributes[0].is_empty());
    assert_eq!(signature.param_attributes[1][0].type_name, "Tag");
    assert_eq!(signature.param_attributes[1][0].factory_func, "make_tag");
    assert!(signature.param_attributes[2].is_empty());
}
