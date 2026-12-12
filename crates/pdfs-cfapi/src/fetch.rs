//! How much of a file one `FETCH_DATA` hands over.
//!
//! Windows names the range a reader is waiting for (required) and a larger
//! range it would take as well (optional), often up to the end of the file.
//! Handing over some of the optional range saves the callbacks a sequential
//! reader would otherwise cost, one per 4 KiB at first. It is capped, so one
//! callback does not hold a thread for a whole large file, and it is served
//! after the required range, so the reader never waits for it.

/// Cloud Files moves data in units of this many bytes, except at the end of a
/// file.
pub const ALIGN: u64 = 4096;

/// The most of the optional range one callback hands over past the required
/// range.
pub const OPTIONAL_CAP: u64 = 8 << 20;

/// The ranges one `FETCH_DATA` serves, as offsets into the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub start: u64,
    /// The end of what the reader waits for, rounded up to whole units. A
    /// failure before it is reported to Windows.
    pub required_end: u64,
    /// The end of what is handed over. A failure past `required_end` only
    /// stops the transfer: Windows asks again for what it still needs.
    pub end: u64,
}

/// The plan for a request of `required_len` bytes at `required_offset`, with
/// `optional_len` bytes at `optional_offset` on offer, in a file of `size`
/// bytes. Negative values, which Windows never sends, count as zero.
pub fn plan(
    required_offset: i64,
    required_len: i64,
    optional_offset: i64,
    optional_len: i64,
    size: u64,
) -> Plan {
    let start = required_offset.max(0) as u64;
    let round = |end: u64| end.div_ceil(ALIGN).saturating_mul(ALIGN).min(size);
    let required_end = round(start.saturating_add(required_len.max(0) as u64));
    let optional_start = optional_offset.max(0) as u64;
    let optional_end = optional_start.saturating_add(optional_len.max(0) as u64);
    // Only an optional range that continues the required one, so what is
    // handed over stays one run of bytes.
    let end = if optional_len > 0 && optional_start <= required_end && optional_end > required_end {
        round(optional_end.min(required_end.saturating_add(OPTIONAL_CAP)))
    } else {
        required_end
    };
    Plan {
        start,
        required_end,
        end: end.max(required_end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_required_range_is_rounded_to_whole_units_within_the_file() {
        assert_eq!(
            plan(0, 100, 0, 0, 10 * MIB),
            Plan {
                start: 0,
                required_end: 4096,
                end: 4096
            }
        );
        assert_eq!(plan(0, 100, 0, 0, 50).required_end, 50);
    }

    #[test]
    fn an_optional_range_that_follows_is_served_up_to_the_cap() {
        let p = plan(0, 4096, 4096, (100 * MIB) as i64, 100 * MIB);
        assert_eq!(p.required_end, 4096);
        assert_eq!(p.end, 4096 + OPTIONAL_CAP);

        let short = plan(0, 4096, 4096, 10_000, 100 * MIB);
        assert_eq!(short.end, 16384);

        let to_the_end = plan(0, 4096, 0, 20_000, 20_000);
        assert_eq!(to_the_end.end, 20_000);
    }

    #[test]
    fn an_optional_range_apart_from_the_required_one_is_left() {
        let p = plan(0, 4096, MIB as i64, MIB as i64, 10 * MIB);
        assert_eq!(p.end, p.required_end);
        let behind = plan(MIB as i64, 4096, 0, 4096, 10 * MIB);
        assert_eq!(behind.end, behind.required_end);
    }

    #[test]
    fn negative_values_count_as_zero() {
        assert_eq!(
            plan(-5, -1, -1, -1, 100),
            Plan {
                start: 0,
                required_end: 0,
                end: 0
            }
        );
    }
}
