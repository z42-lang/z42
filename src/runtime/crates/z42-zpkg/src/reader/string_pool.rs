use super::*;
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::Arc;

/// STRS operands use the same indices during eager and deferred decoding.
pub(super) trait StringLookup {
    fn lookup(&self, index: usize) -> Option<&str>;
}

impl<T: AsRef<str>> StringLookup for [T] {
    #[inline]
    fn lookup(&self, index: usize) -> Option<&str> {
        self.get(index).map(AsRef::as_ref)
    }
}

/// Owned by the lazy members together, independent of the input bytes and
/// the VM's mutable literal table. Adjacent equal offsets denote empty strings.
#[derive(Debug)]
pub struct LazyStrings {
    text: Box<str>,
    offsets: Box<[u32]>,
}

impl LazyStrings {
    pub(super) fn new(pool: &[impl AsRef<str>]) -> Self {
        Self::from_str_iter(pool.iter().map(AsRef::as_ref))
    }

    pub(super) fn from_str_iter<'a>(iter: impl ExactSizeIterator<Item = &'a str> + Clone) -> Self {
        let total_bytes: usize = iter.clone().map(str::len).sum();
        let mut text = String::with_capacity(total_bytes);
        let mut offsets = Vec::with_capacity(iter.len() + 1);
        offsets.push(0u32);
        for entry in iter {
            text.push_str(entry);
            offsets.push(text.len() as u32);
        }
        Self { text: text.into_boxed_str(), offsets: offsets.into_boxed_slice() }
    }

    #[cfg(test)]
    pub(super) fn empty() -> Self {
        Self { text: Box::from(""), offsets: Box::from([0u32]) }
    }

    pub(super) fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    /// Visit the immutable STRS entries in index order, including empty strings.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> {
        self.offsets.windows(2).map(|pair| &self.text[pair[0] as usize..pair[1] as usize])
    }

    pub(super) fn contains(&self, needle: &str) -> bool {
        self.iter().any(|entry| entry == needle)
    }
}

impl StringLookup for LazyStrings {
    #[inline]
    fn lookup(&self, index: usize) -> Option<&str> {
        let [start, end, ..] = self.offsets.get(index..)? else { return None };
        self.text.get(*start as usize..*end as usize)
    }
}

/// Intern instruction operands by STRS index for the lifetime of one decode.
pub(super) struct SharedStrPool {
    cache: StringCache,
    unresolved: Option<Arc<str>>,
}

enum StringCache {
    Dense(Vec<Option<Arc<str>>>),
    Sparse(FxHashMap<u32, Arc<str>>),
}

// Limit the scratch array initialized and dropped for each lazy function.
// Divide the byte budget first so a large pool length cannot overflow.
const MAX_DENSE_BODY_SLOTS: usize = 128 * 1024 / std::mem::size_of::<Option<Arc<str>>>();

impl SharedStrPool {
    pub(super) fn new(pool_len: usize) -> Self {
        Self { cache: StringCache::Dense(vec![None; pool_len]), unresolved: None }
    }

    /// Keep direct indexing for small pools. A single function in a large
    /// package only needs to intern the indices used by its own operands.
    pub(super) fn for_body(pool_len: usize) -> Self {
        if pool_len <= MAX_DENSE_BODY_SLOTS {
            Self::new(pool_len)
        } else {
            Self { cache: StringCache::Sparse(FxHashMap::default()), unresolved: None }
        }
    }

    #[inline]
    pub(super) fn get(&mut self, pool: &(impl StringLookup + ?Sized), idx: u32) -> Result<Arc<str>> {
        let i = idx as usize;
        let out_of_range = || anyhow::anyhow!("string pool index {} out of range", idx);
        let value = pool.lookup(i).ok_or_else(out_of_range)?;
        let intern = || Arc::from(value);
        let string = match &mut self.cache {
            StringCache::Dense(slots) => slots.get_mut(i).ok_or_else(out_of_range)?.get_or_insert_with(intern),
            StringCache::Sparse(slots) => slots.entry(idx).or_insert_with(intern),
        };
        Ok(Arc::clone(string))
    }

    #[inline]
    pub(super) fn unresolved(&mut self) -> Arc<str> {
        Arc::clone(self.unresolved.get_or_insert_with(|| Arc::from("<unresolved>")))
    }
}

/// STRS segment dictionary followed by strings encoded as segment indices.
struct StringPoolReader<'a> {
    cursor: Cursor<'a>,
    segments: Vec<&'a str>,
    count: u32,
}

impl<'a> StringPoolReader<'a> {
    fn new(sec: &'a [u8]) -> Result<Self> {
        let mut cursor = Cursor::new(sec);
        let seg_count = cursor.read_u32()? as usize;
        let mut segments = Vec::with_capacity(seg_count);
        for _ in 0..seg_count {
            let len = cursor.read_varint()? as usize;
            segments.push(std::str::from_utf8(cursor.read_bytes(len)?)?);
        }
        let count = cursor.read_u32()?;
        Ok(Self {
            cursor,
            segments,
            count,
        })
    }

    #[inline(always)]
    fn read_entry<const MATERIALIZE: bool>(&mut self) -> Result<Cow<'a, str>> {
        let seg_n = self.cursor.read_varint()? as usize;
        if seg_n == 0 {
            return Ok(Cow::Borrowed(""));
        }
        if seg_n == 1 {
            let segment = self.read_segment()?;
            return Ok(Cow::Borrowed(if MATERIALIZE { segment } else { "" }));
        }
        if !MATERIALIZE {
            for _ in 0..seg_n {
                self.read_segment()?;
            }
            return Ok(Cow::Borrowed(""));
        }
        if seg_n <= 8 {
            let mut segs = [""; 8];
            let mut total = seg_n - 1;
            for slot in segs.iter_mut().take(seg_n) {
                let seg = self.read_segment()?;
                total += seg.len();
                *slot = seg;
            }
            let mut name = String::with_capacity(total);
            for (j, seg) in segs.iter().take(seg_n).enumerate() {
                if j > 0 {
                    name.push('.');
                }
                name.push_str(seg);
            }
            return Ok(Cow::Owned(name));
        }
        let mut segs = Vec::with_capacity(seg_n);
        let mut total = seg_n - 1;
        for _ in 0..seg_n {
            let seg = self.read_segment()?;
            total += seg.len();
            segs.push(seg);
        }
        let mut name = String::with_capacity(total);
        for (j, seg) in segs.into_iter().enumerate() {
            if j > 0 {
                name.push('.');
            }
            name.push_str(seg);
        }
        Ok(Cow::Owned(name))
    }

    #[inline(always)]
    fn read_segment(&mut self) -> Result<&'a str> {
        let index = self.cursor.read_varint()? as usize;
        self.segments.get(index).copied().ok_or_else(|| {
            anyhow::anyhow!("STRS segment index {} out of range ({})", index, self.segments.len())
        })
    }
}

pub(super) fn read_strs(sec: &[u8]) -> Result<Vec<Cow<'_, str>>> {
    let mut reader = StringPoolReader::new(sec)?;
    let mut result = Vec::with_capacity(reader.count as usize);
    for _ in 0..reader.count {
        result.push(reader.read_entry::<true>()?);
    }
    Ok(result)
}

/// Decode requested entries in caller order. Even unrequested entries are
/// validated so discovery rejects the same broken string pools as full loading.
pub(super) fn read_strs_at(
    sec: &[u8],
    indices: &[u32],
    max_dependency_index: Option<u32>,
) -> Result<Vec<String>> {
    let mut reader = StringPoolReader::new(sec)?;
    if let Some(index) = indices.iter().copied().chain(max_dependency_index)
        .find(|&index| index >= reader.count) {
        bail!("string pool index {} out of range", index);
    }
    let mut order: Vec<_> = indices.iter().copied().enumerate().collect();
    order.sort_unstable_by_key(|&(_, index)| index);
    let mut wanted = order.into_iter().peekable();
    let mut result = vec![String::new(); indices.len()];
    for index in 0..reader.count {
        match wanted.next_if(|&(_, target)| target == index) {
            Some((destination, _)) => {
                result[destination] = reader.read_entry::<true>()?.into_owned();
                while let Some((duplicate, _)) = wanted.next_if(|&(_, target)| target == index) {
                    result[duplicate] = result[destination].clone();
                }
            }
            None => {
                reader.read_entry::<false>()?;
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "string_pool_tests.rs"]
mod tests;
