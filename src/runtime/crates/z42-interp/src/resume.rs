//! Restore a bytecode activation. The host owns the frame and its GC roots.
use z42_engine::StepInput;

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

impl ResumeSite<'_> {
    /// Restore live registers before delivering the completion. A thrown
    /// completion enters handler lookup without overwriting the destination.
    pub fn restore<V: Copy, E>(&self, live: &[V], null: V, incoming: StepInput<V>,
        mut write: impl FnMut(u32, V, bool) -> Result<(), E>) -> Result<ResumeEntry<V>, E> {
        for (i, &reg) in self.live_regs.iter().enumerate() {
            let value = live.get(i).copied().unwrap_or(null);
            write(reg.into(), value, self.struct_flags.get(i).copied().unwrap_or(false))?;
        }
        let block_idx = self.block as usize;
        match incoming {
            StepInput::Value(value) => {
                write(self.dst_reg, value, self.expects_sret)?;
                Ok(ResumeEntry::At { block_idx, instr_idx: self.instruction as usize })
            }
            StepInput::Thrown(thrown) => Ok(ResumeEntry::ThrowAt { block_idx, thrown }),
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
            (StepInput::Value(11), ResumeEntry::At { block_idx: 2, instr_idx: 8 }, 3),
            (StepInput::Thrown(11), ResumeEntry::ThrowAt { block_idx: 2, thrown: 11 }, 2),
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
        let result = SITE.restore(&[9], 0, StepInput::Value(11), |reg, _, _| Err(reg));
        assert_eq!(result, Err(7));
    }
}
