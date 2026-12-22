use anyhow::{bail, Result};
use super::{ZBC_MAGIC, ZPKG_MAGIC};

// ── zbc wire format version (mirror of the z42 writer's Major/Minor) ─────────
//
// Strict-pin policy (freeze-zbc-v1):
// reader accepts exactly major == ZBC_VERSION_MAJOR && minor == ZBC_VERSION_MINOR.
// Bumping either requires synchronized update of:
//   1. src/compiler/z42.package/src/BinaryFormat/ZbcFormat.z42 (ZbcVersion.Major / .Minor)
//   2. these two constants
//   3. docs/internals/src/formats/zbc.md "Minor changelog" table
//   4. the committed byte baselines — BOTH src/compiler/z42.package/tests/fixtures/zbc-format/ AND
//      src/compiler/z42.package/tests/fixtures/zpkg-format/; they regen by different commands
//
// ⚠️ This list is a convenience pointer, NOT the procedure. The procedure lives in
// docs/internals/src/devinfra/format-bump.md §一 — notably the self-check
// (`cargo test --lib`, unfiltered) and step 9 (regen the zpkg-format fixtures,
// which `xtask build test` does NOT touch). **Do not grow this comment into a
// second copy of that doc**; it already rotted once:
//
// 🔴  （type-section-flags2-and-struct-fields）：四条里有两条指向不存在的东西 ——
// 第 1 条指 `src/compiler/z42.IR/BinaryFormat/ZbcWriter.cs`（**C# 编译器已整体
// 删除**），第 4 条指 `src/compiler/z42.package/tests/fixtures/zbc-format/generate-fixtures.sh`（**该脚本不存在**）。
// 这就是「摘录一份规范放进代码注释」的必然结局：正本更新了，副本不会跟。

pub const ZBC_VERSION_MAJOR: u16 = 1;
// add-test-timeout-attribute: TIDX v=3 carries per-test
// `timeout_ms: i32` after each TestEntry's TestCase array. 0 = no
// override (runner default applies); positive = per-test wallclock
// cap in ms. Strict-pin policy: pre-1.9 zbc no longer readable.
// add-attribute-reflection (C3): bumped to 1.10 — TYPE section adds
// per-class user-attribute refs (u16 count + (type-name, factory-func) str-idx
// pairs) after the type-param block. See read_type_section below.
// add-attribute-reflection-methods (C3b): bumped to 1.11 — SIGS
// section adds the same per-function attr refs after the type-param block.
// add-reflection-type-flags: bumped to 1.12 — TYPE section appends
// a class-shape flags byte (abstract/sealed/struct/record) per class record.
// add-reflection-static-fields: bumped to 1.13 — TYPE section
// appends a static-fields block (u16 count + per-field) after the flags byte.
// add-field-attribute-reflection: bumped to 1.14 — each field record
// (instance + static block) appends a per-field attr-ref block after type_str.
// add-parameter-attribute-reflection: bumped to 1.15 — each SIGS
// function record appends, after the method-level attr block, a per-parameter
// attr-ref block (param_count blocks of u16 count + (type, factory) pairs).
// add-reflection-array-element-type: bumped to 1.16 — ArrayNew /
// ArrayNewLit append an element-type-name string-pool index (`element_type`),
// stored on the runtime ArrayObject so arr.GetType().GetElementType() is non-erased.
// add-reflection-get-interfaces: bumped to 1.17 — TYPE section appends
// a per-class interface block (u16 count + name str idx[]) after the static-fields
// block. Loaded into TypeDescCold.interfaces; surfaced by Type.GetInterfaces().
// add-reflection-generic-type-definition: bumped to 1.18 — new Typeof
// opcode (0x73) carries structured generic instantiation args (TypeName str idx +
// u8 count + str idx[]), replacing the __typeof builtin. Surfaces
// Type.IsGenericTypeDefinition / GetGenericTypeDefinition + fixes GetGenericArguments.
// add-reflection-interface-class-predicates: bumped to 1.19 —
// interfaces now emit a (minimal) TYPE entry; class_flags byte gains bit4 =
// interface. Surfaces Type.IsInterface + excludes interfaces from Type.IsClass.
// add-reflection-assignable-from: bumped to 1.20 — TYPE-section
// interface block now stores fully-qualified interface names (was bare).
// Real interface handles from GetInterfaces() + robust interface identity for
// is/as/IsAssignableFrom. Structure unchanged; field semantics bare→FQ.
// reencode-strs-segment-dict: bumped to 1.21 — STRS re-encoded as a
// segment dictionary. Layout: segCount u32 + (varint segLen + utf8)×segCount +
// strCount u32 + (varint segN + varint segIdx×segN)×strCount. Each pooled string
// is the '.'-join of its segment sequence. Removes the redundant per-string
// offset field and dedups namespace prefixes (−44% STRS on z42.core). String
// pool indices (how other sections reference strings) are unchanged.
// add-enum-type-metadata (unify-type-metadata P1-a): bumped to 1.22 —
// enum types now emit a TYPE-section entry with CLASS_FLAG_ENUM (bit5) and a
// trailing enum-member block (member_count:u16 + (name_idx:u32, value:i64)×n),
// gated on the flag so non-enum class records are byte-unchanged. Backs
// Type.IsEnum + Enum.GetNames/GetValues/GetName + typeof(EnumType).
// add-member-visibility (unify P1-b): bumped to 1.23 - TYPE field
// blocks (instance + static) gain a trailing visibility:u8 per field; SIGS gains a
// visibility:u8 after is_static. 0=public/1=private/2=protected. Backs
// FieldInfo.IsPublic/IsPrivate + MethodInfo.IsPublic/IsPrivate.
// add-method-modifiers (unify P1-c): bumped to 1.24 - SIGS gains a
// method_flags:u8 after visibility (bit0=virtual/bit1=abstract). Backs
// MethodInfo.IsVirtual (authoritative) + IsAbstract.
// add-param-metadata (unify P1-d): bumped to 1.25 - SIGS gains min_arg:u16
// + params_from:u8 after method_flags; each param gains name_str_idx:u32 + default_kind:u8
// (+payload). Backs ParameterInfo.IsOptional/IsParams/Name/DefaultValue.
// add-delegate-metadata (unify P1-e): bumped to 1.26 - class_flags
// bit6=delegate (delegate-as-class TYPE entry + synthesized Invoke stub; no
// extra payload, semantics-extension bump per the 1.19 interface precedent).
// stabilize-dispatch-keys (方案A): bumped to 1.27 - no wire-layout
// change; dispatch keys now full-signature mangled for every method, so
// CallInstr/VCall operand strings + SIGS method names are globally re-keyed.
// The version bump exists to trigger ci-bootstrap's two-generation self-host
// (coupled with zpkg 0.32) which rebuilds the whole tree consistently.
// fix-crosspkg-interface-impl: bumped to 1.28 - interface TYPE
// entries gain a trailing method-signature block (CLASS_FLAG_INTERFACE gated:
// mcount:u16 + (name:u32, ret:u32, pcount:u8, ptype:u32×pc)×n) so the compiler
// can restore imported interface methods from dep zpkgs (abstract iface methods
// have no body → absent from SIGS; EXPT was dropped). Coupled with zpkg 0.33.
// add-escape-analysis-stack-alloc: bumped to 1.29 - ObjNew / ArrayNew
// / ArrayNewLit encodings each gain a trailing u8 stack-alloc flag (1 = frame
// arena / 0 = heap), set by the escape-analysis compiler pass. Coupled with zpkg 0.34.
// impl-sealed-semantics-devirt: bumped to 1.30 - SIGS method_flags:u8
// gains bit2=sealed (METHOD_FLAG_SEALED) for `sealed override` / `sealed` methods.
// Byte layout unchanged (bit was reserved-0); semantics-extension bump so a 1.29
// reader can't silently misread bit2 (strict-pin divergence guard). Backs
// MethodInfo.IsSealed + compiler sealed-receiver devirtualization. Coupled with zpkg 0.35.
//
// add-struct-value-semantics A-use: bumped to 1.31 — TYPE section gains
// a value-struct layout block (size + typed reference bitmap, Flags bit2 gated) and
// z42c begins emitting StructAlloc/Copy/FieldGet/SetPrim. Coupled with zpkg 0.36.
//
// add-struct-heap-inline P3b: bumped to 1.32 — TYPE section gains a
// **composed inline-struct layout block** (same shape as the struct block; the
// class's object-relative inline byte-region size + reference bitmap), present when
// class_flags & CLASS_FLAG_HAS_INLINE_STRUCT (bit7=0x80), following the struct block.
// Delivers `TypeDescCold.inline_layout` for `class C { Point pt; }`. Coupled with zpkg 0.37.
//
// enforce-class-access: bumped to 1.33 — TYPE section gains a **class
// declaration visibility byte** (0=public/1=private/2=protected/3=internal),
// immediately following the class_flags u8 (every TYPE record grows by 1 byte).
// The compiler's cross-package `internal`-class reference enforcement reads it; the
// VM currently reads-and-discards it (no class-visibility reflection surface yet).
// Coupled with zpkg 0.38.
//
// unify-object-byte-layout PR-1: bumped to 1.34 — TYPE section gains a
// **full object field layout block** for normal reference classes (not struct /
// interface / enum / delegate). Layout: object_size:u32 + field_count:u16 +
// (field_off:u32, field_size:u32, field_kind:u8)×n + ref_count:u16 +
// (ref_off:u32, ref_kind:u8)×m — every direct field's byte offset/size/kind at 8B
// reference width (C# endpoint) + flattened 8B reference bitmap. Follows the inline
// block, gated by a derived predicate (class flags U8 is full). Delivers
// `TypeDescCold.object_layout` (dormant; PR-2 consumes it to replace `slots`).
// Coupled with zpkg 0.39.
//
// unify-object-byte-layout PR-3 chunk 2a: bumped to 1.35 — TYPE object
// block **direct-field FieldKinds refinement**: the coarse `ArrRef` (=2) is split into
// `GcRefArray` (=4, array `T[]`) and `GcRefClosure` (=5, delegate/func/unresolved) so
// the runtime (chunk 2b) can safely inline object/array refs as 8B pointers while
// keeping non-ArrRef refs (Value::Closure/FuncRef) in the side-table. Only the object
// block's direct-field `field_kinds` bytes change; size/align/ref-bitmap/struct block
// are byte-identical. Runtime is dormant (compose_object_layout maps 4/5 to the coarse
// ArrRef side-table path); chunk 2b consumes it. Coupled with zpkg 0.40. See design D17.
//
// add-generic-methods: bumped to 1.36 — method-level generic type_args.
// New opcodes: MethodTypeArg (0xB2), MethodDefault (0xB3), CallGeneric (0xB4),
// VCallGeneric (0xB5). Non-generic Call/VCall (0x50/0x52) encoding unchanged
// (byte-identical); generic calls carry a `method_type_args` string list (count u16
// + pool idx u32×) between the method token and args. Coupled with zpkg 0.41.
// fix-generic-array-value-zero-init (方案 C): bumped to 1.37 — ArrayNew
// encoding gains a trailing type-param reference: type_param_kind (u8: 0=none /
// 1=method-level / 2=class-level) + (type_param_index+1) (u16, biased so -1/none → 0),
// after the escape-analysis stack-alloc flag. When kind!=0 the VM resolves the
// generic element to a concrete type via frame.method_type_args / receiver.type_args
// and initialises value-type array slots with the type's zero (not Null). Non-generic
// ArrayNew emits kind=0/index=-1 (tail bytes 00 00 00) — semantics unchanged.
// ArrayNewLit is NOT changed (all slots literal-written, no null-tail bug). Coupled with zpkg 0.42.
// encode-ctorless-objnew: bumped to 1.39 — ObjNew appends a
// `ctor_known` u8 after `stack_alloc`. It is a POSITIVE marker: the compiler
// sets it only when, after whole-package assembly, the ctor name is visible in
// (all functions emitted by this package) ∪ DependencyIndex. The runtime uses it
// to tell "the constructor should be here but cannot be resolved" (dependency
// version skew → MissingSymbolException) apart from "this class simply has no
// constructor" (zero-initialize as before). Absence of the bit is the
// conservative state, so behaviour is unchanged wherever it is not set.
// fix-call-arity-skew: bumped to 1.40 — SIGS `method_flags` gains
// bit3 = METHOD_FLAG_SRET (the function returns a blob value struct, so its
// physical signature carries a hidden trailing return slot not counted in
// `param_count`). Wire layout unchanged; the new bit's meaning is what forces the
// bump: pre-1.40 artifacts leave it 0, and the runtime's exact call-arity check
// would reject every struct-returning call in them.
// fix-imported-iface-static-fidelity: bumped to 1.41 — the TYPE-section
// interface-method block (CLASS_FLAG_INTERFACE gated) gains a per-method
// `is_static:u8` after `pcount`, before `ptype`s (mirrors the SIGS is_static byte).
// Interface methods previously carried no modifier bits, so a `static abstract`
// member's static-ness was lost (dropped to false) end-to-end, forcing the
// compiler's cross-package interface-satisfaction check to skip imported interfaces
// (#636 stopgap). The runtime consumes the byte to keep the cursor aligned (vtable
// dispatch ignores it); IfaceMethodSig now carries it for faithful metadata.
// assoc-type-crosspkg: bumped to 1.42 — cross-package associated types.
// (1) The constraint bundle gains bit7 = has_assoc_binding (assoc_count:u8 +
// (name_idx:u32, type_idx:u32)×n, after the interface list), carrying a
// `where T:IEnum<Item=int>` binding. (2) Every TYPE record gains an always-present
// trailing unified assoc block (assoc_count:u16 + (name_idx:u32, type_idx:u32)×n):
// interfaces write (Item, "") = declared associated-type names, classes write
// (Item, int) = their bindings. None of these three data pieces were on the wire
// before, so cross-package associated types were fully lost, forcing three
// IsImported guards in the compiler. Associated types are compile-time only; the
// runtime consumes both new payloads for cursor alignment (does not validate them).
//
// fix-ref-lvalue-addressing: bumped to 1.43 — z42c starts emitting
// LoadElemAddr (0xA1) / LoadFieldAddr (0xA2) for `ref arr[i]` / `ref obj.f`.
// drop-short-primitive-aliases: bumped to 1.44 — **string-pool content
// change**, no layout change. The compiler's canonical primitive spelling moves from
// the short aliases (`i8`/`i16`/`u8`/`u16`/`u32`/`u64`) to the C# keywords
// (`sbyte`/`short`/`byte`/`ushort`/`uint`/`ulong`), so every type name written into
// SIGS / TYPE / FUNC changes accordingly; `Tag.FromName` rebinds the narrow integer
// family onto the keywords (return-type tags stay one-for-one, and the keyword
// spellings that used to fall through to Object(0x20) now get their correct tag).
// type-section-flags2-and-struct-fields: bumped to 1.45 — the TYPE record
// gains (1) an **always-present `class_flags2:u16`** right after `visibility`, and
// (2) a `class_flags2` bit0-gated **per-field struct layout table** after the struct
// reference-bitmap block (`field_count:u16 + (off:u32, size:u32, kind:u8)×n`, parallel
// to `fields`). Both are **A-support**: written, symmetrically consumed by both readers,
// used by nobody yet (same discipline as the 1.34 object block's dormant metadata).
//
// Why a second flags word: `class_flags` is a u8 with all 8 bits taken. Running out
// already cost something concrete — the 1.33/1.34 object block had to be gated by a
// **derived predicate** mirrored on both sides instead of a flag bit.
// retire-tidx: bumped to 1.47 — the TIDX section is gone (tests are discovered by
// runtime reflection in z42.harness, so the compiler no longer writes a test index), and `MkClos`
// drops its always-zero trailing u8 (the former stack-alloc flag; closures are always heap).
// fix-interface-overload-dispatch: bumped to 1.48 — `class_flags2` bit1 gates an
// interface-slot table at the end of each TYPE record (slot key → implementing method key);
// interface call sites name the slot key in `VCall.Method`.
// 1.49: source static interface calls emit LoadMethodWitness and a bound function in CallGeneric.
// #2065: TYPE class_flags2 bit2 gates a trailing inline union layout graph.
// 1.51: compact wire — FUNC flags (u8/u16 reg+blk, conditional exc, block_lens, no typ/void-dst,
//   ConstI64=0x06, ZigZag svarint32/64, varint pool/tokens); SIGS flags + varint; REGT 4-bit nibbles;
//   STRS drops dead block labels.
// cleanup-zbc-zpkg-format: bumped to 1.52 — drop write-only IMPT and EXPT
// sections from standalone .zbc (now 6 fixed sections: NSPC/STRS/TYPE/SIGS/FUNC/REGT
// + optional DBUG). Coupled with zpkg 0.58.
// 1.53: TYPE/SIGS dependent generic bounds store a count followed by name indices.
// 1.54: register counts live in REGT; DBUG uses deltas and file changes.
pub const ZBC_VERSION_MINOR: u16 = 54;

// ── zpkg wire format version (mirror of C# ZpkgWriter.VersionMajor/Minor) ────
//
// Strict-pin policy (freeze-zpkg-v0). Same coupling rules as zbc:
// reader accepts exactly major == ZPKG_VERSION_MAJOR && minor == ZPKG_VERSION_MINOR.
// Additionally, zbc minor bump REQUIRES zpkg minor bump (strong coupling per
// docs/internals/src/formats/zpkg.md). See docs/internals/src/devinfra/format-bump.md for the bump
// procedure (zbc bump → 4 zbc steps + 4 zpkg steps in the same commit).

pub const ZPKG_VERSION_MAJOR: u16 = 0;
// aggregate-zpkg-tidx: bumped to 0.11 to match ZpkgWriter; the
// only zpkg wire-format delta is the per-module trailing `tidx_len: u32 +
// tidx_data` after REGT inside MODS. Reader for those new fields lives
// below in `read_mods_section` (returns 3-tuple incl. raw TIDX bytes);
// `loader::load_zpkg_bytes` aggregates entries with cumulative function +
// string-pool offsets so the public DecodedProgram.test_index resolves
// against the merged module's index space.
// add-attribute-reflection (C3): bumped to 0.12 to mirror ZpkgWriter,
// coupled with inner zbc 1.10 (per-class attribute refs). Outer zpkg layout
// unchanged; bump tracks the inner zbc format change per the coupling rule.
// add-attribute-reflection-methods (C3b): bumped to 0.13, coupled
// with inner zbc 1.11 (per-function attr refs).
// add-reflection-type-flags: bumped to 0.14, coupled with inner
// zbc 1.12 (TYPE section class-shape flags byte).
// add-reflection-static-fields: bumped to 0.15, coupled with inner
// zbc 1.13 (TYPE section static-fields block).
// add-field-attribute-reflection: bumped to 0.16, coupled with inner
// zbc 1.14 (per-field attr-ref block).
// add-parameter-attribute-reflection: bumped to 0.17, coupled with
// inner zbc 1.15 (per-parameter attr-ref block in SIGS).
// add-reflection-array-element-type: bumped to 0.18, coupled with
// inner zbc 1.16 (ArrayNew/ArrayNewLit element-type field).
// add-reflection-get-interfaces: bumped to 0.19, coupled with inner
// zbc 1.17 (TYPE section per-class interface block).
// add-reflection-generic-type-definition: bumped to 0.20, coupled with
// inner zbc 1.18 (new Typeof opcode w/ structured generic args).
// add-reflection-interface-class-predicates: bumped to 0.21, coupled
// with inner zbc 1.19 (interfaces emit minimal TYPE entry; class_flags bit4).
// add-reflection-assignable-from: bumped to 0.22, coupled with inner
// zbc 1.20 (TYPE-section interface block stores FQ names).
// add-params-varargs: bumped to 0.23 (zpkg-only; inner zbc unchanged).
// TSIG method/function records gain a trailing paramsFrom byte (0xFF = none)
// right after the existing paramCount byte, before the per-parameter entries.
// add-indexed-zpkg-min-patch: bumped to 0.24 (zpkg-only; inner zbc
// unchanged; packed byte layout unchanged). Indexed mode redefined: main file =
// packed sections minus MODS plus FILE (per file: ns/src/srcHash pool idx +
// fnCount u16 + firstSig u32 + zbcHash pool idx — BLAKE3-128 hex of the
// scattered self-contained fullMode <stem>.zbc). VM loads indexed via the
// path-aware loader (scattered zbc verified against zbcHash).
// reencode-strs-segment-dict: bumped to 0.25, coupled with inner zbc
// 1.21 (STRS segment-dict re-encoding). Outer zpkg section layout unchanged; the
// STRS section body — shared with .zbc via the same reader — carries the new
// segment-dict encoding. Also applies to the .zsym sidecar's symPool STRS.
// add-enum-type-metadata: bumped to 0.26, coupled with inner zbc 1.22
// (TYPE-section enum member block). Outer zpkg layout unchanged.
// add-member-visibility: bumped to 0.27, coupled inner zbc 1.23
// (TYPE/SIGS member visibility). Outer zpkg layout unchanged.
// add-method-modifiers: bumped to 0.28, coupled inner zbc 1.24
// (SIGS +method_flags:u8). Outer zpkg layout unchanged.
// add-param-metadata: bumped to 0.29, coupled inner zbc 1.25.
// add-delegate-metadata: bumped to 0.30, coupled inner zbc 1.26.
// drop-tsig-expt (unify P3): bumped to 0.31 - zpkg top-level EXPT + TSIG sections
// removed (EXPT write-only; TSIG superseded by TsigReconcile.Rebuild from TYPE/SIGS). IMPL kept.
// stabilize-dispatch-keys (方案A): bumped to 0.32, coupled inner zbc 1.27.
// Dispatch keys are now a pure function of each method's own signature (always
// full-signature mangled; protocol-exempt names stay bare), so exported method
// names / SIGS / embedded zbc CallInstr operands are globally re-keyed. Outer
// zpkg layout unchanged. The bump triggers ci-bootstrap's version-diff gate →
// two-generation self-host rebuilds the whole tree onto the stable keys.
// fix-crosspkg-interface-impl: bumped to 0.33, coupled inner zbc 1.28
// (interface TYPE entries gain a method-signature block; see zbc changelog).
// Outer zpkg layout unchanged.
// add-offline-symbolication : the SymOnly (.zsym) sidecar MDBG layout
// changed WITHIN minor 33 (per-module now carries `funcCount + per-func
// frameName_idx[]` before the dbug blob so `.zsym` self-maps func-name → line
// table for offline `z42d symbolicate`). NOT a minor bump: MDBG lives only in the
// ephemeral, co-versioned `.zsym` (regenerated every release build, not a
// distributed stable artifact); writer + this reader land together; regular zpkg
// bytes are unchanged. read_mdbg_section skips the frame-name idxs (runtime merges
// sidecar line tables by index, names come from the main zpkg).
// add-escape-analysis-stack-alloc: bumped to 0.34, coupled inner zbc 1.29
// (ObjNew/ArrayNew/ArrayNewLit gain a trailing u8 stack-alloc flag). Outer zpkg
// layout unchanged; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// impl-sealed-semantics-devirt: bumped to 0.35, coupled inner zbc 1.30
// (SIGS method_flags bit2=sealed). Outer zpkg layout unchanged; the bump triggers
// ci-bootstrap's version-diff two-gen self-host.
//
// add-struct-value-semantics A-use: bumped to 0.36, coupled inner zbc
// 1.31 (TYPE value-struct layout block + blob value-type instruction emission).
// add-struct-heap-inline P3b: bumped to 0.37, coupled inner zbc 1.32
// (TYPE composed inline-struct layout block, Flags bit7 gated). Outer zpkg layout
// unchanged; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// enforce-class-access: bumped to 0.38, coupled inner zbc 1.33 (TYPE
// class-declaration visibility byte). Outer zpkg layout unchanged; the bump triggers
// ci-bootstrap's version-diff two-gen self-host.
// unify-object-byte-layout PR-1: bumped to 0.39, coupled inner zbc 1.34
// (TYPE full object field layout block for normal reference classes). Outer zpkg
// layout unchanged; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// unify-object-byte-layout PR-3 chunk 2a: bumped to 0.40, coupled inner zbc
// 1.35 (TYPE object-block direct-field FieldKinds refinement: coarse ArrRef split into
// GcRefArray/GcRefClosure so the runtime can safely inline object/array refs in chunk
// 2b). Outer zpkg layout unchanged; the bump triggers ci-bootstrap's version-diff
// two-gen self-host.
// add-generic-methods: bumped to 0.41, coupled inner zbc 1.36 (method-level
// generic type_args new opcodes; non-generic calls byte-identical). Outer zpkg layout
// unchanged; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// fix-generic-array-value-zero-init: bumped to 0.42, coupled inner zbc 1.37
// (ArrayNew trailing type-param reference for generic value-type zero-init). Outer zpkg
// layout unchanged; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// encode-ctorless-objnew: bumped to 0.44 — embeds zbc 1.39 (ObjNew
// gains the trailing `ctor_known` u8). No zpkg-outer layout change.
// fix-call-arity-skew: bumped to 0.45 — embeds zbc 1.40 (SIGS
// method_flags bit3 = sret). No zpkg-outer layout change.
// fix-imported-iface-static-fidelity: bumped to 0.46 — embeds zbc 1.41
// (interface-method block gains is_static:u8). No zpkg-outer layout change; the bump
// triggers ci-bootstrap's version-diff two-gen self-host.
// assoc-type-crosspkg: bumped to 0.47 — embeds zbc 1.42 (constraint bundle
// bit7 + TYPE unified assoc block, cross-package associated types). No zpkg-outer
// layout change; the bump triggers ci-bootstrap's version-diff two-gen self-host.
// fix-ref-lvalue-addressing: bumped to 0.48 — embeds zbc 1.43.
// drop-short-primitive-aliases: bumped to 0.49 — embeds zbc 1.44
// (canonical primitive spelling short-name -> C# keyword). No zpkg-outer layout change;
// the bump triggers ci-bootstrap's version-diff two-gen self-host.
// type-section-flags2-and-struct-fields: bumped to 0.50 — embeds zbc 1.45
// (TYPE record: always-present class_flags2 + gated per-field struct layout table).
// Outer layout unchanged.
// precise-pkg-refs: bumped to 0.52 — DEPS entries gain `u32 symCount; u32×symIdx`
// (referenced type / free-function full names defined by that dependency) for precise lazy routing.
// retire-tidx: bumped to 0.53 — embeds zbc 1.47; each MODS module record drops its
// trailing `tidx_len: u32 + tidx_data` (four length-prefixed bodies: func/type/dbug/regt).
// fix-interface-overload-dispatch: bumped to 0.54 — embeds zbc 1.48 (TYPE interface-slot
// table). Outer layout unchanged.
// 0.55 embeds zbc 1.49 (static interface witnesses).
// #2065: 0.56 embeds zbc 1.50.
// 0.57 embeds zbc 1.51 (compact FUNC/SIGS/REGT/STRS wire format).
// cleanup-zbc-zpkg-format: bumped to 0.58 — embeds zbc 1.52 (IMPT/EXPT dropped);
// MODS drops dead src/src_hash fields; indexed FILE drops redundant ns and dead
// src_hash fields (indexed loader reads namespace from each scattered .zbc).
// 0.59 embeds zbc 1.53 and uses the same dependent bounds in indexed SIGS.
// 0.60 embeds zbc 1.54. FILE points to loose zbc; MODS consumes SIGS in order;
// DEPS drops namespace copies; IMPL references local SIGS.
pub const ZPKG_VERSION_MINOR: u16 = 60;

// ── Strict-pin header verification ────────────────────────────────────────────
//
// The reader accepts exactly one (major, minor) — the pinned writer version.
// These helpers centralize the magic + exact major/minor guard that was formerly
// copy-pasted across the full-mode readers. Error strings are byte-identical to
// the former inline checks (asserted by the `*_rejects_*` tests in
// reader/reader_tests.rs); callers still read `flags` / `sec_count` + any SymOnly
// handling themselves, since those diverge per reader.

/// Reject truncated data, wrong magic, or any zbc major/minor ≠ the pinned writer
/// version. Used by [`crate::reader::read_zbc`].
pub(crate) fn verify_zbc_version(data: &[u8]) -> Result<()> {
    if data.len() < 16 { bail!("zbc file too short") }
    if &data[0..4] != ZBC_MAGIC { bail!("not a binary zbc (bad magic)") }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    // Strict-pin policy (freeze-zbc-v1): exact match with writer.
    // Pre-1.0 z42 doesn't keep older zbc minor readable; regen via xtask regen.
    if major != ZBC_VERSION_MAJOR {
        return Err(FormatVersionMismatch::zbc_major(major).into());
    }
    if minor != ZBC_VERSION_MINOR {
        return Err(FormatVersionMismatch::zbc_minor(minor).into());
    }
    Ok(())
}

/// Reject truncated data, wrong magic, or any zpkg major/minor ≠ the pinned
/// writer version. Shared by the full-mode readers `read_zpkg_meta` /
/// `read_zpkg_modules` / `read_zpkg_file_entries` (each still reads `flags` /
/// `sec_count` + its own SymOnly handling afterward). The magic-only readers
/// (`read_zpkg_impl_pairs` / `read_zpkg_namespaces`) intentionally do not use it.
pub(crate) fn verify_zpkg_version(data: &[u8]) -> Result<()> {
    if data.len() < 16 { bail!("zpkg file too short") }
    if &data[0..4] != ZPKG_MAGIC { bail!("not a binary zpkg (bad magic)") }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    // Strict-pin policy (freeze-zpkg-v0): exact match with writer.
    // Pre-1.0 z42 doesn't keep older zpkg minor readable; regen via
    // xtask build stdlib.
    if major != ZPKG_VERSION_MAJOR {
        return Err(FormatVersionMismatch::zpkg_major(major).into());
    }
    if minor != ZPKG_VERSION_MINOR {
        return Err(FormatVersionMismatch::zpkg_minor(minor).into());
    }
    Ok(())
}

// ── typed format-version mismatch (fix-version-mismatch-diagnosis) ──
//
// Why a distinct error type rather than the former `bail!("…")` strings: the
// strict-pin policy above makes a version mismatch **unrecoverable** — a z42vm
// can read exactly one format generation, so a mismatched .zpkg can never be
// substituted or partially used. Callers that (correctly) downgrade an ordinary
// "could not read this artifact" to a warning must NOT do so here: continuing
// boots a world without a stdlib and the failure resurfaces much later as a
// bogus `undefined function Std.…` (older runtimes hung outright). `app.rs`
// downcasts this type out of the anyhow chain to tell the two apart.
//
// Display strings are byte-identical to the former inline `bail!`s (asserted by
// `reader/reader_tests.rs`), so existing diagnostics and user-facing text are
// unchanged — only the *type* is new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatKind { Zbc, Zpkg }

/// A .zbc / .zpkg whose format version is not the one this runtime is pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatVersionMismatch {
    pub kind: FormatKind,
    /// The version found in the file's header.
    pub found: (u16, u16),
    /// The version this runtime writes (and therefore the only one it reads).
    pub writer: (u16, u16),
    /// True when the *major* differs (a harder break than a minor bump).
    pub major_differs: bool,
}

impl FormatVersionMismatch {
    fn zbc_major(major: u16) -> Self {
        Self { kind: FormatKind::Zbc, found: (major, 0), writer: (ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR), major_differs: true }
    }
    fn zbc_minor(minor: u16) -> Self {
        Self { kind: FormatKind::Zbc, found: (ZBC_VERSION_MAJOR, minor), writer: (ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR), major_differs: false }
    }
    fn zpkg_major(major: u16) -> Self {
        Self { kind: FormatKind::Zpkg, found: (major, 0), writer: (ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR), major_differs: true }
    }
    fn zpkg_minor(minor: u16) -> Self {
        Self { kind: FormatKind::Zpkg, found: (ZPKG_VERSION_MAJOR, minor), writer: (ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR), major_differs: false }
    }

    /// The command that regenerates artifacts of this kind against this runtime.
    pub fn remedy(&self) -> &'static str {
        match self.kind {
            FormatKind::Zbc => "xtask regen",
            FormatKind::Zpkg => "xtask build stdlib",
        }
    }
}

impl std::fmt::Display for FormatVersionMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Byte-identical to the pre- inline `bail!` strings.
        match (self.kind, self.major_differs) {
            (FormatKind::Zbc, true) => write!(
                f, "zbc major {} not supported (writer is at {})", self.found.0, self.writer.0),
            (FormatKind::Zbc, false) => write!(
                f, "zbc minor {} not supported (writer is at {}); regen via xtask regen",
                self.found.1, self.writer.1),
            (FormatKind::Zpkg, true) => write!(
                f, "zpkg major {} not supported (writer is at {})", self.found.0, self.writer.0),
            (FormatKind::Zpkg, false) => write!(
                f, "zpkg minor {} not supported (writer is at {}.{}); regen via xtask build stdlib",
                self.found.1, self.writer.0, self.writer.1),
        }
    }
}

impl std::error::Error for FormatVersionMismatch {}

/// Find a [`FormatVersionMismatch`] anywhere in an error chain (the readers wrap
/// it in `.context(…)` on the way out).
pub fn as_version_mismatch(e: &anyhow::Error) -> Option<&FormatVersionMismatch> {
    e.chain().find_map(|c| c.downcast_ref::<FormatVersionMismatch>())
}
