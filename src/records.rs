//! Safe decoder for FileIdExtdDirectoryInfo on Windows x64.
//! The Windows adapter verifies offsets against windows-rs at compile time.
pub const NAME: usize = 88;
pub const ATTR: usize = 56;
pub const ID: usize = 72;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: [u8; 16],
    pub attrs: u32,
}
impl Entry {
    pub fn allowed(&self, directory: bool) -> bool {
        // sparse, reparse, compressed, offline, encrypted, recall on open/data
        const EXCLUDED: u32 = 0x200 | 0x400 | 0x800 | 0x1000 | 0x4000 | 0x40000 | 0x400000;
        self.attrs & EXCLUDED == 0 && (self.attrs & 0x10 != 0) == directory && self.id != [0; 16]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidRecord;

pub fn find(mut page: &[u8], name: &[u16]) -> Result<Option<Entry>, InvalidRecord> {
    let mut matched = None;
    loop {
        let header = page.get(..NAME).ok_or(InvalidRecord)?;
        let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let next = word(0) as usize;
        let len = word(ATTR + 4) as usize;
        if len == 0 || len > 510 || !len.is_multiple_of(2) {
            return Err(InvalidRecord);
        }
        let filename = page.get(NAME..NAME + len).ok_or(InvalidRecord)?;
        if filename
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .eq(name.iter().copied())
        {
            if matched.is_some() {
                return Err(InvalidRecord);
            }
            matched = Some(Entry {
                id: header[ID..NAME].try_into().unwrap(),
                attrs: word(ATTR),
            });
        }
        if next == 0 {
            return Ok(matched);
        }
        if !next.is_multiple_of(8) || next < NAME + len {
            return Err(InvalidRecord);
        }
        page = page.get(next..).ok_or(InvalidRecord)?;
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
