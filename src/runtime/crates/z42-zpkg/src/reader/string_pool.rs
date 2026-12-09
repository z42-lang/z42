use super::*;
use std::borrow::Cow;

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
mod tests {
    use super::*;

    #[test]
    fn single_segment_entries_point_into_input() {
        let bytes = [
            2, 0, 0, 0, 3, b'S', b't', b'd', 1, b'T',
            3, 0, 0, 0, 0, 1, 1, 2, 0, 1,
        ];
        let strings = read_strs(&bytes).unwrap();
        assert_eq!(strings.len(), 3);
        assert_eq!(strings[0], "");
        assert!(matches!(strings[1], Cow::Borrowed(value) if value.as_ptr() == bytes[9..].as_ptr()));
        assert!(matches!(&strings[2], Cow::Owned(value) if value == "Std.T"));
        assert_eq!(read_strs_at(&bytes, &[2, 1, 2], None).unwrap(), ["Std.T", "T", "Std.T"]);
    }
}
