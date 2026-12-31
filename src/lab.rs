//! Fixed lab views. A level selects a view in memory, never a path to scan.
use crate::binding::{Check, NAMES};
use crate::snapshot::Snapshot;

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

    /// Only an optional, canonical decimal depth. No paths or trailing flags.
    pub fn from_args(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Self> {
        let Some(flag) = args.next() else {
            return Some(Self::ROOT);
        };
        if flag != "--depth" {
            return None;
        }
        let number = args.next()?;
        let digits = number.to_str()?;
        if !(1..=2).contains(&digits.len())
            || !digits.bytes().all(|c| c.is_ascii_digit())
            || (digits.len() == 2 && digits.starts_with('0'))
            || args.next().is_some()
        {
            return None;
        }
        Self::new(digits.parse().ok()?).ok()
    }

    /// Resolve within a single completed snapshot. IDs are local to it.
    /// Match all three names under each parent, independent of row order.
    pub fn resolve(self, snapshot: &Snapshot) -> Check<(usize, [usize; 3])> {
        let folders = snapshot.folders();
        let mut parent = 0;
        for depth in 0..=self.0 {
            let children = folders[parent].children();
            if children.len() != NAMES.len() {
                return Err("lab level mismatch");
            }
            let mut ids = [None; 3];
            for &id in children {
                let slot = NAMES
                    .iter()
                    .position(|&n| n == folders[id].name())
                    .ok_or("lab level mismatch")?;
                if ids[slot].replace(id).is_some() {
                    return Err("lab level mismatch");
                }
            }
            let [Some(a), Some(b), Some(c)] = ids else {
                return Err("lab level mismatch");
            };
            if depth == self.0 {
                return Ok((parent, [a, b, c]));
            }
            parent = b;
        }
        Err("lab level mismatch")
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
