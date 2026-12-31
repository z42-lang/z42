//! Type-parameter **markers** inside runtime type names — the spelling a generic body uses
//! for a type argument it only learns at run time.
//!
//! A shared (erased) generic body cannot spell `T` in `o is T`, `new List<T>()` or
//! `catch (Err<T> e)`: the argument differs per call / per receiver. z42c writes a marker in
//! its place and the VM substitutes it from the same carriers `typeof(T)` reads:
//!
//! | marker               | bound by                                                       |
//! |----------------------|----------------------------------------------------------------|
//! | `$mta:N`             | method-level param `N`: the frame's `method_type_args[N]`      |
//! | `$cta:N@Owner`       | class-level param `N` of `Owner` (erased FQ name): the receiver (reg 0), walked to the level declaring `Owner` — `__class_type_arg` |
//!
//! Markers may sit anywhere a type name may (`Std.Collections.List<$cta:0@Demo.Bag>`,
//! `$mta:1[]`). `$mta:N` is the forwarding marker generic call sites already use
//! (`Foo<T>() { Bar<T>(); }`), so the two meet at one spelling.
//!
//! This module is the pure half — finding and substituting markers; what a marker resolves to
//! is the caller's (`exec::call::type_param_env`). A marker that cannot be resolved stays verbatim:
//! it reads as an open type argument ([`is_open_type_arg`]), which is what the literal
//! `T` meant before.

use std::borrow::Cow;

/// Prefix of a method-level type-parameter marker (`$mta:N`).
pub const METHOD_MARKER: &str = "$mta:";
/// Prefix of a class-level type-parameter marker (`$cta:N@Owner`).
pub const CLASS_MARKER: &str = "$cta:";

/// One marker, parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker<'a> {
    /// Method-level type parameter `index`.
    Method(usize),
    /// Class-level type parameter `index` declared by `owner` (erased FQ class name).
    Class { index: usize, owner: &'a str },
}

/// Does `s` contain any marker? Cheap: names without a `$` answer on the first scan.
#[inline]
pub fn has_markers(s: &str) -> bool {
    s.contains('$') && (s.contains(METHOD_MARKER) || s.contains(CLASS_MARKER))
}

/// Does `s` contain a method-level marker bound by the current frame?
#[inline]
pub fn has_method_markers(s: &str) -> bool {
    s.contains(METHOD_MARKER)
}

/// A type name ends at one of these (the owner of a `$cta:` marker runs up to the next).
fn is_name_delim(c: char) -> bool {
    matches!(c, '<' | '>' | ',' | '[' | ']' | ' ' | '?')
}

/// Parse the marker at the start of `s`: `(marker, byte length)`.
pub fn parse_marker(s: &str) -> Option<(Marker<'_>, usize)> {
    let (rest, method) = if let Some(r) = s.strip_prefix(METHOD_MARKER) {
        (r, true)
    } else if let Some(r) = s.strip_prefix(CLASS_MARKER) {
        (r, false)
    } else {
        return None;
    };
    // Find the end and decode the index in one pass.
    let mut digits = 0;
    let mut index = 0usize;
    for byte in rest.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        index = index.checked_mul(10)?.checked_add(usize::from(byte - b'0'))?;
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    let head = s.len() - rest.len() + digits;
    if method {
        return Some((Marker::Method(index), head));
    }
    let owner_part = rest[digits..].strip_prefix('@')?;
    let owner_len = owner_part.find(is_name_delim).unwrap_or(owner_part.len());
    if owner_len == 0 {
        return None;
    }
    Some((Marker::Class { index, owner: &owner_part[..owner_len] }, head + 1 + owner_len))
}

/// Replace every marker in `s` by `resolve(marker)`; a marker it answers `None` for is kept
/// verbatim.
pub fn substitute(s: &str, mut resolve: impl FnMut(Marker<'_>) -> Option<String>) -> String {
    substitute_cow(s, |m| resolve(m).map(Cow::Owned)).into_owned()
}

/// [`substitute`] without a copy of what did not change: the result borrows `s` when no marker
/// was replaced, and is `resolve`'s own answer when `s` is one whole marker (`$mta:0`,
/// `$cta:1@Owner`) — a type-test target such as `o is T` then reads the argument where it lives.
pub fn substitute_cow<'s>(
    s: &'s str,
    mut resolve: impl FnMut(Marker<'_>) -> Option<Cow<'s, str>>,
) -> Cow<'s, str> {
    if let Some((marker, len)) = s.starts_with('$').then(|| parse_marker(s)).flatten() {
        if len == s.len() {
            return resolve(marker).unwrap_or(Cow::Borrowed(s));
        }
        // A lone leading marker with a suffix (e.g. `$mta:0[]`) needs
        // neither a second parse nor spare space for further replacements.
        let suffix = &s[len..];
        if !suffix.contains('$') {
            let Some(name) = resolve(marker) else { return Cow::Borrowed(s) };
            let mut out = String::with_capacity(name.len() + suffix.len());
            out.push_str(&name);
            out.push_str(suffix);
            return Cow::Owned(out);
        }
    }
    // Scan past unresolved markers and literal dollars without copying them.
    // Only a successful replacement consumes the pending verbatim span.
    let mut out = String::new();
    let mut pending = 0;
    let mut i = 0;
    while let Some(off) = s[i..].find('$') {
        let at = i + off;
        let Some((m, len)) = parse_marker(&s[at..]) else {
            i = at + 1;
            continue;
        };
        i = at + len;
        if let Some(name) = resolve(m) {
            if pending == 0 {
                out = String::with_capacity(s.len() + 16);
            }
            out.push_str(&s[pending..at]);
            out.push_str(&name);
            pending = i;
        }
    }
    if pending == 0 {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[pending..]);
    Cow::Owned(out)
}

/// The keyword spellings of built-in types (`type_names::canonical_arg`) — the only dot-free
/// names a canonical type argument can carry.
pub fn is_keyword_type_name(t: &str) -> bool {
    crate::index::type_names::builtin_keyword(t) == Some(t)
}

/// Does a recorded type argument still contain an unsubstituted type parameter? Runtime type
/// names are namespace-qualified (`Demo.Entry`) or primitive keywords (`int`); a bare identifier
/// that is neither is a type parameter (`T`).
pub fn is_open_type_arg(arg: &str) -> bool {
    arg.split(|c: char| matches!(c, '<' | '>' | ',' | '[' | ']' | '?' | ' '))
        .filter(|t| !t.is_empty())
        .any(|t| !t.contains('.') && !is_keyword_type_name(t))
}

/// Which markers a type name carries: none, class-level only, or any method-level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    None,
    Class,
    Method,
}

/// The markers of `name`. A method-level marker is bound from the activation's argument
/// list; a class-level one from the receiver.
pub fn marker_kind(name: &str) -> MarkerKind {
    if !name.contains('$') {
        return MarkerKind::None;
    }
    match (name.contains(CLASS_MARKER), name.contains(METHOD_MARKER)) {
        (false, false) => MarkerKind::None,
        (true, false) => MarkerKind::Class,
        _ => MarkerKind::Method,
    }
}

/// Whether an argument can key a memo: it carries no marker and no open type parameter, so
/// later registrations cannot change what it names.
pub fn is_concrete(arg: &str) -> bool {
    !has_markers(arg) && !is_open_type_arg(arg)
}

#[cfg(test)]
#[path = "type_param_markers_tests.rs"]
mod type_param_markers_tests;
