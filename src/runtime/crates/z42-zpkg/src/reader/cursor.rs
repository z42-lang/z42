use super::*;

// ── Low-level reader helpers ──────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    #[inline(always)]
    pub(super) fn new(data: &'a [u8]) -> Self { Cursor { data, pos: 0 } }

    #[inline(always)]
    pub(super) fn remaining(&self) -> usize { self.data.len() - self.pos }

    #[inline(always)]
    pub(super) fn position(&self) -> usize { self.pos }

    #[inline(always)]
    pub(super) fn read_u8(&mut self) -> Result<u8> {
        let Some(&v) = self.data.get(self.pos) else {
            bail!("unexpected end of data (u8)")
        };
        self.pos += 1;
        Ok(v)
    }
    #[inline(always)]
    pub(super) fn read_u16(&mut self) -> Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    #[inline(always)]
    pub(super) fn read_u32(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    #[inline(always)]
    pub(super) fn read_i32(&mut self) -> Result<i32> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    #[inline(always)]
    pub(super) fn read_i64(&mut self) -> Result<i64> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    #[inline(always)]
    pub(super) fn read_f64(&mut self) -> Result<f64> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    #[inline(always)]
    pub(super) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.data.len() - self.pos {
            bail!("unexpected end of data")
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    /// Unsigned LEB128 varint (STRS segment-dict). Max 5 bytes for u32.
    #[inline(always)]
    pub(super) fn read_varint(&mut self) -> Result<u32> {
        let b0 = self.read_u8()?;
        if b0 < 0x80 {
            return Ok(b0 as u32);
        }
        self.read_varint_slow(b0)
    }
    #[cold]
    fn read_varint_slow(&mut self, b0: u8) -> Result<u32> {
        let mut result: u32 = (b0 & 0x7F) as u32;
        let mut shift: u32 = 7;
        for _ in 0..4 {
            let b = self.read_u8()?;
            result |= ((b & 0x7F) as u32) << shift;
            if b & 0x80 == 0 { return Ok(result); }
            shift += 7;
        }
        bail!("varint too long (>5 bytes)")
    }
    pub(super) fn read_utf8_u16len(&mut self) -> Result<String> {
        let len = self.read_u16()? as usize;
        let b = self.read_bytes(len)?;
        Ok(std::str::from_utf8(b)?.to_owned())
    }
    #[inline(always)]
    pub(super) fn pool_str<'p>(&self, pool: &'p [impl AsRef<str>], idx: u32) -> Result<&'p str> {
        pool.get(idx as usize)
            .map(AsRef::as_ref)
            .ok_or_else(|| anyhow::anyhow!("string pool index {} out of range (pool size {})", idx, pool.len()))
    }
}
