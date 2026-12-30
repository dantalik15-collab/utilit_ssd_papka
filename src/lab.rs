//! Closed set of synthetic Explorer views. A level is never permission to
//! read a path. The NTFS adapter does not take paths or levels from the probe.
use crate::binding::{Check, NAMES};

pub const LAST_LEVEL: u8 = 20;
const ROOT: &str = "FolderMeterLab";
const NEXT: &str = NAMES[1];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabLevel(u8);

impl LabLevel {
    pub const ROOT: Self = Self(0);

    pub fn new(depth: u8) -> Check<Self> {
        if depth <= LAST_LEVEL {
            Ok(Self(depth))
        } else {
            Err("outside lab depth")
        }
    }

    pub fn depth(self) -> u8 {
        self.0
    }

    pub fn title_matches(self, text: &str) -> bool {
        let expected = if self == Self::ROOT { ROOT } else { NEXT };
        text.strip_prefix(expected)
            .is_some_and(|suffix| matches!(suffix, "" | " - File Explorer" | " - Проводник"))
    }

    pub fn url_matches(self, url: &[u16]) -> bool {
        let expected = "file:///D:/FolderMeterLab"
            .encode_utf16()
            .chain((0..self.0).flat_map(|_| "/FM-Dis".encode_utf16()));
        url.iter().copied().eq(expected)
    }

    pub fn parent_matches(self, path: &str) -> bool {
        let expected = ["D:", ROOT]
            .into_iter()
            .chain(std::iter::repeat_n(NEXT, self.0 as usize));
        path.split('\\').eq(expected)
    }

    pub fn child_slot(self, path: &str) -> Check<usize> {
        let (parent, name) = path.rsplit_once('\\').ok_or("missing parent PIDL")?;
        if !self.parent_matches(parent) {
            return Err("unexpected parent PIDL");
        }
        NAMES
            .iter()
            .position(|&n| n == name)
            .ok_or("unexpected child PIDL")
    }

    /// The middle folder is the next parent. Halve its example allocation
    /// on each descent and alternate the empty row to reveal stale overlays.
    pub fn examples(self) -> [u128; 3] {
        if self == Self::ROOT {
            return [8u128 << 30, 2u128 << 30, 0];
        }
        let half = (2u128 << 30) >> self.0;
        if self.0.is_multiple_of(2) {
            [half, half, 0]
        } else {
            [0, half, half]
        }
    }
}
