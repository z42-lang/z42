use super::*;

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
    fn read_entry<const MATERIALIZE: bool>(&mut self) -> Result<String> {
        let seg_n = self.cursor.read_varint()?;
        let mut name = String::new();
        for j in 0..seg_n {
            let seg_idx = self.cursor.read_varint()? as usize;
            let seg = self.segments.get(seg_idx).ok_or_else(|| {
                anyhow::anyhow!(
                    "STRS segment index {} out of range ({})",
                    seg_idx,
                    self.segments.len()
                )
            })?;
            if MATERIALIZE {
                if j > 0 {
                    name.push('.');
                }
                name.push_str(seg);
            }
        }
        Ok(name)
    }
}

pub(super) fn read_strs(sec: &[u8]) -> Result<Vec<String>> {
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
                result[destination] = reader.read_entry::<true>()?;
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
