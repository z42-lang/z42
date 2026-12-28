use crate::object::{string, Str, Value};
use crate::vm::VmContext;
use anyhow::Result;
use crate::exec::builtin_abi::BuiltinError;

/// string.ToCharArray() — bulk materialise the whole `char[]` in ONE native
/// call (vs the per-char `CharAt` loop, which pays a builtin dispatch per
/// character). args: [this: str]
///
/// add-native-str-indexof (script-first experiment): exposes the backing
/// characters as a single primitive so string algorithms can be written in
/// SCRIPT over `arr[i]` (the `ArrayGet` opcode) instead of `CharAt` (a builtin
/// call) — the C# "string ops in managed code over a char buffer" model.
pub(crate) fn str_to_chars(ctx: &VmContext, s: &Str) -> Value {
    let s: &str = s;
    // One PRIM `char[]` block, decoded straight into it (perf-array-alloc-direct: no staging
    // `Vec<Value>`).
    let n = s.chars().count();
    let heap = ctx.heap();
    crate::object::ArrayObject::alloc_typed_iter(heap, crate::object::ElemType::char(), n, s.chars().map(Value::Char))
}

/// Returns the number of UTF-8 bytes in the string. O(1).
///
/// review.md C11.1 (option 4): non-breaking sibling to
/// `Length`. `Length` keeps the existing char-count (Unicode scalar)
/// semantics — `"你好".Length == 2`. `ByteLength` reports the underlying
/// UTF-8 byte storage — `"你好".ByteLength == 6` — for hot paths that
/// need O(1) size queries (allocation sizing, network framing, hashing).
/// args: [this: str]
pub(crate) fn str_byte_length(s: &Str) -> i64 {
    s.len() as i64
}

/// The string access builtins on ABI v2 (`string.Length`, `s[i]` / `CharAt`): typed, no
/// frame when folded — the hottest `[Native]` calls of string-processing code.
#[z42_rs::builtins]
pub(crate) mod typed {
    use crate::exec::builtin_abi::BuiltinError;
    use crate::vm::VmContext;
    use crate::object::{string, Str};

    /// Number of Unicode scalar values. O(1) amortised via the per-string metadata
    /// cache (`str_meta`, perf-str-char-index): the z42c lexer queries `src.Length` once
    /// per character, which would be O(n²) with a fresh count each time.
    #[builtin(name = "__str_length", this = "get_Length", pure)]
    pub(crate) fn str_length(this: &Str) -> i64 {
        string::char_len(this) as i64
    }

    /// The char at scalar index `i`. O(1) amortised: ASCII strings index bytes directly,
    /// others use a cached char → byte offset table (`str_meta`). Out of range (negative
    /// included) → `IndexOutOfRangeException`, as .NET's `s[i]`.
    #[builtin(name = "__str_char_at", this = "CharAt", pure)]
    pub(crate) fn str_char_at(this: &Str, i: i64) -> Result<char, BuiltinError> {
        usize::try_from(i).ok()
            .and_then(|i| string::char_at(this, i))
            .ok_or_else(|| BuiltinError::IndexOutOfRange(format!(
                "index {i} is out of range for a string of length {}", string::char_len(this))))
    }
    /// `ToCharArray()` — 一个 PRIM char[] 块,解码直写。
    #[builtin(name = "__str_to_chars", this = "ToCharArray")]
    pub(crate) fn to_chars(ctx: &VmContext, s: &Str) -> crate::object::Value {
        super::str_to_chars(ctx, s)
    }

    /// UTF-8 字节数,O(1)(`"你好".ByteLength == 6`)。
    #[builtin(name = "__str_byte_length", this = "get_ByteLength", pure)]
    pub(crate) fn byte_length(s: &Str) -> i64 { super::str_byte_length(s) }

    /// 第 `i` 个 UTF-8 字节，O(1)；越界抛 `IndexOutOfRangeException`。
    #[builtin(name = "__str_byte_at", this = "ByteAt", pure)]
    pub(crate) fn str_byte_at(this: &Str, i: i64) -> Result<i64, BuiltinError> {
        let bytes = this.as_bytes();
        usize::try_from(i)
            .ok()
            .and_then(|idx| bytes.get(idx).copied())
            .map(i64::from)
            .ok_or_else(|| {
                BuiltinError::IndexOutOfRange(format!(
                    "byte index {i} is out of range for a string of byte length {}",
                    bytes.len()
                ))
            })
    }

    #[builtin(name = "__str_index_of_any_ascii", this = "IndexOfAnyAscii", pure)]
    pub(crate) fn index_of_any_ascii(text: &Str, candidates: &Str) -> Result<i64, BuiltinError> {
        let mask = ascii_mask(candidates)?;
        if mask == 0 { return Ok(-1); }
        // A matched ASCII byte is always on a scalar boundary.
        let Some(index) = ascii_match(text.as_bytes(), mask) else {
            return Ok(-1);
        };
        if text.is_known_ascii() {
            return Ok(index as i64);
        }
        Ok(text[..index].chars().count() as i64)
    }

    #[derive(Clone, Copy)]
    struct AsciiMaskCache {
        len: u8,
        buf: [u8; 64],
        mask: u128,
    }

    impl AsciiMaskCache {
        const EMPTY: Self = Self { len: 0, buf: [0; 64], mask: 0 };
    }

    thread_local! {
        static LAST_ASCII_MASK: std::cell::Cell<AsciiMaskCache> = const {
            std::cell::Cell::new(AsciiMaskCache::EMPTY)
        };
    }

    fn ascii_mask(candidates: &Str) -> Result<u128, BuiltinError> {
        let bytes = candidates.as_bytes();
        let len = bytes.len();
        if len == 0 {
            return Ok(0);
        }
        if len <= 64 {
            let hit = LAST_ASCII_MASK.with(|cell| {
                let cached = cell.get();
                if cached.len as usize == len && &cached.buf[..len] == bytes {
                    Some(cached.mask)
                } else {
                    None
                }
            });
            if let Some(mask) = hit {
                return Ok(mask);
            }
        }
        let mut mask = 0u128;
        if candidates.is_known_ascii() {
            for &byte in bytes {
                mask |= 1u128 << byte;
            }
        } else {
            for &byte in bytes {
                if !byte.is_ascii() {
                    return Err(BuiltinError::Argument("candidates must contain only ASCII characters".into()));
                }
                mask |= 1u128 << byte;
            }
        }
        if len <= 64 {
            let mut buf = [0u8; 64];
            buf[..len].copy_from_slice(bytes);
            LAST_ASCII_MASK.with(|cell| {
                cell.set(AsciiMaskCache { len: len as u8, buf, mask });
            });
        }
        Ok(mask)
    }

    fn ascii_match(bytes: &[u8], mask: u128) -> Option<usize> {
        string::ascii::find(bytes, mask)
    }

    /// Start and result are Unicode scalar indices, even when the scan uses UTF-8 bytes.
    #[builtin(name = "__str_index_of_any_ascii_from", this = "IndexOfAnyAscii", pure)]
    pub(crate) fn index_of_any_ascii_from(text: &Str, candidates: &Str, start: i64) -> Result<i64, BuiltinError> {
        let mask = ascii_mask(candidates)?;
        let length = string::char_len(text);
        let start = usize::try_from(start).ok().filter(|&i| i <= length).ok_or_else(|| {
            BuiltinError::ArgumentOutOfRange(format!("ASCII search start {start}, string length {length}"))
        })?;
        if start == length || mask == 0 {
            return Ok(-1);
        }
        if text.is_known_ascii() {
            return Ok(ascii_match(&text.as_bytes()[start..], mask)
                .map_or(-1, |i| (start + i) as i64));
        }
        let (start_byte, _) = string::byte_range(text, start, 0)
            .ok_or_else(|| BuiltinError::Internal("ASCII search cursor has no UTF-8 offset".into()))?;
        let suffix = &text[start_byte..];
        Ok(ascii_match(suffix.as_bytes(), mask)
            .map_or(-1, |i| (start + suffix[..i].chars().count()) as i64))
    }

    #[builtin(name = "__str_copy_utf8", this = "CopyUtf8To")]
    pub(crate) fn copy_utf8(s: &str, source_byte_index: i64, destination: crate::object::ArrRef,
        destination_index: i64, byte_count: i64) -> Result<(), BuiltinError> {
        super::str_copy_utf8(s, source_byte_index, destination, destination_index, byte_count)
    }

    #[builtin(name = "__str_from_utf8")]
    pub(crate) fn from_utf8(
        ctx: &VmContext, source: crate::object::ArrRef, offset: i64, count: i64,
    ) -> Result<Str, BuiltinError> {
        super::str_from_utf8(ctx, source, offset, count)
    }

    #[builtin(name = "__str_substring", this = "Substring")]
    pub(crate) fn substring(
        ctx: &VmContext, s: &Str, start: i64, len: i64,
    ) -> Result<Str, BuiltinError> { super::str_substring(ctx, s, start, len) }

    /// `ConcatParts(parts, count)` — 单分配拼接(StringBuilder.ToString / Join 的地板)。
    #[builtin(name = "__str_concat_parts")]
    pub(crate) fn concat_parts(ctx: &VmContext, parts: &crate::object::Value, count: i64) -> Result<Str, BuiltinError> {
        super::str_concat_parts(ctx, parts, count)
    }

    #[builtin(name = "__str_concat_parts_utf8")]
    pub(crate) fn concat_parts_utf8(ctx: &VmContext, parts: crate::object::ArrRef, count: i64) -> Result<crate::object::Value, BuiltinError> {
        super::str_concat_parts_utf8(ctx, &parts, count)
    }

    /// replace-fastpath：单字符 → 单字符的整体替换。零命中或同字符时原样返回原 `Str` 句柄
    /// （零分配零拷贝）；命中时直接单次分配写入 GC `Str` 块，不经过中间 `String`。
    #[builtin(name = "__str_replace_char", pure)]
    pub(crate) fn replace_char(
        ctx: &VmContext, s: &Str, old: char, new: char,
    ) -> Result<Str, BuiltinError> {
        super::str_replace_char(ctx, s, old, new)
    }

    /// native-str-indexof：`IndexOf(char)` —— ASCII 串命中直接返回字节偏移（O(1)），非 ASCII 串计前导标量数。
    #[builtin(name = "__str_index_of_char", this = "_nativeIndexOfChar", pure)]
    pub(crate) fn index_of_char(s: &Str, c: char) -> i64 {
        if s.is_known_ascii() {
            if !c.is_ascii() { return -1; }
            return memchr::memchr(c as u8, s.as_bytes()).map_or(-1, |at| at as i64);
        }
        if c.is_ascii() {
            return match memchr::memchr(c as u8, s.as_bytes()) {
                Some(at) => s[..at].chars().count() as i64,
                None => -1,
            };
        }
        match s.find(c) { Some(at) => s[..at].chars().count() as i64, None => -1 }
    }

    /// `LastIndexOf(char)` —— ASCII 串命中直接返回字节偏移（O(1)）。未命中 -1。
    #[builtin(name = "__str_last_index_of_char", this = "_nativeLastIndexOfChar", pure)]
    pub(crate) fn last_index_of_char(s: &Str, c: char) -> i64 {
        if s.is_known_ascii() {
            if !c.is_ascii() { return -1; }
            return memchr::memrchr(c as u8, s.as_bytes()).map_or(-1, |at| at as i64);
        }
        if c.is_ascii() {
            return match memchr::memrchr(c as u8, s.as_bytes()) {
                Some(at) => s[..at].chars().count() as i64,
                None => -1,
            };
        }
        match s.rfind(c) { Some(at) => s[..at].chars().count() as i64, None => -1 }
    }

    /// `IndexOf(string)` —— 空针 0、未命中 -1（标量下标）；ASCII 串命中免二次 `chars().count()`。
    #[builtin(name = "__str_index_of", this = "_nativeIndexOf", pure)]
    pub(crate) fn index_of(s: &Str, needle: &Str) -> i64 {
        let nb = needle.as_bytes();
        if nb.is_empty() { return 0; }
        let hb = s.as_bytes();
        let at = if nb.len() > hb.len() {
            None
        } else if nb.len() == 1 {
            memchr::memchr(nb[0], hb)
        } else if hb.len() <= 256 && nb.len() <= 16 {
            let (first, tail, limit) = (nb[0], &nb[1..], hb.len() - nb.len() + 1);
            let mut off = 0;
            let mut found = None;
            while off < limit {
                let Some(rel) = memchr::memchr(first, &hb[off..limit]) else { break };
                let pos = off + rel;
                if &hb[pos + 1..pos + nb.len()] == tail {
                    found = Some(pos);
                    break;
                }
                off = pos + 1;
            }
            found
        } else {
            memchr::memmem::find(hb, nb)
        };
        if s.is_known_ascii() {
            return at.map_or(-1, |i| i as i64);
        }
        match at { Some(i) => s[..i].chars().count() as i64, None => -1 }
    }

    /// `LastIndexOf(string)` —— 空针 Length、未命中 -1（标量下标）；ASCII 串命中免二次 `chars().count()`。
    #[builtin(name = "__str_last_index_of", this = "_nativeLastIndexOf", pure)]
    pub(crate) fn last_index_of(s: &Str, needle: &Str) -> i64 {
        if needle.is_empty() { return string::char_len(s) as i64; }
        let at = memchr::memmem::rfind(s.as_bytes(), needle.as_bytes());
        if s.is_known_ascii() {
            return at.map_or(-1, |i| i as i64);
        }
        match at { Some(i) => s[..i].chars().count() as i64, None => -1 }
    }

    #[builtin(name = "__str_split", this = "Split")]
    pub(crate) fn split(ctx: &VmContext, s: &Str, sep: &str) -> Result<crate::object::Value, BuiltinError> {
        super::str_split(ctx, s, sep)
    }

    #[builtin(name = "__str_join")]
    pub(crate) fn join(ctx: &VmContext, sep: &Str, values: &crate::object::Value) -> Result<Str, BuiltinError> {
        super::str_join(ctx, sep, values)
    }

    #[builtin(name = "__str_from_chars")]
    pub(crate) fn from_chars(ctx: &VmContext, chars: &crate::object::Value) -> Result<Str, BuiltinError> {
        super::str_from_chars(ctx, chars)
    }

    #[builtin(name = "__str_equals", this = "Equals", pure)]
    pub(crate) fn equals(
        s: &Str, other: Option<&Str>,
    ) -> bool { super::str_equals(s, other) }

    /// FNV-1a 哈希(UTF-8 字节),31 位截断。
    #[builtin(name = "__str_hash_code", this = "GetHashCode", pure)]
    pub(crate) fn hash_code(s: &Str) -> i64 { super::str_hash_code(s) }

}

/// `Std.String.Substring(start, length)` bulk path: character range → byte range via the
/// per-string metadata cache, returning `*s` directly for full-range slices and otherwise
/// writing straight into one fresh GC `Str` block (inheriting `is_known_ascii` in O(1)).
pub(crate) fn str_substring(
    ctx: &VmContext, s: &Str, start: i64, len: i64,
) -> Result<Str, BuiltinError> {
    let (start, len) = (start as usize, len as usize);
    match string::byte_range(s, start, len) {
        Some((0, b1)) if b1 == s.len() => Ok(*s),
        Some((b0, b1)) => Ok(ctx.heap().alloc_str_known_ascii(&s[b0..b1], s.is_known_ascii())),
        // 与旧表同语义:越界 → ArgumentOutOfRangeException(此前 catchable
        // Std.Exception,文案不变)。
        None => Err(BuiltinError::ArgumentOutOfRange(format!(
            "__str_substring: range [{}, {}) out of bounds (length {})",
            start, start.wrapping_add(len), string::char_len(s)))),
    }
}

/// Single-allocation `Replace(char, char)`: returns `*s` untouched when `old` does not occur
/// (or `old == new`), and otherwise fills a single exact-sized GC `Str` block in place.
pub(crate) fn str_replace_char(
    ctx: &VmContext, s: &Str, old: char, new: char,
) -> Result<Str, BuiltinError> {
    if old == new || (s.is_known_ascii() && !old.is_ascii()) {
        return Ok(*s);
    }
    let overflow = || BuiltinError::Argument("__str_replace_char: UTF-8 length exceeds u32::MAX".into());
    if old.is_ascii() {
        let old_b = old as u8;
        let Some(first) = s.as_bytes().iter().position(|&b| b == old_b) else {
            return Ok(*s);
        };
        if new.is_ascii() {
            let new_b = new as u8;
            let known_ascii = s.is_known_ascii().then_some(true);
            return unsafe {
                ctx.heap().try_alloc_str_with(s.len(), known_ascii, |dst| {
                    dst.copy_from_slice(s.as_bytes());
                    for b in &mut dst[first..] {
                        if *b == old_b { *b = new_b; }
                    }
                })
            }.ok_or_else(overflow);
        }
    }
    let Some(first) = s.find(old) else {
        return Ok(*s);
    };
    let mut new_buf = [0u8; 4];
    let new_bytes = new.encode_utf8(&mut new_buf).as_bytes();
    let old_len = old.len_utf8();
    let tail = &s[first + old_len..];
    let hits = 1usize + tail.matches(old).count();
    let total = if new_bytes.len() >= old_len {
        let extra = hits.checked_mul(new_bytes.len() - old_len).ok_or_else(overflow)?;
        s.len().checked_add(extra).ok_or_else(overflow)?
    } else {
        s.len() - hits * (old_len - new_bytes.len())
    };
    let known_ascii = if !new.is_ascii() { Some(false) } else { None };
    unsafe {
        ctx.heap().try_alloc_str_with(total, known_ascii, |dst| {
            dst[..first].copy_from_slice(&s.as_bytes()[..first]);
            let mut pos = first;
            dst[pos..pos + new_bytes.len()].copy_from_slice(new_bytes);
            pos += new_bytes.len();
            for seg in tail.split(old) {
                if !seg.is_empty() {
                    dst[pos..pos + seg.len()].copy_from_slice(seg.as_bytes());
                    pos += seg.len();
                }
                if pos < total {
                    dst[pos..pos + new_bytes.len()].copy_from_slice(new_bytes);
                    pos += new_bytes.len();
                }
            }
            debug_assert_eq!(pos, total);
        })
    }.ok_or_else(overflow)
}

/// `Std.String.ConcatParts(parts, count)` (perf-stdlib-hot-paths): concatenate the first
/// `count` elements of a `string[]` with a single GC allocation — the `StringBuilder.ToString`
/// / `Join` floor. Elements must be strings (null is rejected: a StringBuilder never
/// stores null parts, so a null here is a caller bug worth surfacing).
/// args: [parts: string[], count: int]
pub(crate) fn str_concat_parts(
    ctx: &VmContext, parts: &Value, count: i64,
) -> Result<Str, BuiltinError> {
    let Value::Array(arr) = parts else {
        return Err(BuiltinError::Internal("__str_concat_parts: expected string[]".into()));
    };
    concat_part_storage(ctx, arr, count)
}

fn checked_concat_count(len: usize, count: i64) -> Result<usize, BuiltinError> {
    let count = usize::try_from(count).map_err(|_| {
        BuiltinError::Argument(format!("__str_concat_parts: invalid count {count}"))
    })?;
    if count > len {
        return Err(BuiltinError::Argument(format!(
            "__str_concat_parts: count {count} exceeds array length {len}")));
    }
    Ok(count)
}

const STACK_STR_PARTS_CAP: usize = 64;

fn concat_part_storage(
    ctx: &VmContext, arr: &crate::object::ArrRef, count: i64,
) -> Result<Str, BuiltinError> {
    use std::mem::MaybeUninit;
    let b = arr.borrow();
    let count = checked_concat_count(b.len(), count)?;
    if count == 0 {
        return Ok(ctx.heap().alloc_str_known_ascii("", true));
    }
    if count <= STACK_STR_PARTS_CAP {
        let mut stack_parts = [MaybeUninit::<Str>::uninit(); STACK_STR_PARTS_CAP];
        let mut total = 0usize;
        let mut all_known_ascii = true;
        for (i, v) in b.iter_boxed().take(count).enumerate() {
            let Value::Str(s) = v else {
                return Err(BuiltinError::Argument(format!(
                    "__str_concat_parts: element must be string, got {:?}", v)));
            };
            total = total.checked_add(s.len()).ok_or_else(|| {
                BuiltinError::Argument("__str_concat_parts: UTF-8 length exceeds address space".into())
            })?;
            all_known_ascii &= s.is_known_ascii();
            stack_parts[i].write(s);
        }
        if count == 1 {
            return Ok(unsafe { stack_parts[0].assume_init() });
        }
        let parts = unsafe { std::slice::from_raw_parts(stack_parts.as_ptr().cast::<Str>(), count) };
        return unsafe {
            ctx.heap().try_alloc_str_with(total, all_known_ascii.then_some(true), |dst| {
                let mut pos = 0;
                for s in parts {
                    let bytes = s.as_bytes();
                    dst[pos..pos + bytes.len()].copy_from_slice(bytes);
                    pos += bytes.len();
                }
            })
        }.ok_or_else(|| BuiltinError::Argument("__str_concat_parts: UTF-8 length exceeds u32::MAX".into()));
    }
    // 单趟 iter_boxed(大数组不重复 acquire+decode，且省去无意义的 shrink_to_fit realloc)。
    let mut out = String::with_capacity(count * 16);
    for v in b.iter_boxed().take(count) {
        match &v {
            Value::Str(s) => out.push_str(s),
            other => return Err(BuiltinError::Argument(format!(
                "__str_concat_parts: element must be string, got {:?}", other))),
        }
    }
    Ok(ctx.heap().alloc_str(&out))
}

fn str_concat_parts_utf8(
    ctx: &VmContext, arr: &crate::object::ArrRef, count: i64,
) -> Result<Value, BuiltinError> {
    use smallvec::SmallVec;

    let b = arr.borrow();
    let count = checked_concat_count(b.len(), count)?;
    let mut parts = SmallVec::<[Str; 8]>::with_capacity(count);
    let mut len = 0usize;
    for value in b.iter_boxed().take(count) {
        let Value::Str(part) = value else {
            return Err(BuiltinError::Argument(format!(
                "__str_concat_parts: element must be string, got {value:?}")));
        };
        len = len.checked_add(part.len()).ok_or_else(|| {
            BuiltinError::Argument("__str_concat_parts: UTF-8 length exceeds address space".into())
        })?;
        parts.push(part);
    }
    // Keep the same observed slot values for sizing and copying. The array allocation
    // runs the copy before publishing the result or reaching its collection check.
    Ok(crate::object::ArrayObject::alloc_byte_str_parts(ctx.heap(), len, &parts))
}

/// `Std.String.Split(string)` (perf-strings-json): split `this` on every non-overlapping
/// occurrence of `sep`, scanning left to right, into a fresh `string[]` — empty pieces
/// kept, `n` separators ⇒ `n + 1` pieces. One native scan + one allocation per piece,
/// instead of a two-pass per-character script loop (UTF-8 is self-synchronising, so a
/// byte-level match of a valid needle is exactly a character-level match). The
/// pieces live only in this Rust `Vec` until the array holds them; that is safe for
/// the same reason as every multi-allocation builtin: collections run at safepoints
/// (none inside a builtin) and blocks allocated during marking are born marked.
/// args: [this: str, sep: str (non-empty — the script side rejects "")]
pub(crate) fn str_split(
    ctx: &VmContext, s: &Str, sep: &str,
) -> Result<crate::object::Value, BuiltinError> {
    if sep.is_empty() {
        return Err(BuiltinError::Argument("__str_split: separator must not be empty".into()));
    }
    // 片段直进 GC 串 + string[] 一次成型(镜像旧表形态)。经 Vec<String> 返回会
    // 每片多一次 String 分配 + 返回时再拷进 GC(bench 实测 ~29% 慢)。
    let heap = ctx.heap();
    let known_ascii = s.is_known_ascii();
    let parts: Vec<Value> = s.split(sep).map(|p| Value::Str(heap.alloc_str_known_ascii(p, known_ascii))).collect();
    Ok(heap.alloc_array_typed("string", parts))
}

/// `Std.String.Join(sep, values)` (perf-strings-json): `values[0] + sep + values[1] + …`
/// with a single GC allocation — the interleaving `ConcatParts` already did, minus building
/// the `2n − 1` interleaved `string[]` in script first. Elements must be strings (same
/// rule and message shape as `__str_concat_parts`).
/// args: [sep: str, values: string[]]
pub(crate) fn str_join(ctx: &VmContext, sep: &Str, values: &Value) -> Result<Str, BuiltinError> {
    use std::mem::MaybeUninit;
    let Value::Array(arr) = values else {
        return Err(BuiltinError::Internal("__str_join: expected string[]".into()));
    };
    let b = arr.borrow();
    let count = b.len();
    if count == 0 {
        return Ok(ctx.heap().alloc_str_known_ascii("", true));
    }
    if count <= STACK_STR_PARTS_CAP {
        let mut stack_parts = [MaybeUninit::<Str>::uninit(); STACK_STR_PARTS_CAP];
        let mut total = sep.len().checked_mul(count - 1).ok_or_else(|| {
            BuiltinError::Argument("__str_join: UTF-8 length exceeds address space".into())
        })?;
        let mut all_known_ascii = sep.is_known_ascii();
        for (i, v) in b.iter_boxed().enumerate() {
            let Value::Str(s) = v else {
                return Err(BuiltinError::Argument(format!(
                    "__str_join: element must be string, got {:?}", v)));
            };
            total = total.checked_add(s.len()).ok_or_else(|| {
                BuiltinError::Argument("__str_join: UTF-8 length exceeds address space".into())
            })?;
            all_known_ascii &= s.is_known_ascii();
            stack_parts[i].write(s);
        }
        if count == 1 {
            return Ok(unsafe { stack_parts[0].assume_init() });
        }
        let parts = unsafe { std::slice::from_raw_parts(stack_parts.as_ptr().cast::<Str>(), count) };
        let sep_bytes = sep.as_bytes();
        return unsafe {
            ctx.heap().try_alloc_str_with(total, all_known_ascii.then_some(true), |dst| {
                let mut pos = 0;
                for (i, s) in parts.iter().enumerate() {
                    if i > 0 && !sep_bytes.is_empty() {
                        dst[pos..pos + sep_bytes.len()].copy_from_slice(sep_bytes);
                        pos += sep_bytes.len();
                    }
                    let bytes = s.as_bytes();
                    dst[pos..pos + bytes.len()].copy_from_slice(bytes);
                    pos += bytes.len();
                }
            })
        }.ok_or_else(|| BuiltinError::Argument("__str_join: UTF-8 length exceeds u32::MAX".into()));
    }
    // 单趟 iter_boxed(大数组只解码一次，省去 shrink_to_fit realloc)。
    let mut out = String::with_capacity(count * (4 + sep.len()));
    for (i, v) in b.iter_boxed().enumerate() {
        if i > 0 { out.push_str(sep); }
        match &v {
            Value::Str(s) => out.push_str(s),
            other => return Err(BuiltinError::Argument(format!(
                "__str_join: element must be string, got {:?}", other))),
        }
    }
    Ok(ctx.heap().alloc_str(&out))
}

/// Builds a string from a char[] array.
/// args: [chars: Array<Char>]
pub(crate) fn str_from_chars(ctx: &VmContext, chars: &Value) -> Result<Str, BuiltinError> {
    let Value::Array(arr) = chars else {
        return Err(BuiltinError::Internal("__str_from_chars: expected char[]".into()));
    };
    let b = arr.borrow();
    if b.is_empty() {
        return Ok(ctx.heap().alloc_str_known_ascii("", true));
    }
    if let Some(u32s) = b.packed_char_u32s() {
        use std::sync::atomic::Ordering::Relaxed;
        // Branch once per group on long ASCII inputs. A concurrent writer can
        // still change a scalar between this probe and the checked copy below.
        let (groups, tail) = u32s.as_chunks::<8>();
        if groups.iter().all(|group| group.iter().fold(0u32, |mask, c| mask | c.load(Relaxed)) < 0x80)
            && tail.iter().all(|c| c.load(Relaxed) < 0x80)
        {
            let mut ascii_ok = true;
            if let Some(s) = unsafe {
                ctx.heap().try_alloc_str_with(u32s.len(), Some(true), |dst| {
                    let mut check = 0u32;
                    for (d, a) in dst.iter_mut().zip(u32s) {
                        let v = a.load(Relaxed);
                        check |= v;
                        *d = v as u8;
                    }
                    if (check & !0x7F) != 0 {
                        ascii_ok = false;
                        dst.fill(0);
                    }
                })
            } {
                if ascii_ok {
                    return Ok(s);
                }
            }
        }
        return Ok(encode_packed_chars(ctx, u32s));
    }
    let mut out = String::with_capacity(b.len());
    for v in b.iter_boxed() {
        match v {
            Value::Char(c) => out.push(c),
            other => return Err(BuiltinError::Argument(format!(
                "__str_from_chars: array element must be char, got {:?}", other))),
        }
    }
    Ok(ctx.heap().alloc_str(&out))
}

#[inline(never)]
fn encode_packed_chars(ctx: &VmContext, chars: &[std::sync::atomic::AtomicU32]) -> Str {
    let mut out = String::with_capacity(chars.len());
    for c in chars {
        out.push(char::from_u32(c.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or('\0'));
    }
    ctx.heap().alloc_str(&out)
}

// ── Object protocol overrides for string ─────────────────────────────────────

/// string.Equals(other) — value equality.
/// args: [this: str, other: str | null]
pub(crate) fn str_equals(a: &Str, other: Option<&Str>) -> bool {
    match other {
        Some(b) => a == b,
        None => false,
    }
}

/// string.GetHashCode() — FNV-1a hash of the UTF-8 bytes, memoized per string
/// block (immutable input ⇒ constant answer; see `Str::hash_code`).
/// args: [this: str]
#[inline]
pub(crate) fn str_hash_code(s: &Str) -> i64 {
    s.hash_code()
}

#[cfg(test)]
#[path = "string_tests.rs"]
mod string_tests;

// Range validation precedes every snapshot allocation or destination write, including empty ranges.
fn utf8_range(start: i64, count: i64, len: usize) -> Result<std::ops::Range<usize>, BuiltinError> {
    let invalid = || BuiltinError::ArgumentOutOfRange("UTF-8 byte range is out of bounds".into());
    let start = usize::try_from(start).map_err(|_| invalid())?;
    let count = usize::try_from(count).map_err(|_| invalid())?;
    let end = start.checked_add(count).filter(|end| *end <= len).ok_or_else(invalid)?;
    Ok(start..end)
}

pub(crate) fn str_copy_utf8(s: &str, source_byte_index: i64, destination: crate::object::ArrRef,
    destination_index: i64, byte_count: i64) -> Result<(), BuiltinError> {
    let source = utf8_range(source_byte_index, byte_count, s.len())?;
    let dst = destination.borrow();
    let range = utf8_range(destination_index, byte_count, dst.len())?;
    if dst.mode() != crate::object::ArrayMode::Bytes {
        return Err(BuiltinError::InvalidCast("destination must be a byte[]".into()));
    }
    // Existing atomic chunk stores, never a plain slice over concurrently writable heap bytes.
    if !dst.write_byte_range(range.start, &s.as_bytes()[source]) {
        return Err(BuiltinError::Internal("validated UTF-8 destination range changed".into()));
    }
    Ok(())
}

fn alloc_validated_utf8(ctx: &VmContext, bytes: &[u8]) -> Result<Str, BuiltinError> {
    if bytes.is_ascii() {
        // SAFETY: Every ASCII byte (< 0x80) is valid UTF-8 and known ASCII.
        let text = unsafe { std::str::from_utf8_unchecked(bytes) };
        return Ok(ctx.heap().alloc_str_known_ascii(text, true));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| BuiltinError::Format("invalid UTF-8 byte sequence".into()))?;
    unsafe {
        ctx.heap().try_alloc_str_with(text.len(), Some(false), |dst| {
            dst.copy_from_slice(text.as_bytes());
        })
    }
    .ok_or_else(|| BuiltinError::Internal("string payload exceeds u32::MAX block limit".into()))
}

pub(crate) fn str_from_utf8(
    ctx: &VmContext, source: crate::object::ArrRef, offset: i64, count: i64,
) -> Result<Str, BuiltinError> {
    const STACK_LIMIT: usize = 256;
    let src = source.borrow();
    let range = utf8_range(offset, count, src.len())?;
    if src.mode() != crate::object::ArrayMode::Bytes {
        return Err(BuiltinError::InvalidCast("source must be a byte[]".into()));
    }
    let len = range.len();
    if len == 0 {
        return Ok(ctx.heap().alloc_str_known_ascii("", true));
    }
    if len <= STACK_LIMIT {
        let mut stack = [0u8; STACK_LIMIT];
        let slice = &mut stack[..len];
        if !src.copy_byte_range(range.start, slice) {
            return Err(BuiltinError::Internal("validated UTF-8 source range changed".into()));
        }
        return alloc_validated_utf8(ctx, slice);
    }
    let bytes = src.byte_range(range.start, len)
        .ok_or_else(|| BuiltinError::Internal("validated UTF-8 source range changed".into()))?;
    // Validate and construct from the SAME owned snapshot; a second read would race a writer.
    alloc_validated_utf8(ctx, &bytes)
}

#[cfg(test)]
#[path = "string_utf8_tests.rs"]
mod string_utf8_tests;
