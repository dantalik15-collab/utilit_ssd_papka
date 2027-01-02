//! Safe decoder for FileIdExtdDirectoryInfo on Windows x64.
//! The Windows adapter verifies offsets against windows-rs at compile time.
pub const FIRST_PAGE_BYTES: usize = 4096;
const MAX_NAME_BYTES: usize = 255 * 2;
pub const NAME: usize = 88;
pub const CHANGE: usize = 32;
pub const EOF: usize = 40;
pub const ALLOC: usize = 48;
pub const ATTR: usize = 56;
pub const TAG: usize = 68;
pub const ID: usize = 72;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: [u8; 16],
    pub attrs: u32,
    pub tag: u32,
    pub change: i64,
    pub logical: i64,
    pub allocated: i64,
}
impl Entry {
    pub fn allowed(&self, directory: bool) -> bool {
        allowed_object(self.attrs, self.tag, self.id, directory)
            && self.allocated >= 0
            && self.logical >= 0
    }
    pub fn matches_file(&self, change: i64, logical: i64, allocated: i64) -> bool {
        self.allowed(false)
            && self.change == change
            && self.logical == logical
            && self.allocated == allocated
    }
}
pub fn allowed_object(attrs: u32, tag: u32, id: [u8; 16], directory: bool) -> bool {
    // Only ordinary local metadata. Reject unknown flags, including cloud
    // pin states, before opening the child. NORMAL is valid only on its own.
    const BASIC: u32 = 0x1 | 0x2 | 0x4 | 0x10 | 0x20 | 0x80 | 0x100 | 0x2000;
    attrs & !BASIC == 0
        && (attrs & 0x80 == 0 || attrs == 0x80)
        && (attrs & 0x10 != 0) == directory
        && id != [0; 16]
        && tag == 0
}

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidRecord;

/// Decode exactly one record, leaving the following records for the next turn.
/// No string conversion or heap allocation. The destination holds one NTFS name.
pub fn next<'a>(
    page: &mut &[u8],
    name: &'a mut [u16; 255],
) -> Result<(Entry, &'a [u16]), InvalidRecord> {
    let header = page.get(..NAME).ok_or(InvalidRecord)?;
    let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let large = |i: usize| i64::from_le_bytes(header[i..i + 8].try_into().unwrap());
    let next = word(0) as usize;
    let len = word(ATTR + 4) as usize;
    if len == 0 || len > MAX_NAME_BYTES || !len.is_multiple_of(2) {
        return Err(InvalidRecord);
    }
    let bytes = page.get(NAME..NAME + len).ok_or(InvalidRecord)?;
    let name = &mut name[..len / 2];
    for (out, &pair) in name.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *out = u16::from_le_bytes(pair);
    }
    let entry = Entry {
        id: header[ID..NAME].try_into().unwrap(),
        attrs: word(ATTR),
        tag: word(TAG),
        change: large(CHANGE),
        logical: large(EOF),
        allocated: large(ALLOC),
    };
    if next == 0 {
        *page = &[];
    } else {
        if !next.is_multiple_of(8) || next < NAME + len || next > page.len() - NAME {
            return Err(InvalidRecord);
        }
        *page = &page[next..];
    }
    Ok((entry, name))
}

pub fn component(name: &[u16]) -> bool {
    (1..=255).contains(&name.len())
        && !matches!(name, [46] | [46, 46])
        && !name.iter().any(|c| matches!(c, 0 | 47 | 58 | 92))
}

/// A scheduling hint only. Walk a copy of the slice with the ordinary
/// decoder. Dot entries do not spend a turn. Never advance the real cursor.
pub fn fills_turn(page: &[u8]) -> Result<bool, InvalidRecord> {
    defer_first_page(page, false)
}

/// A long name can fill the page well before the record quota. On a
/// cold start only, yield if another maximum-length record might not fit.
/// The last offset says nothing about whether more records actually exist.
pub fn defer_first_page(mut page: &[u8], cold: bool) -> Result<bool, InvalidRecord> {
    let capacity = page.len();
    let mut buffer = [0; 255];
    let mut count = 0;
    while !page.is_empty() {
        let offset = capacity - page.len();
        let (_, name) = next(&mut page, &mut buffer)?;
        if !matches!(name, [46] | [46, 46]) {
            count += 1;
            if count == crate::scan::FIRST_TURN {
                return Ok(true);
            }
        }
        if cold && page.is_empty() && count > 0 && capacity == FIRST_PAGE_BYTES {
            let end = (offset + NAME + size_of_val(name)).next_multiple_of(8);
            return Ok(capacity.saturating_sub(end) < NAME + MAX_NAME_BYTES);
        }
    }
    Ok(false)
}

pub fn find(mut page: &[u8], name: &[u16]) -> Result<Option<Entry>, InvalidRecord> {
    let mut matched = None;
    let mut buffer = [0; 255];
    loop {
        let (entry, actual) = next(&mut page, &mut buffer)?;
        if actual == name && matched.replace(entry).is_some() {
            return Err(InvalidRecord);
        }
        if page.is_empty() {
            return Ok(matched);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> [u8; 96] {
        let mut a = [0u8; 96];
        a[60] = 2;
        a[72] = 1;
        a[NAME] = b'A';
        a
    }
    #[test]
    fn exact_match_and_bounds() {
        let a = record();
        for len in 0..90 {
            assert!(find(&a[..len], &[65]).is_err());
        }
        assert_eq!(find(&a, &[97]), Ok(None));
        let mut first = a;
        first[0] = 96;
        first[NAME] = 66;
        assert_eq!(find(&[first, a].concat(), &[65]), find(&a, &[65]));
        assert!(find(&[first, first, a].concat(), &[66]).is_err());
    }
    #[test]
    fn peek_excludes_dot_entries_and_rejects_bad_offsets() {
        let mut entries = [record(); 34];
        for entry in &mut entries[..33] {
            entry[..4].copy_from_slice(&96u32.to_le_bytes());
        }
        entries[0][NAME] = 46;
        entries[1][NAME] = 46;
        entries[1][NAME + 2] = 46;
        entries[1][60] = 4;
        assert_eq!(fills_turn(entries.as_flattened()), Ok(true));
        entries[32][..4].fill(0);
        assert_eq!(fills_turn(entries.as_flattened()), Ok(false));
        entries[32][0] = 1;
        assert_eq!(fills_turn(entries.as_flattened()), Err(InvalidRecord));
    }
    #[test]
    fn cold_hint_uses_aligned_tail_without_consuming_the_page() {
        let mut page = [0; FIRST_PAGE_BYTES];
        // Six records, first five each occupy 600 bytes with padding.
        for chunk in page[..3000].as_chunks_mut::<600>().0 {
            chunk[..4].copy_from_slice(&600u32.to_le_bytes());
            chunk[60..64].copy_from_slice(&510u32.to_le_bytes());
            chunk[NAME..NAME + 510].fill(65);
        }
        for (len, defer) in [(408u32, false), (410, true), (510, true)] {
            page[3060..3064].copy_from_slice(&len.to_le_bytes());
            page[3000 + NAME..].fill(65);
            assert_eq!(defer_first_page(&page, true), Ok(defer));
            assert_eq!(fills_turn(&page), Ok(false));
            let mut rest = page.as_slice();
            for _ in 0..6 {
                next(&mut rest, &mut [0; 255]).unwrap();
            }
            assert!(rest.is_empty());
        }
        page[3000] = 1;
        assert_eq!(defer_first_page(&page, true), Err(InvalidRecord));
    }
    #[test]
    fn invalid_offsets_and_lengths() {
        for n in [1u32, 8, 88, 92, 96, u32::MAX] {
            let mut a = record();
            a[..4].copy_from_slice(&n.to_le_bytes());
            assert!(find(&a, &[65]).is_err());
        }
        for n in [0u32, 1, 3, 10, 512, u32::MAX] {
            let mut a = record();
            a[60..64].copy_from_slice(&n.to_le_bytes());
            assert!(find(&a, &[65]).is_err());
        }
    }
    #[test]
    fn skip_unsafe_before_open() {
        let mut e = find(&record(), &[65]).unwrap().unwrap();
        assert!(e.allowed(false));
        assert!(!e.allowed(true));
        e.attrs = 0x10;
        assert!(e.allowed(true));
        assert!(!e.allowed(false));
        for n in [0x200, 0x400, 0x800, 0x1000, 0x4000, 0x40000, 0x400000] {
            e.attrs = 0x10 | n;
            assert!(!e.allowed(true));
        }
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    #[test]
    fn stable_id_does_not_imply_stable_size() {
        let mut bytes = [0u8; 96];
        bytes[60] = 2;
        bytes[72] = 9;
        bytes[88] = b'A';
        bytes[32..40].copy_from_slice(&123i64.to_le_bytes());
        bytes[40..48].copy_from_slice(&511i64.to_le_bytes());
        bytes[48..56].copy_from_slice(&4096i64.to_le_bytes());
        let e = find(&bytes, &[65]).unwrap().unwrap();
        assert!(e.matches_file(123, 511, 4096));
        for (t, n, a) in [(124, 511, 4096), (123, 512, 4096), (123, 511, 8192)] {
            assert!(!e.matches_file(t, n, a));
        }
    }
    #[test]
    fn reject_inconsistent_flags_and_corrupt_sizes() {
        let e = Entry {
            id: [1; 16],
            attrs: 0x80,
            tag: 0,
            change: 1,
            logical: 12,
            allocated: 0,
        };
        assert!(e.matches_file(1, 12, 0)); // resident data
        for wrong in [
            Entry { tag: 1, ..e },
            Entry { id: [0; 16], ..e },
            Entry { logical: -1, ..e },
            Entry { allocated: -1, ..e },
        ] {
            assert!(!wrong.allowed(false));
        }
    }
}

#[test]
fn only_known_local_attributes_may_pass() {
    for flag in [
        0x40, 0x200, 0x400, 0x800, 0x1000, 0x4000, 0x8000, 0x10000, 0x20000, 0x40000, 0x80000,
        0x100000, 0x400000, 0x80000000,
    ] {
        assert!(!allowed_object(0x20 | flag, 0, [1; 16], false));
        assert!(!allowed_object(0x10 | flag, 0, [1; 16], true));
    }
    assert!(allowed_object(0x2017, 0, [1; 16], true));
    assert!(allowed_object(0x27, 0, [1; 16], false));
    assert!(!allowed_object(0x90, 0, [1; 16], true));
    assert!(!allowed_object(0x10, 0xa0000003, [1; 16], true));
}

/// Only a well-formed batch consisting entirely of FILE_ACTION_MODIFIED
/// may start another cold pass. Read aligned headers, never names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notification {
    Modified,
    Membership,
}

pub fn notification(words: &[u32], bytes: usize) -> Result<Notification, InvalidRecord> {
    if !(14..=16_384).contains(&bytes) || bytes > size_of_val(words) {
        return Err(InvalidRecord);
    }
    let mut offset = 0;
    let mut result = Notification::Modified;
    loop {
        let remaining = bytes - offset;
        if remaining < 14 {
            return Err(InvalidRecord);
        }
        let header = &words[offset / 4..];
        let next = header[0] as usize;
        match header[1] {
            3 => {}
            1 | 2 | 4 | 5 => result = Notification::Membership,
            _ => return Err(InvalidRecord),
        }
        let len = header[2] as usize;
        if len == 0 || !len.is_multiple_of(2) || len > remaining - 12 {
            return Err(InvalidRecord);
        }
        let end = 12 + len;
        if next == 0 {
            return if remaining == end
                || remaining == end.next_multiple_of(4)
                || remaining == end.next_multiple_of(8)
            {
                Ok(result)
            } else {
                Err(InvalidRecord)
            };
        }
        if next > remaining || (next != end.next_multiple_of(4) && next != end.next_multiple_of(8))
        {
            return Err(InvalidRecord);
        }
        offset += next;
    }
}

#[cfg(test)]
mod notification_tests {
    use super::{Notification::*, notification};

    #[test]
    fn membership_wins_even_after_a_modification() {
        for action in 1..=5 {
            let single = [0, action, 2, 0xffff_ffff];
            let expected = if action == 3 { Modified } else { Membership };
            for bytes in [14, 16] {
                assert_eq!(notification(&single, bytes), Ok(expected));
            }
            for (a, b) in [(3, action), (action, 3)] {
                assert_eq!(notification(&[16, a, 4, 0, 0, b, 2, 0], 30), Ok(expected));
            }
        }
    }

    #[test]
    fn malformed_or_overflowed_batches_are_not_retryable() {
        let mut pair = [16, 3, 4, 0, 0, 3, 2, 0];
        for bytes in (0..30).chain([31, 33, 16385, usize::MAX]) {
            assert!(notification(&pair, bytes).is_err());
        }
        for (i, bad) in [
            (0, 0),
            (0, 12),
            (0, 15),
            (0, 20),
            (0, u32::MAX),
            (1, 0),
            (1, 6),
            (2, 6),
            (2, u32::MAX),
            (4, 16),
            (5, 9),
            (6, 0),
            (6, 1),
            (6, 4),
        ] {
            let old = std::mem::replace(&mut pair[i], bad);
            assert!(notification(&pair, 30).is_err());
            pair[i] = old;
        }
    }

    #[test]
    fn exact_buffer_limit_checks_the_last_action() {
        let mut page = [0u32; 4096];
        for record in page.as_chunks_mut::<4>().0 {
            record.copy_from_slice(&[16, 3, 4, 0]);
        }
        page[4092] = 0;
        assert_eq!(notification(&page, 16384), Ok(Modified));
        page[4093] = 5;
        assert_eq!(notification(&page, 16384), Ok(Membership));
        assert!(notification(&page, 16383).is_err());
    }
}
