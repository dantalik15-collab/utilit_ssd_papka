//! Strict one-shot checks for a small, ungrouped lab view. These checks do
//! not establish freshness after return or grant permission to draw.
use std::time::Duration;

pub const NAMES: [&str; 3] = ["FM-Codex", "FM-Dis", "FM-DXF"];
pub const MAX_AGE: Duration = Duration::from_millis(500);
pub type Check<T> = Result<T, &'static str>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl Bounds {
    pub(crate) fn contains(self, r: Self) -> bool {
        r.left < r.right
            && r.top < r.bottom
            && self.left <= r.left
            && r.right <= self.right
            && self.top <= r.top
            && r.bottom <= self.bottom
    }
    pub(crate) fn outside(self, r: Self) -> bool {
        self.right <= r.left || r.right <= self.left || self.bottom <= r.top || r.bottom <= self.top
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub level: crate::lab::LabLevel,
    pub view: isize,
    pub bounds: Bounds,
    pub columns: usize,
    pub size_column: usize,
    /// Physical screen positions of PIDLs, in NAMES order.
    pub origins: [(i32, i32); 3],
}
/// Opaque UIA values are comparable only during one observation. They can
/// be reused by the provider and are never interpreted as filesystem IDs.
pub const MAX_RUNTIME_WORDS: usize = 32;
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RuntimeId {
    len: u8,
    words: [i32; MAX_RUNTIME_WORDS],
}
impl RuntimeId {
    pub fn new(input: &[i32]) -> Check<Self> {
        if !(1..=MAX_RUNTIME_WORDS).contains(&input.len()) {
            return Err("unsupported RuntimeId length");
        }
        let mut words = [0; MAX_RUNTIME_WORDS];
        words[..input.len()].copy_from_slice(input);
        Ok(Self {
            len: input.len() as u8,
            words,
        })
    }
}
impl std::fmt::Debug for RuntimeId {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("RuntimeId(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub id: RuntimeId,
    pub rect: Bounds,
    pub size_label: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SizeCell {
    pub id: RuntimeId,
    pub rect: Bounds,
    pub empty: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: RuntimeId,
    pub name: String,
    pub rect: Bounds,
    /// Only UIA children with AutomationId System.Size belong here.
    pub sizes: Vec<SizeCell>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub headers: Vec<Header>,
    pub rows: Vec<Row>,
}

impl Layout {
    /// Carry full row heights in the same fixed folder order as the cells.
    /// UIA may return rows in a different order than their screen positions.
    pub fn row_spans(&self) -> Check<[(i32, i32); 3]> {
        if self.rows.len() != NAMES.len() {
            return Err("unexpected row count");
        }
        let mut spans = [(0, 0); 3];
        for (span, name) in spans.iter_mut().zip(NAMES) {
            let r = self
                .rows
                .iter()
                .find(|r| r.name == name)
                .ok_or("lab row missing")?
                .rect;
            *span = (r.top, r.bottom);
        }
        Ok(spans)
    }
}

pub fn bind(shell: &Shell, layout: &Layout) -> Check<[Bounds; 3]> {
    if shell.view == 0
        || !(2..=32).contains(&shell.columns)
        || layout.headers.len() != shell.columns
        || shell.size_column >= shell.columns
        || layout.rows.len() != NAMES.len()
    {
        return Err("unexpected view membership");
    }
    // Check uniqueness across roles as well as within each collection.
    // The checks above bound this to 32 headers, three rows and three cells.
    let mut ids = [&layout.headers[0].id; 32 + 2 * NAMES.len()];
    let elements = layout
        .headers
        .iter()
        .map(|h| &h.id)
        .chain(layout.rows.iter().map(|row| &row.id))
        .chain(
            layout
                .rows
                .iter()
                .filter_map(|row| row.sizes.first().map(|cell| &cell.id)),
        );
    for (i, id) in elements.enumerate() {
        if ids[..i].contains(&id) {
            return Err("ambiguous RuntimeId");
        }
        ids[i] = id;
    }
    // Column count is already checked. Avoid allocating on every recheck.
    let mut storage = [&layout.headers[0]; 32];
    let headers = &mut storage[..shell.columns];
    for (out, header) in headers.iter_mut().zip(&layout.headers) {
        *out = header;
    }
    headers.sort_unstable_by_key(|h| h.rect.left);
    let col = headers[shell.size_column].rect;
    for (i, h) in headers.iter().enumerate() {
        if !shell.bounds.contains(h.rect)
            || h.size_label != (i == shell.size_column)
            || col.top != h.rect.top
            || col.bottom != h.rect.bottom
            || (i > 0 && headers[i - 1].rect.right > h.rect.left)
        {
            return Err("ambiguous System.Size column");
        }
    }
    let mut cells = [Bounds::default(); 3];
    for (i, name) in NAMES.iter().enumerate() {
        let row = layout
            .rows
            .iter()
            .find(|r| r.name == *name)
            .ok_or("lab row missing")?;
        let r = row.rect;
        let (x, y) = shell.origins[i];
        if !shell.bounds.contains(r)
            || r.top < col.bottom
            || r.left > col.left
            || r.right < col.right
            || !(r.top..r.bottom).contains(&y)
            || !(r.left..r.right).contains(&x)
            || layout
                .rows
                .iter()
                .any(|other| other.name != row.name && !r.outside(other.rect))
        {
            return Err("Shell position does not identify a unique visible row");
        }
        let [
            SizeCell {
                rect: cell,
                empty: true,
                ..
            },
        ] = row.sizes.as_slice()
        else {
            return Err("missing, duplicate or occupied System.Size cell");
        };
        if !r.contains(*cell) || cell.left < col.left || cell.right > col.right {
            return Err("cell outside size column");
        }
        cells[i] = *cell;
    }
    Ok(cells)
}

pub fn confirm(
    first: &Shell,
    last: &Shell,
    a: &Layout,
    b: &Layout,
    elapsed: Duration,
) -> Check<[Bounds; 3]> {
    if elapsed >= MAX_AGE {
        return Err("geometry expired");
    }
    if first != last || a != b {
        return Err("unstable view");
    }
    bind(first, a)
}

/// Keep the first confirmed Shell and UIA descriptions for one short trial.
/// Cell rectangles alone cannot detect a moved header or a changed row.
/// This confirms geometry only, never NTFS identity or a right to scan.
#[derive(Default)]
pub struct Trial {
    original: Option<(Shell, Layout)>,
    revoked: bool,
}
impl Trial {
    pub fn accept(
        &mut self,
        first: Shell,
        last: &Shell,
        a: Layout,
        b: &Layout,
        elapsed: Duration,
    ) -> Check<[Bounds; 3]> {
        if self.revoked {
            return Err("view revoked");
        }
        // Every early return permanently ends the trial, including A -> B -> A.
        self.revoked = true;
        let cells = confirm(&first, last, &a, b, elapsed)?;
        if let Some((shell, layout)) = &self.original {
            if *shell != first || *layout != a {
                return Err("layout changed between confirmations");
            }
        } else {
            self.original = Some((first, a));
        }
        self.revoked = false;
        Ok(cells)
    }
}
