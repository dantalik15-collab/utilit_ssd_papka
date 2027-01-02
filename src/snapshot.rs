//! An immutable, bounded view of a completed lab scan. Names are display
//! strings only. There are no filesystem handles, paths or file names here.
use crate::{
    Size,
    binding::{Check, NAMES},
    scan::{Reading, Schedule},
};

pub const MAX_FOLDERS: usize = 2048;

#[derive(Debug)]
pub struct Folder {
    name: String,
    parent: Option<(usize, usize)>,
    children: Vec<usize>,
    direct: u128,
    total: u128,
    files: u32,
    hard_links: u32,
    depth: u32,
}

impl Folder {
    fn new(name: String, parent: Option<(usize, usize)>, depth: u32) -> Self {
        Self {
            name,
            parent,
            children: Vec::new(),
            direct: 0,
            total: 0,
            files: 0,
            hard_links: 0,
            depth,
        }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Zero is the report root. No parent walk is needed during painting.
    pub fn depth(&self) -> u32 {
        self.depth
    }
    pub fn total(&self) -> u128 {
        self.total
    }
    /// All accepted files in this subtree, including zero allocation.
    pub fn files(&self) -> u32 {
        self.files
    }
    /// Number of names counted in this subtree for files with multiple links.
    pub fn hard_links(&self) -> u32 {
        self.hard_links
    }
    pub fn direct(&self) -> u128 {
        self.direct
    }
    pub fn children(&self) -> &[usize] {
        &self.children
    }
    /// Index of the parent and the selected row to restore on return.
    pub fn parent(&self) -> Option<(usize, usize)> {
        self.parent
    }
}

pub struct Snapshot(Vec<Folder>, Schedule);

/// Only a full report carries navigable folders. An incomplete scan
/// releases all descendant names and exposes just the three root readings.
pub enum Outcome {
    Full(Snapshot),
    Summary([Reading; 3]),
}
impl Snapshot {
    /// Only three scheduling flags survive the UI reset, never measurements.
    pub fn refresh_schedule(&self) -> Schedule {
        self.1
    }

    /// The completed tree already contains the denominator. Exclude files
    /// directly in the parent and include children on every screen page.
    pub fn child_bar(&self, parent: usize, slot: usize, width: u32) -> Option<crate::Bar> {
        let folder = self.0.get(parent)?;
        let child = self.0.get(*folder.children.get(slot)?)?;
        let total = folder.total.checked_sub(folder.direct)?;
        Some(crate::Bar {
            pixels: crate::pixels(child.total, total, width),
            approximate: false,
        })
    }

    pub fn folders(&self) -> &[Folder] {
        &self.0
    }
}

/// Index 0 is a virtual grouping of the three allowed roots. The remaining
/// nodes are appended after their parents, even when scans are interleaved.
pub struct Builder(Vec<Folder>);
impl Builder {
    pub fn lab() -> Self {
        let mut folders = vec![Folder::new("FolderMeterLab".into(), None, 0)];
        for (i, name) in NAMES.into_iter().enumerate() {
            folders[0].children.push(i + 1);
            folders.push(Folder::new(name.into(), Some((0, i)), 1));
        }
        Self(folders)
    }

    pub fn enter(&mut self, parent: usize, units: &[u16]) -> Check<usize> {
        if self.0.len() > MAX_FOLDERS {
            return Err("snapshot folder limit");
        }
        if parent == 0 || units.is_empty() || units.len() > 255 {
            return Err("invalid snapshot entry");
        }
        let name = String::from_utf16(units).map_err(|_| "invalid folder name")?;
        if name.chars().any(|c|c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')) {
            return Err("unsupported display characters");
        }
        let index = self.0.len();
        let node = self.0.get_mut(parent).ok_or("snapshot parent")?;
        // Every parent precedes its child and MAX_FOLDERS bounds the depth.
        let depth = node.depth + 1;
        let row = node.children.len();
        node.children.push(index);
        self.0.push(Folder::new(name, Some((parent, row)), depth));
        Ok(index)
    }

    pub fn add_file(&mut self, folder: usize, bytes: u64) -> Check<()> {
        if folder == 0 {
            return Err("outside report roots");
        }
        let node = self.0.get_mut(folder).ok_or("snapshot folder")?;
        let files = node.files.checked_add(1).ok_or("snapshot overflow")?;
        node.direct = node
            .direct
            .checked_add(bytes.into())
            .ok_or("snapshot overflow")?;
        node.files = files;
        Ok(())
    }

    pub fn add_hard_link(&mut self, folder: usize, bytes: u64) -> Check<()> {
        self.add_file(folder, bytes)?;
        // A successful add_file checked the index and incremented files.
        // Each counted name is one of those files.
        self.0[folder].hard_links += 1;
        Ok(())
    }

    /// One reverse pass, without recursion or a second disk read. Cross-check
    /// the independent branch sums before exposing any row to the UI.
    pub fn finish(self, rows: [Reading; 3]) -> Check<Snapshot> {
        match self.finish_report(rows)? {
            Outcome::Full(tree) => Ok(tree),
            Outcome::Summary(_) => Err("incomplete snapshot"),
        }
    }

    pub fn finish_report(mut self, rows: [Reading; 3]) -> Check<Outcome> {
        for id in (1..self.0.len()).rev() {
            let node = &mut self.0[id];
            node.total = node
                .total
                .checked_add(node.direct)
                .ok_or("snapshot overflow")?;
            let total = node.total;
            let files = node.files;
            let hard_links = node.hard_links;
            let (parent, _) = node.parent.ok_or("snapshot parent")?;
            self.0[parent].files = self.0[parent]
                .files
                .checked_add(files)
                .ok_or("snapshot overflow")?;
            self.0[parent].hard_links = self.0[parent]
                .hard_links
                .checked_add(hard_links)
                .ok_or("snapshot overflow")?;
            self.0[parent].total = self.0[parent]
                .total
                .checked_add(total)
                .ok_or("snapshot overflow")?;
        }
        let mut complete = true;
        for (i, r) in rows.iter().enumerate() {
            let sum = self.0[i + 1].total;
            if r.denied > r.skipped
                || r.skipped > r.visited
                || r.hard_links > r.visited - r.skipped
                || r.hard_links != self.0[i + 1].hard_links
            {
                return Err("invalid file counts");
            }
            match r.size {
                Size::Complete(n) if n == sum && r.skipped == 0 => {}
                Size::Partial(n) if n == sum && r.skipped > 0 => complete = false,
                Size::Denied if r.visited == 0 && sum == 0 => complete = false,
                Size::Limited => complete = false,
                _ => return Err("inconsistent snapshot"),
            }
        }
        Ok(if complete {
            Outcome::Full(Snapshot(self.0, Schedule::after_complete(rows)))
        } else {
            Outcome::Summary(rows)
        })
    }
}
