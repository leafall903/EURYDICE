// SPDX-License-Identifier: LicenseRef-OpenWatch-Snapshot-1.0
//! Descriptor-driven, portable Warden client guard validator.
//!
//! # Provenance & Comparison
//!
//! Adapted from the OpenWatch Warden guard validation design
//! (`dll/warden.h` and `dll/warden.cpp`, commit `45b5c2ce`,
//! OpenWatch Snapshot License 1.0):
//!
//! - Reuses the bounded constants (`MAX_SYSTEMS`, `MAX_HANDLERS`,
//!   `MAX_GROUP_DEPTH`, `DEFAULT_REGISTER_SLOT`, `MAX_CODE_SAMPLE_BYTES`) and
//!   the `SameCode` / `SameTable` / XOR-mask verification structure.
//! - Unlike OpenWatch, which terminates the client process on mismatch when
//!   armed, EURYDICE contains zero hardcoded build-specific RVAs or
//!   proprietary byte signatures and fail-safely skips activation with a
//!   structured diagnostic reason whenever the descriptor is missing, invalid,
//!   or does not match the mapped image.
//! - Reuses [`crate::client_guard::MemoryReader`] so all validation stays
//!   portable, pure-Rust, and unit-testable without `unsafe`.

#![forbid(unsafe_code)]

use std::fmt;

use crate::client_guard::MemoryReader;

/// Upper bound on systems inspected in the client's system list (`kMaxSystems`).
pub const MAX_SYSTEMS: u32 = 4096;

/// Upper bound on handlers inspected for one message group (`kMaxHandlers`).
pub const MAX_HANDLERS: u64 = 64;

/// Upper bound on BST traversal depth for message groups (`kMaxDepth`).
pub const MAX_GROUP_DEPTH: usize = 64;

/// Default vtable slot index holding the group-registration method (`kRegisterSlot`).
pub const DEFAULT_REGISTER_SLOT: usize = 3;

/// Maximum byte length accepted by [`same_code`] (matches OpenWatch's 128-byte buffer).
pub const MAX_CODE_SAMPLE_BYTES: usize = 128;

/// Maximum number of vtable slots accepted by [`same_table`].
pub const MAX_TABLE_SLOTS: usize = 32;

/// Width of a vtable pointer entry on x86_64.
pub const POINTER_BYTES: usize = 8;

/// One expected byte sequence at an image-relative RVA.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeCheck<'a> {
    pub label: &'static str,
    pub rva: u32,
    pub expected: &'a [u8],
}

/// One expected vtable at `table_rva` whose entries must point to `base + slot_rva`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TableCheck<'a> {
    pub label: &'static str,
    pub table_rva: u32,
    pub slot_rvas: &'a [u32],
}

/// Runtime-supplied Warden guard descriptor (zero hardcoded build offsets).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WardenDescriptor<'a> {
    pub image_size: usize,
    pub register_slot: usize,
    pub system_table_rva: u32,
    pub listener_table: TableCheck<'a>,
    pub handler_table: TableCheck<'a>,
    pub code_checks: &'a [CodeCheck<'a>],
    pub group_id: u32,
    pub blocked_message_id: u32,
}

/// Reason a [`same_code`] check rejected a code region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeMismatch {
    EmptyPattern,
    PatternTooLarge {
        len: usize,
        max: usize,
    },
    OutOfRange {
        rva: u32,
        len: usize,
        image_size: usize,
    },
    Unreadable {
        address: usize,
        len: usize,
    },
    BytesDiffer {
        offset: usize,
        expected: u8,
        actual: u8,
    },
}

impl fmt::Display for CodeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyPattern => write!(f, "empty code pattern"),
            Self::PatternTooLarge { len, max } => {
                write!(f, "code pattern length {len} exceeds max {max}")
            }
            Self::OutOfRange {
                rva,
                len,
                image_size,
            } => write!(
                f,
                "rva 0x{rva:X} + {len} exceeds image size 0x{image_size:X}"
            ),
            Self::Unreadable { address, len } => {
                write!(f, "cannot read {len} bytes at 0x{address:X}")
            }
            Self::BytesDiffer {
                offset,
                expected,
                actual,
            } => write!(
                f,
                "byte mismatch at +0x{offset:X}: expected 0x{expected:02X}, got 0x{actual:02X}"
            ),
        }
    }
}

/// Reason a [`same_table`] check rejected a vtable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TableMismatch {
    EmptyTable,
    TooManySlots {
        count: usize,
        max: usize,
    },
    OutOfRange {
        table_rva: u32,
        count: usize,
        image_size: usize,
    },
    SlotTargetOutOfRange {
        slot_index: usize,
        slot_rva: u32,
        image_size: usize,
    },
    Unreadable {
        slot_index: usize,
        address: usize,
    },
    SlotDiffers {
        slot_index: usize,
        expected: u64,
        actual: u64,
    },
}

impl fmt::Display for TableMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyTable => write!(f, "empty vtable descriptor"),
            Self::TooManySlots { count, max } => {
                write!(f, "vtable slot count {count} exceeds max {max}")
            }
            Self::OutOfRange {
                table_rva,
                count,
                image_size,
            } => write!(
                f,
                "vtable rva 0x{table_rva:X} ({count} slots) exceeds image size 0x{image_size:X}"
            ),
            Self::SlotTargetOutOfRange {
                slot_index,
                slot_rva,
                image_size,
            } => write!(
                f,
                "slot {slot_index} target rva 0x{slot_rva:X} exceeds image size 0x{image_size:X}"
            ),
            Self::Unreadable {
                slot_index,
                address,
            } => write!(f, "cannot read slot {slot_index} at 0x{address:X}"),
            Self::SlotDiffers {
                slot_index,
                expected,
                actual,
            } => write!(
                f,
                "slot {slot_index} differs: expected 0x{expected:X}, got 0x{actual:X}"
            ),
        }
    }
}

/// Reason descriptor validation skipped guard activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SkipReason {
    MissingDescriptor,
    InvalidImageBounds {
        base: usize,
        end: usize,
        expected_size: usize,
    },
    SystemTableOutOfRange {
        system_table_rva: u32,
        image_size: usize,
    },
    RegisterSlotOutOfRange {
        register_slot: usize,
        slot_count: usize,
    },
    CodeCheckFailed {
        label: &'static str,
        rva: u32,
        detail: CodeMismatch,
    },
    TableCheckFailed {
        label: &'static str,
        table_rva: u32,
        detail: TableMismatch,
    },
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDescriptor => write!(f, "missing Warden descriptor"),
            Self::InvalidImageBounds {
                base,
                end,
                expected_size,
            } => write!(
                f,
                "image bounds 0x{base:X}..0x{end:X} do not match expected size 0x{expected_size:X}"
            ),
            Self::SystemTableOutOfRange {
                system_table_rva,
                image_size,
            } => write!(
                f,
                "system_table rva 0x{system_table_rva:X} exceeds image size 0x{image_size:X}"
            ),
            Self::RegisterSlotOutOfRange {
                register_slot,
                slot_count,
            } => write!(
                f,
                "register slot {register_slot} out of range for {slot_count} listener slots"
            ),
            Self::CodeCheckFailed { label, rva, detail } => {
                write!(f, "code check '{label}' at 0x{rva:X} failed: {detail}")
            }
            Self::TableCheckFailed {
                label,
                table_rva,
                detail,
            } => write!(
                f,
                "table check '{label}' at 0x{table_rva:X} failed: {detail}"
            ),
        }
    }
}

/// Resolved addresses produced when a descriptor passes validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedGuardSlot {
    pub register_slot: usize,
    pub register_entry_address: u64,
    pub register_target_address: u64,
    pub system_table_address: u64,
    pub listener_table_address: u64,
    pub handler_table_address: u64,
    pub group_id: u32,
    pub blocked_message_id: u32,
}

/// Outcome of validating a Warden guard descriptor against mapped memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuardActivation {
    Ready(ResolvedGuardSlot),
    Skipped(SkipReason),
}

/// Derive the XOR mask used by the client's obfuscated system pointer list.
///
/// Mirrors OpenWatch `FindSystem`: `systems_mask - (key ROR 12)`.
pub fn decode_system_mask(systems_mask: u64, key: u64) -> u64 {
    systems_mask.wrapping_sub(key.rotate_right(12))
}

/// Verify that bytes at `base + rva` match `expected` and stay inside `image_size`.
pub fn same_code<R: MemoryReader>(
    reader: &mut R,
    base: usize,
    image_size: usize,
    rva: u32,
    expected: &[u8],
) -> Result<(), CodeMismatch> {
    if expected.is_empty() {
        return Err(CodeMismatch::EmptyPattern);
    }
    if expected.len() > MAX_CODE_SAMPLE_BYTES {
        return Err(CodeMismatch::PatternTooLarge {
            len: expected.len(),
            max: MAX_CODE_SAMPLE_BYTES,
        });
    }
    let offset = usize::try_from(rva).map_err(|_| CodeMismatch::OutOfRange {
        rva,
        len: expected.len(),
        image_size,
    })?;
    if offset
        .checked_add(expected.len())
        .is_none_or(|end| end > image_size)
    {
        return Err(CodeMismatch::OutOfRange {
            rva,
            len: expected.len(),
            image_size,
        });
    }
    let address = base.checked_add(offset).ok_or(CodeMismatch::OutOfRange {
        rva,
        len: expected.len(),
        image_size,
    })?;

    let mut observed = [0u8; MAX_CODE_SAMPLE_BYTES];
    let slice = &mut observed[..expected.len()];
    if !reader.read_bytes(address, slice) {
        return Err(CodeMismatch::Unreadable {
            address,
            len: expected.len(),
        });
    }
    for (idx, (&want, &got)) in expected.iter().zip(slice.iter()).enumerate() {
        if want != got {
            return Err(CodeMismatch::BytesDiffer {
                offset: idx,
                expected: want,
                actual: got,
            });
        }
    }
    Ok(())
}

/// Verify that every 8-byte vtable entry at `base + table_rva` equals `base + slot_rvas[i]`.
pub fn same_table<R: MemoryReader>(
    reader: &mut R,
    base: usize,
    image_size: usize,
    table_rva: u32,
    slot_rvas: &[u32],
) -> Result<(), TableMismatch> {
    if slot_rvas.is_empty() {
        return Err(TableMismatch::EmptyTable);
    }
    if slot_rvas.len() > MAX_TABLE_SLOTS {
        return Err(TableMismatch::TooManySlots {
            count: slot_rvas.len(),
            max: MAX_TABLE_SLOTS,
        });
    }
    let table_bytes =
        slot_rvas
            .len()
            .checked_mul(POINTER_BYTES)
            .ok_or(TableMismatch::OutOfRange {
                table_rva,
                count: slot_rvas.len(),
                image_size,
            })?;
    let table_offset = usize::try_from(table_rva).map_err(|_| TableMismatch::OutOfRange {
        table_rva,
        count: slot_rvas.len(),
        image_size,
    })?;
    if table_offset
        .checked_add(table_bytes)
        .is_none_or(|end| end > image_size)
    {
        return Err(TableMismatch::OutOfRange {
            table_rva,
            count: slot_rvas.len(),
            image_size,
        });
    }
    let table_addr = base
        .checked_add(table_offset)
        .ok_or(TableMismatch::OutOfRange {
            table_rva,
            count: slot_rvas.len(),
            image_size,
        })?;
    let base_u64 = u64::try_from(base).map_err(|_| TableMismatch::OutOfRange {
        table_rva,
        count: slot_rvas.len(),
        image_size,
    })?;

    for (slot_index, &slot_rva) in slot_rvas.iter().enumerate() {
        let slot_offset =
            usize::try_from(slot_rva).map_err(|_| TableMismatch::SlotTargetOutOfRange {
                slot_index,
                slot_rva,
                image_size,
            })?;
        if slot_offset >= image_size {
            return Err(TableMismatch::SlotTargetOutOfRange {
                slot_index,
                slot_rva,
                image_size,
            });
        }
        let entry_offset =
            slot_index
                .checked_mul(POINTER_BYTES)
                .ok_or(TableMismatch::OutOfRange {
                    table_rva,
                    count: slot_rvas.len(),
                    image_size,
                })?;
        let entry_addr = table_addr
            .checked_add(entry_offset)
            .ok_or(TableMismatch::OutOfRange {
                table_rva,
                count: slot_rvas.len(),
                image_size,
            })?;
        let expected = base_u64.checked_add(u64::from(slot_rva)).ok_or(
            TableMismatch::SlotTargetOutOfRange {
                slot_index,
                slot_rva,
                image_size,
            },
        )?;

        let mut raw = [0u8; POINTER_BYTES];
        if !reader.read_bytes(entry_addr, &mut raw) {
            return Err(TableMismatch::Unreadable {
                slot_index,
                address: entry_addr,
            });
        }
        let actual = u64::from_le_bytes(raw);
        if actual != expected {
            return Err(TableMismatch::SlotDiffers {
                slot_index,
                expected,
                actual,
            });
        }
    }
    Ok(())
}

/// Validate a runtime-supplied Warden descriptor against mapped memory.
///
/// Missing, malformed, out-of-range, or mismatched descriptors return
/// [`GuardActivation::Skipped`] with a structured [`SkipReason`] instead of
/// panicking or assuming hardcoded offsets.
pub fn validate_descriptor<R: MemoryReader>(
    reader: &mut R,
    base: usize,
    end: usize,
    descriptor: Option<&WardenDescriptor<'_>>,
) -> GuardActivation {
    let Some(desc) = descriptor else {
        return GuardActivation::Skipped(SkipReason::MissingDescriptor);
    };
    if desc.image_size == 0 || end <= base || end - base != desc.image_size {
        return GuardActivation::Skipped(SkipReason::InvalidImageBounds {
            base,
            end,
            expected_size: desc.image_size,
        });
    }
    let system_table_offset = usize::try_from(desc.system_table_rva).ok();
    if system_table_offset.is_none_or(|off| off >= desc.image_size) {
        return GuardActivation::Skipped(SkipReason::SystemTableOutOfRange {
            system_table_rva: desc.system_table_rva,
            image_size: desc.image_size,
        });
    }
    if desc.register_slot >= desc.listener_table.slot_rvas.len() {
        return GuardActivation::Skipped(SkipReason::RegisterSlotOutOfRange {
            register_slot: desc.register_slot,
            slot_count: desc.listener_table.slot_rvas.len(),
        });
    }
    if let Err(detail) = same_table(
        reader,
        base,
        desc.image_size,
        desc.listener_table.table_rva,
        desc.listener_table.slot_rvas,
    ) {
        return GuardActivation::Skipped(SkipReason::TableCheckFailed {
            label: desc.listener_table.label,
            table_rva: desc.listener_table.table_rva,
            detail,
        });
    }
    if let Err(detail) = same_table(
        reader,
        base,
        desc.image_size,
        desc.handler_table.table_rva,
        desc.handler_table.slot_rvas,
    ) {
        return GuardActivation::Skipped(SkipReason::TableCheckFailed {
            label: desc.handler_table.label,
            table_rva: desc.handler_table.table_rva,
            detail,
        });
    }
    for check in desc.code_checks {
        if let Err(detail) = same_code(reader, base, desc.image_size, check.rva, check.expected) {
            return GuardActivation::Skipped(SkipReason::CodeCheckFailed {
                label: check.label,
                rva: check.rva,
                detail,
            });
        }
    }

    let Some(base_u64) = u64::try_from(base).ok() else {
        return GuardActivation::Skipped(SkipReason::InvalidImageBounds {
            base,
            end,
            expected_size: desc.image_size,
        });
    };
    let listener_table_address = base_u64.saturating_add(u64::from(desc.listener_table.table_rva));
    let register_entry_offset = desc.register_slot.saturating_mul(POINTER_BYTES);
    let register_entry_address =
        listener_table_address.saturating_add(u64::try_from(register_entry_offset).unwrap_or(0));
    let register_target_rva = desc.listener_table.slot_rvas[desc.register_slot];

    GuardActivation::Ready(ResolvedGuardSlot {
        register_slot: desc.register_slot,
        register_entry_address,
        register_target_address: base_u64.saturating_add(u64::from(register_target_rva)),
        system_table_address: base_u64.saturating_add(u64::from(desc.system_table_rva)),
        listener_table_address,
        handler_table_address: base_u64.saturating_add(u64::from(desc.handler_table.table_rva)),
        group_id: desc.group_id,
        blocked_message_id: desc.blocked_message_id,
    })
}

/// Validate a descriptor and emit one structured diagnostic line via `log`.
pub fn validate_and_log<R: MemoryReader, F: FnMut(&str)>(
    reader: &mut R,
    base: usize,
    end: usize,
    descriptor: Option<&WardenDescriptor<'_>>,
    mut log: F,
) -> GuardActivation {
    let activation = validate_descriptor(reader, base, end, descriptor);
    match &activation {
        GuardActivation::Ready(slot) => {
            let line = format!(
                "warden_guard: status=ready register_slot={} entry=0x{:X} target=0x{:X} group=0x{:X} blocked_msg={}",
                slot.register_slot,
                slot.register_entry_address,
                slot.register_target_address,
                slot.group_id,
                slot.blocked_message_id,
            );
            log(&line);
        }
        GuardActivation::Skipped(reason) => {
            let line = format!("warden_guard: status=skipped reason=\"{reason}\"");
            log(&line);
        }
    }
    activation
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const TEST_BASE: usize = 0x1_4000_0000;
    const TEST_IMAGE_SIZE: usize = 0x2000;
    const TEST_END: usize = TEST_BASE + TEST_IMAGE_SIZE;

    const SYSTEM_TABLE_RVA: u32 = 0x0100;
    const LISTENER_TABLE_RVA: u32 = 0x0200;
    const HANDLER_TABLE_RVA: u32 = 0x0300;
    const LISTENER_SLOTS: [u32; 5] = [0x0400, 0x0410, 0x0420, 0x0430, 0x0440];
    const HANDLER_SLOTS: [u32; 4] = [0x0500, 0x0510, 0x0520, 0x0530];
    const CODE_RVA: u32 = 0x0600;
    const CODE_BYTES: [u8; 6] = [0x55, 0x48, 0x89, 0xE5, 0x31, 0xC0];

    struct MockMemory {
        bytes: BTreeMap<usize, u8>,
    }

    impl MockMemory {
        fn new() -> Self {
            Self {
                bytes: BTreeMap::new(),
            }
        }

        fn write_bytes(&mut self, addr: usize, data: &[u8]) {
            for (i, &b) in data.iter().enumerate() {
                self.bytes.insert(addr + i, b);
            }
        }

        fn write_table(&mut self, base: usize, table_rva: u32, slots: &[u32]) {
            let table_addr = base + usize::try_from(table_rva).expect("rva fits usize");
            for (i, &slot_rva) in slots.iter().enumerate() {
                let target = u64::try_from(base).expect("base fits u64") + u64::from(slot_rva);
                self.write_bytes(table_addr + i * POINTER_BYTES, &target.to_le_bytes());
            }
        }

        fn with_valid_fixture() -> Self {
            let mut mem = Self::new();
            mem.write_table(TEST_BASE, LISTENER_TABLE_RVA, &LISTENER_SLOTS);
            mem.write_table(TEST_BASE, HANDLER_TABLE_RVA, &HANDLER_SLOTS);
            mem.write_bytes(
                TEST_BASE + usize::try_from(CODE_RVA).expect("rva fits usize"),
                &CODE_BYTES,
            );
            mem
        }
    }

    impl MemoryReader for MockMemory {
        fn read_bytes(&mut self, address: usize, dst: &mut [u8]) -> bool {
            for (i, out) in dst.iter_mut().enumerate() {
                let Some(&byte) = self.bytes.get(&(address + i)) else {
                    return false;
                };
                *out = byte;
            }
            true
        }
    }

    fn valid_descriptor<'a>(code_checks: &'a [CodeCheck<'a>]) -> WardenDescriptor<'a> {
        WardenDescriptor {
            image_size: TEST_IMAGE_SIZE,
            register_slot: DEFAULT_REGISTER_SLOT,
            system_table_rva: SYSTEM_TABLE_RVA,
            listener_table: TableCheck {
                label: "listener_table",
                table_rva: LISTENER_TABLE_RVA,
                slot_rvas: &LISTENER_SLOTS,
            },
            handler_table: TableCheck {
                label: "handler_table",
                table_rva: HANDLER_TABLE_RVA,
                slot_rvas: &HANDLER_SLOTS,
            },
            code_checks,
            group_id: 0x0000_1234,
            blocked_message_id: 42,
        }
    }

    #[test]
    fn same_code_accepts_matching_bytes_and_rejects_mismatch_or_out_of_range() {
        let mut mem = MockMemory::with_valid_fixture();
        assert_eq!(
            same_code(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, CODE_RVA, &CODE_BYTES),
            Ok(())
        );

        let mut wrong = CODE_BYTES;
        wrong[3] = 0xFF;
        assert_eq!(
            same_code(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, CODE_RVA, &wrong),
            Err(CodeMismatch::BytesDiffer {
                offset: 3,
                expected: 0xFF,
                actual: CODE_BYTES[3],
            })
        );

        assert_eq!(
            same_code(
                &mut mem,
                TEST_BASE,
                TEST_IMAGE_SIZE,
                u32::try_from(TEST_IMAGE_SIZE - 2).expect("size fits u32"),
                &CODE_BYTES
            ),
            Err(CodeMismatch::OutOfRange {
                rva: u32::try_from(TEST_IMAGE_SIZE - 2).expect("size fits u32"),
                len: CODE_BYTES.len(),
                image_size: TEST_IMAGE_SIZE,
            })
        );

        assert_eq!(
            same_code(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, CODE_RVA, &[]),
            Err(CodeMismatch::EmptyPattern)
        );

        let oversized = [0x90u8; MAX_CODE_SAMPLE_BYTES + 1];
        assert_eq!(
            same_code(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, CODE_RVA, &oversized),
            Err(CodeMismatch::PatternTooLarge {
                len: MAX_CODE_SAMPLE_BYTES + 1,
                max: MAX_CODE_SAMPLE_BYTES,
            })
        );

        assert_eq!(
            same_code(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, 0x0900, &CODE_BYTES),
            Err(CodeMismatch::Unreadable {
                address: TEST_BASE + 0x0900,
                len: CODE_BYTES.len(),
            })
        );
    }

    #[test]
    fn same_table_accepts_matching_slots_and_rejects_mismatch_or_out_of_range() {
        let mut mem = MockMemory::with_valid_fixture();
        assert_eq!(
            same_table(
                &mut mem,
                TEST_BASE,
                TEST_IMAGE_SIZE,
                LISTENER_TABLE_RVA,
                &LISTENER_SLOTS
            ),
            Ok(())
        );

        let mut wrong_slots = LISTENER_SLOTS;
        wrong_slots[2] = 0x0999;
        let base_u64 = u64::try_from(TEST_BASE).expect("base fits u64");
        assert_eq!(
            same_table(
                &mut mem,
                TEST_BASE,
                TEST_IMAGE_SIZE,
                LISTENER_TABLE_RVA,
                &wrong_slots
            ),
            Err(TableMismatch::SlotDiffers {
                slot_index: 2,
                expected: base_u64 + 0x0999,
                actual: base_u64 + u64::from(LISTENER_SLOTS[2]),
            })
        );

        assert_eq!(
            same_table(
                &mut mem,
                TEST_BASE,
                TEST_IMAGE_SIZE,
                u32::try_from(TEST_IMAGE_SIZE - POINTER_BYTES).expect("size fits u32"),
                &LISTENER_SLOTS
            ),
            Err(TableMismatch::OutOfRange {
                table_rva: u32::try_from(TEST_IMAGE_SIZE - POINTER_BYTES).expect("size fits u32"),
                count: LISTENER_SLOTS.len(),
                image_size: TEST_IMAGE_SIZE,
            })
        );

        let bad_target = [
            0x0400,
            u32::try_from(TEST_IMAGE_SIZE).expect("size fits u32"),
        ];
        mem.write_table(TEST_BASE, 0x0800, &bad_target);
        assert_eq!(
            same_table(&mut mem, TEST_BASE, TEST_IMAGE_SIZE, 0x0800, &bad_target),
            Err(TableMismatch::SlotTargetOutOfRange {
                slot_index: 1,
                slot_rva: u32::try_from(TEST_IMAGE_SIZE).expect("size fits u32"),
                image_size: TEST_IMAGE_SIZE,
            })
        );

        assert_eq!(
            same_table(
                &mut mem,
                TEST_BASE,
                TEST_IMAGE_SIZE,
                LISTENER_TABLE_RVA,
                &[]
            ),
            Err(TableMismatch::EmptyTable)
        );
    }

    #[test]
    fn missing_or_mismatched_descriptor_skips_cleanly_and_logs_reason() {
        let mut mem = MockMemory::with_valid_fixture();
        let mut logs = Vec::new();
        let missing = validate_and_log(&mut mem, TEST_BASE, TEST_END, None, |line| {
            logs.push(line.to_owned());
        });
        assert_eq!(
            missing,
            GuardActivation::Skipped(SkipReason::MissingDescriptor)
        );
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("status=skipped"));
        assert!(logs[0].contains("missing Warden descriptor"));

        let bad_code = [CodeCheck {
            label: "receive",
            rva: CODE_RVA,
            expected: &[0x90, 0x90, 0x90],
        }];
        let desc = valid_descriptor(&bad_code);
        logs.clear();
        let mismatched = validate_and_log(&mut mem, TEST_BASE, TEST_END, Some(&desc), |line| {
            logs.push(line.to_owned());
        });
        assert_eq!(
            mismatched,
            GuardActivation::Skipped(SkipReason::CodeCheckFailed {
                label: "receive",
                rva: CODE_RVA,
                detail: CodeMismatch::BytesDiffer {
                    offset: 0,
                    expected: 0x90,
                    actual: CODE_BYTES[0],
                },
            })
        );
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("status=skipped"));
        assert!(logs[0].contains("receive"));

        let mut bad_slot_desc = valid_descriptor(&[]);
        bad_slot_desc.register_slot = LISTENER_SLOTS.len();
        assert_eq!(
            validate_descriptor(&mut mem, TEST_BASE, TEST_END, Some(&bad_slot_desc)),
            GuardActivation::Skipped(SkipReason::RegisterSlotOutOfRange {
                register_slot: LISTENER_SLOTS.len(),
                slot_count: LISTENER_SLOTS.len(),
            })
        );

        assert_eq!(
            validate_descriptor(&mut mem, TEST_BASE, TEST_END + 0x100, Some(&desc)),
            GuardActivation::Skipped(SkipReason::InvalidImageBounds {
                base: TEST_BASE,
                end: TEST_END + 0x100,
                expected_size: TEST_IMAGE_SIZE,
            })
        );
    }

    #[test]
    fn valid_descriptor_passes_and_reports_resolved_slot() {
        let mut mem = MockMemory::with_valid_fixture();
        let checks = [CodeCheck {
            label: "receive",
            rva: CODE_RVA,
            expected: &CODE_BYTES,
        }];
        let desc = valid_descriptor(&checks);
        let mut logs = Vec::new();

        let activation = validate_and_log(&mut mem, TEST_BASE, TEST_END, Some(&desc), |line| {
            logs.push(line.to_owned());
        });

        let base_u64 = u64::try_from(TEST_BASE).expect("base fits u64");
        let expected_slot = ResolvedGuardSlot {
            register_slot: DEFAULT_REGISTER_SLOT,
            register_entry_address: base_u64
                + u64::from(LISTENER_TABLE_RVA)
                + u64::try_from(DEFAULT_REGISTER_SLOT * POINTER_BYTES).expect("offset fits u64"),
            register_target_address: base_u64 + u64::from(LISTENER_SLOTS[DEFAULT_REGISTER_SLOT]),
            system_table_address: base_u64 + u64::from(SYSTEM_TABLE_RVA),
            listener_table_address: base_u64 + u64::from(LISTENER_TABLE_RVA),
            handler_table_address: base_u64 + u64::from(HANDLER_TABLE_RVA),
            group_id: 0x0000_1234,
            blocked_message_id: 42,
        };
        assert_eq!(activation, GuardActivation::Ready(expected_slot));
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("status=ready"));
        assert!(logs[0].contains("register_slot=3"));
    }

    #[test]
    fn decode_system_mask_rotates_key_right_by_12_and_subtracts_wrapping() {
        let key: u64 = 0x1234_5678_9ABC_DEF0;
        let mask: u64 = 0x0000_0000_0000_0010;
        assert_eq!(
            decode_system_mask(mask, key),
            mask.wrapping_sub(key.rotate_right(12))
        );
    }
}
