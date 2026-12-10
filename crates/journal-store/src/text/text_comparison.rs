//! Line-by-line comparison of two versions of a note, for settling a clash.

/// How a row of a comparison differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    /// The line is in both versions.
    Same,
    /// The line is only in ours (the left).
    Removed,
    /// The line is only in theirs (the right).
    Added,
}

/// One row of a side-by-side comparison.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Row {
    /// Our line, if the row has one.
    pub left: Option<String>,
    /// Their line, if the row has one.
    pub right: Option<String>,
    /// How the row differs.
    pub change: Change,
    /// The row's position, stable for a given pair of texts.
    pub id: usize,
}

/// A run of lines that are the same, or a run where the versions differ.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    /// Lines both versions share.
    Same(Vec<String>),
    /// Lines only one version has, side by side.
    Differs {
        /// Our lines.
        ours: Vec<String>,
        /// Their lines.
        theirs: Vec<String>,
    },
}

/// Which side(s) of a differing block to keep in a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Keeping {
    /// Keep our lines.
    pub ours: bool,
    /// Keep their lines.
    pub theirs: bool,
}

/// The rows of a longest-common-subsequence comparison of `left` and `right`.
/// Line endings are ignored, as is a final line break.
pub fn rows(left: &str, right: &str) -> Vec<Row> {
    let ours = lines(left);
    let theirs = lines(right);
    let table = common_lengths(&ours, &theirs);
    let mut rows = Vec::new();
    let mut push = |left: Option<&String>, right: Option<&String>, change| {
        let id = rows.len();
        rows.push(Row { left: left.cloned(), right: right.cloned(), change, id });
    };
    let (mut i, mut j) = (0, 0);
    while i < ours.len() && j < theirs.len() {
        if ours[i] == theirs[j] {
            push(Some(&ours[i]), Some(&theirs[j]), Change::Same);
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            push(Some(&ours[i]), None, Change::Removed);
            i += 1;
        } else {
            push(None, Some(&theirs[j]), Change::Added);
            j += 1;
        }
    }
    for line in &ours[i..] {
        push(Some(line), None, Change::Removed);
    }
    for line in &theirs[j..] {
        push(None, Some(line), Change::Added);
    }
    rows
}

/// The comparison as alternating runs of shared and differing lines.
pub fn blocks(left: &str, right: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let (mut same, mut ours, mut theirs) = (Vec::new(), Vec::new(), Vec::new());
    fn flush_same(blocks: &mut Vec<Block>, same: &mut Vec<String>) {
        if !same.is_empty() {
            blocks.push(Block::Same(std::mem::take(same)));
        }
    }
    fn flush_differs(blocks: &mut Vec<Block>, ours: &mut Vec<String>, theirs: &mut Vec<String>) {
        if !ours.is_empty() || !theirs.is_empty() {
            blocks.push(Block::Differs { ours: std::mem::take(ours), theirs: std::mem::take(theirs) });
        }
    }
    for row in rows(left, right) {
        match row.change {
            Change::Same => {
                flush_differs(&mut blocks, &mut ours, &mut theirs);
                same.push(row.left.unwrap_or_default());
            }
            Change::Removed => {
                flush_same(&mut blocks, &mut same);
                ours.push(row.left.unwrap_or_default());
            }
            Change::Added => {
                flush_same(&mut blocks, &mut same);
                theirs.push(row.right.unwrap_or_default());
            }
        }
    }
    flush_same(&mut blocks, &mut same);
    flush_differs(&mut blocks, &mut ours, &mut theirs);
    blocks
}

/// The text made by keeping, for each differing block, the side(s)
/// `keeping` names for its index. Ends with a line break unless empty.
pub fn merged(blocks: &[Block], keeping: impl Fn(usize) -> Keeping) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        match block {
            Block::Same(shared) => lines.extend(shared.iter().map(String::as_str)),
            Block::Differs { ours, theirs } => {
                let keep = keeping(index);
                if keep.ours {
                    lines.extend(ours.iter().map(String::as_str));
                }
                if keep.theirs {
                    lines.extend(theirs.iter().map(String::as_str));
                }
            }
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

/// How many rows differ between the two texts.
pub fn differing_lines(left: &str, right: &str) -> usize {
    rows(left, right).iter().filter(|r| r.change != Change::Same).count()
}

/// Whether the texts are the same once line endings are ignored.
pub fn are_the_same(left: &str, right: &str) -> bool {
    lines(left) == lines(right)
}

/// Both versions one after the other, divided by `separator` (a thematic
/// break by default); just the other one if either is empty.
pub fn both_versions(ours: &str, theirs: &str, separator: &str) -> String {
    let (left, right) = (ours.trim(), theirs.trim());
    if left.is_empty() {
        return theirs.to_owned();
    }
    if right.is_empty() {
        return ours.to_owned();
    }
    format!("{left}\n\n{separator}\n\n{right}\n")
}

/// The lines of `text`, any line ending, without a trailing empty line.
pub(crate) fn lines(text: &str) -> Vec<String> {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = unified.split('\n').map(str::to_owned).collect();
    if out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// The LCS length table: `table[i][j]` is the common length of `ours[i..]`
/// and `theirs[j..]`.
fn common_lengths(ours: &[String], theirs: &[String]) -> Vec<Vec<usize>> {
    let mut table = vec![vec![0; theirs.len() + 1]; ours.len() + 1];
    for i in (0..ours.len()).rev() {
        for j in (0..theirs.len()).rev() {
            table[i][j] = if ours[i] == theirs[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_and_merges() {
        let found = blocks("a\nb\nc\n", "a\nx\nc\n");
        assert_eq!(found.len(), 3);
        let keep_both = merged(&found, |_| Keeping { ours: true, theirs: true });
        assert_eq!(keep_both, "a\nb\nx\nc\n");
        assert_eq!(differing_lines("a\nb", "a\nx"), 2);
        assert!(are_the_same("a\r\nb\r\n", "a\nb"));
    }
}
