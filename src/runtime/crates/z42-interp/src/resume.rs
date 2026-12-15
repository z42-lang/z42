//! Restore a bytecode activation. The host owns the frame and its GC roots.

#[derive(Debug, PartialEq)]
pub enum ResumeEntry<V> {
    At { block_idx: usize, instr_idx: usize },
    ThrowAt { block_idx: usize, thrown: V },
}

pub struct ResumeSite<'a> {
    pub live_regs: &'a [u16],
    pub struct_flags: &'a [bool],
    pub dst_reg: u32,
    pub expects_sret: bool,
    pub block: u32,
    pub instruction: u32,
}

use crate::frame::{Frame, Pool};

/// The host owns object identity, arena allocation and the inline cache storage.
/// Aliasing is scoped to a single restoration, including its return destination.
pub trait RestoreHost {
    type P: Pool;
    type Key: Copy;
    type Cache: Default + AsRef<[(Self::Key, <Self::P as Pool>::Value)]>
        + Extend<(Self::Key, <Self::P as Pool>::Value)>;
    fn pool(&self) -> &Self::P;
    fn boxed(value: <Self::P as Pool>::Value) -> Result<Option<Self::Key>, <Self::P as Pool>::Error>;
    fn same(a: Self::Key, b: Self::Key) -> bool;
    fn unbox(&self, frame: u32, key: Self::Key) -> Result<<Self::P as Pool>::Value, <Self::P as Pool>::Error>;
}

impl ResumeSite<'_> {
    pub fn frame<'a, P: Pool, H: RestoreHost<P = P>>(
        &self, host: &H, max_reg: u32, types: &'a [String],
        live: &[P::Value], incoming: Result<P::Value, P::Value>,
    ) -> Result<(Frame<'a, P>, ResumeEntry<P::Value>), P::Error> {
        let mut frame = Frame::new(host.pool(), &[], max_reg);
        frame.method_type_args = types;
        let mut cache = H::Cache::default();
        let entry = self.restore(live, P::null(), incoming, |reg, mut value, unbox| {
            if unbox {
                if let Some(key) = H::boxed(value)? {
                    value = match cache.as_ref().iter().find(|&&(k, _)| H::same(k, key)) {
                        Some(&(_, slot)) => slot,
                        None => {
                            let slot = host.unbox(frame.frame_id(host.pool()), key)?;
                            cache.extend([(key, slot)]);
                            slot
                        }
                    };
                }
            }
            frame.set(reg, value);
            Ok::<_, P::Error>(())
        })?;
        Ok((frame, entry))
    }

    /// Restore live registers before delivering the completion. A thrown
    /// completion enters handler lookup without overwriting the destination.
    pub fn restore<V: Copy, E>(&self, live: &[V], null: V, incoming: Result<V, V>,
        mut write: impl FnMut(u32, V, bool) -> Result<(), E>) -> Result<ResumeEntry<V>, E> {
        for (i, &reg) in self.live_regs.iter().enumerate() {
            let value = live.get(i).copied().unwrap_or(null);
            write(reg.into(), value, self.struct_flags.get(i).copied().unwrap_or(false))?;
        }
        let block_idx = self.block as usize;
        match incoming {
            Ok(value) => {
                write(self.dst_reg, value, self.expects_sret)?;
                Ok(ResumeEntry::At { block_idx, instr_idx: self.instruction as usize })
            }
            Err(thrown) => Ok(ResumeEntry::ThrowAt { block_idx, thrown }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: ResumeSite<'static> = ResumeSite {
        live_regs: &[7, 3], struct_flags: &[true], dst_reg: 3, expects_sret: true,
        block: 2, instruction: 8,
    };

    #[test]
    fn destination_is_written_last_only_for_normal_completion() {
        for (input, expected, count) in [
            (Ok(11), ResumeEntry::At { block_idx: 2, instr_idx: 8 }, 3),
            (Err(11), ResumeEntry::ThrowAt { block_idx: 2, thrown: 11 }, 2),
        ] {
            let mut writes = Vec::new();
            let entry = SITE.restore(&[9], 0, input, |reg, value, unbox| {
                writes.push((reg, value, unbox));
                Ok::<_, ()>(())
            });
            assert_eq!(entry, Ok(expected));
            assert_eq!(writes, &[(7, 9, true), (3, 0, false), (3, 11, true)][..count]);
        }
    }

    #[test]
    fn a_failed_live_write_aborts_delivery() {
        let result = SITE.restore(&[9], 0, Ok(11), |reg, _, _| Err(reg));
        assert_eq!(result, Err(7));
    }
}
