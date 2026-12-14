//! The commit patch view: the tab a click on a COMMITS row opens.
//!
//! It reads the way the hunk peek reads — the same two line-number columns,
//! the same `+`/`-` signs, the same diff bands and brighter in-line marks —
//! but for a whole commit at once. Every touched file gets a name line with
//! its `+N −M` counts and a rule under it; the rules are what separate the
//! files. The commit's own block (hash, author, date, message) sits on top
//! and scrolls away with the rest. While scrolling a long commit the current
//! file's name line stays pinned on the view's top row — VS Code's sticky
//! scroll — and re-pins to the other name the moment a file boundary is
//! crossed, in either direction.
//!
//! The view is built once from `git show --stat --patch` output whose file
//! sections were already decoded in each file's own encoding (see
//! `decoded_patch` in the Source Control app code); nothing here touches git
//! or bytes. The diffstat git prints between the message and the patch is
//! dropped — the name lines carry their own counts.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::widgets::editor::diff_tints;
use crate::widgets::hunk_peek::{HunkLine, PeekLine, paint_row};

/// The narrowest a number column may be, so a one-digit file's rows do not
/// shift their signs about the gutter — the same floor the hunk peek keeps.
const MIN_NUMBER_WIDTH: u16 = 2;

/// What happened to a file in the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Deleted,
    Renamed,
    Modified,
    /// Only the mode moved; there is no hunk to show.
    ModeOnly,
    /// The contents are binary; there is no hunk to show.
    Binary,
}

/// One file's change: the name line above its rule, and the hunks below it.
#[derive(Clone, Debug)]
pub struct PatchFile {
    /// The display name: the new path, the old one for a deletion, and
    /// `old → new` for a rename.
    pub path: String,
    pub kind: ChangeKind,
    pub added: usize,
    pub removed: usize,
    /// The hunks' rows with both sides' line numbers resolved — the same
    /// [`PeekLine`] the hunk peek paints, bands and in-line marks included.
    pub body: Vec<PeekLine>,
    /// Rows that stand in for hunks where a file has none: binary contents,
    /// a mode-only change.
    pub notes: Vec<String>,
}

/// One line of the rendered view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchRow {
    /// A line of the commit's own block; index into
    /// [`CommitPatchView::header`].
    Header(usize),
    /// An empty spacer.
    Blank,
    /// A file's name line, with its `+N −M` counts; index into
    /// [`CommitPatchView::files`].
    FileName(usize),
    /// The rule under a file's name — which is also the divider between two
    /// files.
    Rule,
    /// A body row: file #, line # within it.
    Body(usize, usize),
    /// A note row: file #, note # within it.
    Note(usize, usize),
}

/// The whole rendered patch: the commit block, then per file its name, its
/// rule, its hunks.
#[derive(Clone, Debug)]
pub struct CommitPatchView {
    /// The short hash the tab is named for.
    pub short: String,
    /// The commit block: the `commit` line, `Author:` / `Date:` /
    /// `Merge:`, and the message, dedented from git's four-space indent.
    pub header: Vec<String>,
    pub files: Vec<PatchFile>,
    /// Everything the body shows, in screen order.
    pub rows: Vec<PatchRow>,
    /// Rows scrolled off the top.
    pub scroll: usize,
    /// Where the view last painted; scrolling clamps against it.
    pub last_area: Rect,
}

impl CommitPatchView {
    /// Parse one commit's `git show --stat --patch` output: the block up to
    /// the `---` separator, then the patch sections, each already decoded in
    /// its file's encoding.
    pub fn parse(short: &str, text: &str) -> Self {
        let lines: Vec<&str> = text.lines().collect();
        let sections: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with("diff --git ") || l.starts_with("diff --cc "))
            .map(|(i, _)| i)
            .collect();
        let head_end = sections.first().copied().unwrap_or(lines.len());
        let mut header: Vec<String> = Vec::new();
        for l in &lines[..head_end] {
            // The separator before the diffstat ends the block git printed
            // about the commit itself; the message sits four spaces in.
            if *l == "---" {
                break;
            }
            header.push(l.strip_prefix("    ").unwrap_or(l).to_string());
        }
        while header.last().is_some_and(|l| l.trim().is_empty()) {
            header.pop();
        }
        let files: Vec<PatchFile> = sections
            .iter()
            .enumerate()
            .map(|(k, &start)| {
                let end = sections.get(k + 1).copied().unwrap_or(lines.len());
                parse_file(&lines[start..end])
            })
            .collect();
        // The flat row list is built once: rendering, scrolling and the
        // tests all read the same order.
        let mut rows = Vec::new();
        for h in 0..header.len() {
            rows.push(PatchRow::Header(h));
        }
        if !header.is_empty() {
            rows.push(PatchRow::Blank);
        }
        for (fi, f) in files.iter().enumerate() {
            rows.push(PatchRow::FileName(fi));
            rows.push(PatchRow::Rule);
            for li in 0..f.body.len() {
                rows.push(PatchRow::Body(fi, li));
            }
            for ni in 0..f.notes.len() {
                rows.push(PatchRow::Note(fi, ni));
            }
            rows.push(PatchRow::Blank);
        }
        Self {
            short: short.to_string(),
            header,
            files,
            rows,
            scroll: 0,
            last_area: Rect::default(),
        }
    }

    /// Cells one number column takes: enough digits for the tallest line the
    /// patch shows, and never fewer than [`MIN_NUMBER_WIDTH`].
    pub fn number_width(&self) -> u16 {
        let tallest = self
            .files
            .iter()
            .flat_map(|f| f.body.iter())
            .filter_map(|l| l.old.max(l.new))
            .map(|n| n + 1)
            .max()
            .unwrap_or(0);
        (tallest.to_string().len() as u16).max(MIN_NUMBER_WIDTH)
    }

    /// The file whose name line the top row of the view should pin: the last
    /// `PatchRow::FileName` at or above the first visible row. None while
    /// the head of the view still sits in the commit block. It reads the
    /// same in both directions: crossing a file's boundary scrolling down
    /// or back up re-pins the other name at once.
    pub fn sticky_row(&self) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let top = self.scroll.min(self.rows.len() - 1);
        self.rows[..=top]
            .iter()
            .rposition(|r| matches!(r, PatchRow::FileName(_)))
    }

    /// Rows the `area` shows at once.
    fn body_rows(area: Rect) -> usize {
        usize::from(area.height)
    }

    /// The largest valid `scroll` for the last painted area.
    pub fn max_scroll(&self, area: Rect) -> usize {
        self.rows.len().saturating_sub(Self::body_rows(area))
    }

    /// Move the top row by `delta`, clamped to the patch.
    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll(self.last_area) as isize;
        self.scroll = (self.scroll as isize + delta).clamp(0, max) as usize;
    }

    /// Put the top row at `target` (clamped); `usize::MAX` means the end.
    pub fn scroll_to(&mut self, target: usize) {
        let max = self.max_scroll(self.last_area);
        self.scroll = target.min(max);
    }
}

/// Parse one `diff --git` section: the extended header lines, then the hunks
/// with both sides' line numbers resolved from their `@@` headers.
fn parse_file(section: &[&str]) -> PatchFile {
    let (mut old, mut new) = split_paths(section[0]);
    let mut kind = ChangeKind::Modified;
    let mut old_mode = None;
    let mut new_mode = None;
    let mut body: Vec<PeekLine> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut i = 1;
    // The extended header: mode, rename and binary lines, and the `---`/
    // `+++` pair that names the sides for good. It ends at the first hunk.
    while i < section.len() && !section[i].starts_with("@@") {
        let l = section[i];
        if l.starts_with("new file mode") {
            kind = ChangeKind::Added;
        } else if l.starts_with("deleted file mode") {
            kind = ChangeKind::Deleted;
        } else if let Some(m) = l.strip_prefix("old mode ") {
            old_mode = Some(m.to_string());
        } else if let Some(m) = l.strip_prefix("new mode ") {
            new_mode = Some(m.to_string());
        } else if let Some(p) = l.strip_prefix("rename from ") {
            old = path_side(p);
        } else if let Some(p) = l.strip_prefix("rename to ") {
            new = path_side(p);
            kind = ChangeKind::Renamed;
        } else if l.starts_with("Binary files ") || l == "GIT binary patch" {
            kind = ChangeKind::Binary;
            // What follows is base85 garbage or nothing; there are no hunks
            // to read, so the section ends here.
            break;
        } else if let Some(p) = l.strip_prefix("--- ")
            && p.trim_end() != "/dev/null"
        {
            old = path_side(p);
        } else if let Some(p) = l.strip_prefix("+++ ")
            && p.trim_end() != "/dev/null"
        {
            new = path_side(p);
        }
        i += 1;
    }
    if kind == ChangeKind::Binary {
        notes.push(String::from("binary contents \u{2014} not shown"));
    } else {
        while i < section.len() {
            if !section[i].starts_with("@@") {
                i += 1;
                continue;
            }
            let Some((old_start, old_count, new_start, new_count)) = parse_hunk_header(section[i])
            else {
                i += 1;
                continue;
            };
            i += 1;
            // `@@` starts are 1-based; a zero count names the line the hunk
            // would sit after, which is that line's 0-based index as-is.
            let mut old_ln = if old_count == 0 {
                old_start
            } else {
                old_start - 1
            };
            let mut new_ln = if new_count == 0 {
                new_start
            } else {
                new_start - 1
            };
            let (mut old_left, mut new_left) = (old_count, new_count);
            let hunk_from = body.len();
            while i < section.len() && (old_left > 0 || new_left > 0) {
                let l = section[i];
                // `\ No newline at end of file` marks the row above it,
                // which is already painted; it is not one of the hunk's
                // lines.
                if l.starts_with('\\') {
                    i += 1;
                    continue;
                }
                let text = l.get(1..).unwrap_or("");
                let taken = match l.chars().next() {
                    Some(' ') if old_left > 0 && new_left > 0 => {
                        body.push(PeekLine::context(text, old_ln, new_ln));
                        old_ln += 1;
                        new_ln += 1;
                        old_left -= 1;
                        new_left -= 1;
                        true
                    }
                    Some('-') if old_left > 0 => {
                        body.push(PeekLine::removed(text, None, old_ln));
                        old_ln += 1;
                        old_left -= 1;
                        removed += 1;
                        true
                    }
                    Some('+') if new_left > 0 => {
                        body.push(PeekLine::added(text, None, new_ln));
                        new_ln += 1;
                        new_left -= 1;
                        added += 1;
                        true
                    }
                    _ => false,
                };
                if !taken {
                    break;
                }
                i += 1;
            }
            // A removed line standing right above its replacement: mark the
            // characters that differ on both rows, the brighter fill the
            // peek and the diff tab use for a one-word edit.
            for j in hunk_from..body.len().saturating_sub(1) {
                if body[j].kind == HunkLine::Removed
                    && body[j + 1].kind == HunkLine::Added
                    && let Some((lr, rr)) =
                        crate::diff::changed_char_ranges(&body[j].text, &body[j + 1].text)
                {
                    body[j].change = Some(lr);
                    body[j + 1].change = Some(rr);
                }
            }
        }
    }
    if body.is_empty() && kind == ChangeKind::Modified {
        match (old_mode.as_deref(), new_mode.as_deref()) {
            (Some(o), Some(n)) if o != n => {
                kind = ChangeKind::ModeOnly;
                notes.push(format!("mode {o} \u{2192} {n}"));
            }
            _ => notes.push(String::from("(no textual changes)")),
        }
    }
    let path = match kind {
        ChangeKind::Deleted => old,
        ChangeKind::Renamed => format!("{old} \u{2192} {new}"),
        _ if !new.is_empty() => new,
        _ => old,
    };
    PatchFile {
        path,
        kind,
        added,
        removed,
        body,
        notes,
    }
}

/// The two names a `diff --git a/<old> b/<new>` header carries, read the way
/// git writes it: the split runs from the right, so a name that itself
/// contains ` b/` still lands whole on its side. Quoted names (`"a/we ird"`)
/// are unquoted first — the side prefix sits inside the quotes.
fn split_paths(header_line: &str) -> (String, String) {
    let Some(rest) = header_line.strip_prefix("diff --git ") else {
        // A combined (`diff --cc`) header names one file.
        let r = header_line
            .strip_prefix("diff --cc ")
            .unwrap_or(header_line)
            .trim_end();
        let p = unquote_path(r);
        return (p.clone(), p);
    };
    if rest.starts_with('"') {
        // `"a/<old>" "b/<new>"`: the two quoted names meet at `" "`.
        let inner = rest.trim_end().strip_suffix('"').unwrap_or(rest.trim_end());
        if let Some((o, n)) = inner.split_once("\" \"") {
            return (
                strip_side(crate::git::unquote_porcelain_path(&format!("\"{o}\"")), 'a'),
                strip_side(crate::git::unquote_porcelain_path(&format!("\"{n}\"")), 'b'),
            );
        }
    }
    match rest.rsplit_once(" b/") {
        Some((o, n)) => (
            strip_side(unquote_path(o.trim_end()), 'a'),
            strip_side(unquote_path(n.trim_end()), 'b'),
        ),
        None => {
            let p = unquote_path(rest.trim_end());
            (p.clone(), p)
        }
    }
}

/// Drop the `a/` or `b/` side prefix off a name git has unquoted.
fn strip_side(unquoted: String, side: char) -> String {
    let prefix = format!("{side}/");
    unquoted
        .strip_prefix(&prefix)
        .unwrap_or(&unquoted)
        .to_string()
}

/// The name a `--- a/<path>` / `+++ b/<path>` header carries, either side
/// prefix accepted (`/dev/null` is the caller's to refuse).
fn path_side(p: &str) -> String {
    let u = unquote_path(p.trim_end());
    for side in ["a/", "b/"] {
        if let Some(s) = u.strip_prefix(side) {
            return s.to_string();
        }
    }
    u
}

/// git quotes a path holding anything it considers unusual, the name
/// escaped as octal bytes — the same porcelain quoting `patch_path` reads.
fn unquote_path(p: &str) -> String {
    if p.starts_with('"') {
        crate::git::unquote_porcelain_path(p)
    } else {
        p.to_string()
    }
}

/// The four numbers of an `@@ -A[,B] +C[,D] @@` header (a bare side means a
/// count of one); anything after the second `@@` is a section heading, read
/// and dropped.
fn parse_hunk_header(l: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = l.strip_prefix("@@ -")?;
    let (old_side, rest) = rest.split_once(" +")?;
    let (new_side, _) = rest.split_once(" @@")?;
    let side = |s: &str| -> Option<(usize, usize)> {
        match s.split_once(',') {
            Some((a, c)) => Some((a.parse().ok()?, c.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = side(old_side)?;
    let (new_start, new_count) = side(new_side)?;
    Some((old_start, old_count, new_start, new_count))
}

/// The block git prints about the commit itself, as opposed to its message.
fn is_commit_meta(line: &str) -> bool {
    line.starts_with("commit")
        || line.starts_with("Author:")
        || line.starts_with("Date:")
        || line.starts_with("Merge:")
}

/// `s` clipped to `w` display cells, marking the cut with an ellipsis —
/// the hunk peek's clipping, so a long path cuts the same way a long row
/// does.
fn clip_cells(s: &str, w: usize) -> String {
    if UnicodeWidthStr::width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('\u{2026}');
    out
}

/// Paint the patch into `area`: one row per [`PatchRow`], scrolled by
/// [`CommitPatchView::scroll`]. Body rows go through the hunk peek's
/// `paint_row`, so the numbers, signs and bands are the peek's own.
pub fn render(
    view: &mut CommitPatchView,
    area: Rect,
    buf: &mut Buffer,
    bg: Color,
    theme: crate::theme::Theme,
) {
    view.last_area = area;
    let base = Style::default().bg(bg);
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_style(base);
            buf[(x, y)].set_symbol(" ");
        }
    }
    if area.height == 0 || area.width < 20 {
        return;
    }
    let tints = diff_tints(theme);
    let numw = view.number_width();
    let ink = Style::default().fg(theme.ui(Color::Gray)).bg(bg);
    let dim = Style::default().fg(Color::DarkGray).bg(bg);
    let w = usize::from(area.width);
    let mut y = area.y;
    let mut i = view.scroll;
    while i < view.rows.len() && y < area.y + area.height {
        match view.rows[i] {
            PatchRow::Header(h) => {
                let line = view.header.get(h).map(String::as_str).unwrap_or("");
                let style = if h == 0 {
                    Style::default()
                        .fg(Color::White)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD)
                } else if is_commit_meta(line) {
                    dim
                } else {
                    ink
                };
                buf.set_stringn(area.x, y, line, w, style);
            }
            PatchRow::Blank => {}
            PatchRow::FileName(fi) => {
                paint_name(view, fi, area, y, buf, bg, theme);
            }
            PatchRow::Rule => {
                let rule = "\u{2500}".repeat(w);
                buf.set_stringn(area.x, y, &rule, w, dim);
            }
            PatchRow::Body(fi, li) => {
                if let Some(line) = view.files.get(fi).and_then(|f| f.body.get(li)) {
                    paint_row(buf, area, y, line, ink, &tints, numw, 0);
                }
            }
            PatchRow::Note(fi, ni) => {
                if let Some(text) = view.files.get(fi).and_then(|f| f.notes.get(ni)) {
                    buf.set_stringn(area.x + 1, y, text, w.saturating_sub(1), dim);
                }
            }
        }
        y += 1;
        i += 1;
    }
    // The sticky name: the pinned line sits on the view's top row and the
    // text scrolls under it, VS Code's sticky scroll. When the real name
    // line reaches the top row the two are one line, painted once; crossing
    // a file's boundary in either direction re-pins the other name.
    if let Some(i) = view.sticky_row()
        && let PatchRow::FileName(fi) = view.rows[i]
    {
        // The pinned line takes the whole top row: whatever body row had
        // painted there (and its band) is cleared first, so no tail of it
        // shows out past the name and its counts.
        for x in area.x..area.x + area.width {
            buf[(x, area.y)].set_style(base).set_symbol(" ");
        }
        paint_name(view, fi, area, area.y, buf, bg, theme);
    }
}

/// Paint a file's name line — the bold path and its `+N −M` counts — at
/// `y`. The body draws it in flow and the sticky overlay paints it again
/// on the top row, so the pinned line and the real one are one paint.
fn paint_name(
    view: &CommitPatchView,
    fi: usize,
    area: Rect,
    y: u16,
    buf: &mut Buffer,
    bg: Color,
    theme: crate::theme::Theme,
) {
    let Some(f) = view.files.get(fi) else {
        return;
    };
    let w = usize::from(area.width);
    let ink = Style::default().fg(theme.ui(Color::Gray)).bg(bg);
    let plus = format!("+{}", f.added);
    let minus = format!("\u{2212}{}", f.removed);
    let counts_w =
        UnicodeWidthStr::width(plus.as_str()) + UnicodeWidthStr::width(minus.as_str()) + 2;
    let room = w.saturating_sub(counts_w).max(4);
    let name = clip_cells(&f.path, room);
    buf.set_stringn(
        area.x,
        y,
        &name,
        room,
        Style::default()
            .fg(theme.ui(Color::White))
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    );
    let mut x = area
        .x
        .saturating_add(UnicodeWidthStr::width(name.as_str()) as u16);
    buf.set_stringn(x, y, " ", 1, ink);
    x = x.saturating_add(1);
    buf.set_stringn(
        x,
        y,
        &plus,
        w.saturating_sub(usize::from(x.saturating_sub(area.x))),
        Style::default().fg(Color::Rgb(0x5d, 0xbb, 0x85)).bg(bg),
    );
    x = x.saturating_add(UnicodeWidthStr::width(plus.as_str()) as u16 + 1);
    buf.set_stringn(
        x,
        y,
        &minus,
        w.saturating_sub(usize::from(x.saturating_sub(area.x))),
        Style::default().fg(Color::Rgb(0xf1, 0x4c, 0x4c)).bg(bg),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_FILE_SHOW: &str = concat!(
        "commit 5da4a0c5442403869b2b6fa8860b3f43dc88f1a5\n",
        "Author: a <a@b>\n",
        "Date:   Sun Dec 13 10:13:19 2026 +0300\n",
        "\n",
        "    edit\n",
        "\n",
        "    more body\n",
        "---\n",
        " f | 2 +-\n",
        " g | 1 +\n",
        " 2 files changed, 2 insertions(+), 1 deletion(-)\n",
        "\n",
        "diff --git a/f b/f\n",
        "index 1234567..89abcde 100644\n",
        "--- a/f\n",
        "+++ b/f\n",
        "@@ -1,3 +1,3 @@\n",
        " keep\n",
        "-old line\n",
        "+old line fixed\n",
        " tail\n",
        "diff --git a/g b/g\n",
        "new file mode 100644\n",
        "index 0000000..b680253\n",
        "--- /dev/null\n",
        "+++ b/g\n",
        "@@ -0,0 +1 @@\n",
        "+z\n",
    );

    #[test]
    fn the_header_block_keeps_the_message_and_drops_the_diffstat() {
        let view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        assert_eq!(view.short, "5da4a0c");
        assert_eq!(
            view.header[0],
            "commit 5da4a0c5442403869b2b6fa8860b3f43dc88f1a5"
        );
        assert!(
            view.header.iter().any(|l| l == "edit"),
            "the message is dedented: {:?}",
            view.header
        );
        assert!(
            !view
                .header
                .iter()
                .any(|l| l.contains("files changed") || l == "---"),
            "the diffstat and its separator are dropped: {:?}",
            view.header
        );
    }

    #[test]
    fn each_file_is_named_over_a_rule_then_its_hunks() {
        let view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        assert_eq!(view.files.len(), 2);
        assert_eq!(view.files[0].path, "f");
        assert_eq!(view.files[0].kind, ChangeKind::Modified);
        assert_eq!((view.files[0].added, view.files[0].removed), (1, 1));
        assert_eq!(view.files[1].kind, ChangeKind::Added);
        assert_eq!((view.files[1].added, view.files[1].removed), (1, 0));
        let marks: Vec<PatchRow> = view
            .rows
            .iter()
            .copied()
            .filter(|r| matches!(r, PatchRow::FileName(_) | PatchRow::Rule | PatchRow::Blank))
            .collect();
        assert_eq!(
            marks,
            vec![
                PatchRow::Blank, // after the commit block
                PatchRow::FileName(0),
                PatchRow::Rule,
                PatchRow::Blank,
                PatchRow::FileName(1),
                PatchRow::Rule,
                PatchRow::Blank,
            ],
            "name, rule, hunks, spacer — per file, in order"
        );
    }

    #[test]
    fn hunks_carry_both_sides_line_numbers_and_in_line_marks() {
        let view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        let body = &view.files[0].body;
        assert_eq!(body.len(), 4);
        assert_eq!(
            (body[0].kind, body[0].old, body[0].new),
            (HunkLine::Context, Some(0), Some(0))
        );
        assert_eq!(
            (body[1].kind, body[1].old, body[1].new),
            (HunkLine::Removed, Some(1), None)
        );
        assert_eq!(
            (body[2].kind, body[2].old, body[2].new),
            (HunkLine::Added, None, Some(1))
        );
        assert_eq!(
            (body[3].kind, body[3].old, body[3].new),
            (HunkLine::Context, Some(2), Some(2))
        );
        // `old line` above `old line fixed`: the edit is marked on both rows.
        assert!(
            body[1].change.is_some(),
            "the removed row knows what changed"
        );
        assert!(body[2].change.is_some(), "the added row knows what changed");
        assert!(
            body[0].change.is_none() && body[3].change.is_none(),
            "context stays plain"
        );
    }

    #[test]
    fn a_deletion_hunk_numbers_only_the_old_side() {
        let text = concat!(
            "diff --git a/x b/x\n",
            "deleted file mode 100644\n",
            "--- a/x\n",
            "+++ /dev/null\n",
            "@@ -1 +0,0 @@\n",
            "-one\n",
        );
        let view = CommitPatchView::parse("d", text);
        assert_eq!(view.files[0].kind, ChangeKind::Deleted);
        assert_eq!(view.files[0].path, "x");
        let l = &view.files[0].body[0];
        assert_eq!(l.kind, HunkLine::Removed);
        assert_eq!((l.old, l.new, l.text.as_str()), (Some(0), None, "one"));
    }

    #[test]
    fn rename_binary_and_mode_only_sections_read_as_notes() {
        let ren = concat!(
            "diff --git a/one b/two\n",
            "similarity index 90%\n",
            "rename from one\n",
            "rename to two\n",
            "index 123..456\n",
            "--- a/one\n",
            "+++ b/two\n",
            "@@ -1 +1 @@\n",
            "-a\n",
            "+b\n",
        );
        let view = CommitPatchView::parse("r", ren);
        assert_eq!(view.files[0].kind, ChangeKind::Renamed);
        assert_eq!(view.files[0].path, "one \u{2192} two");
        let bin = concat!(
            "diff --git a/p.png b/p.png\n",
            "new file mode 100644\n",
            "index 000..111\n",
            "Binary files /dev/null and b/p.png differ\n",
        );
        let view = CommitPatchView::parse("b", bin);
        assert_eq!(view.files[0].kind, ChangeKind::Binary);
        assert!(view.files[0].body.is_empty(), "no hunks to paint");
        assert_eq!(view.files[0].notes.len(), 1);
        let mode = concat!(
            "diff --git a/s b/s\n",
            "old mode 100644\n",
            "new mode 100755\n"
        );
        let view = CommitPatchView::parse("m", mode);
        assert_eq!(view.files[0].kind, ChangeKind::ModeOnly);
        assert_eq!(view.files[0].notes[0], "mode 100644 \u{2192} 100755");
    }

    #[test]
    fn quoted_paths_are_unquoted() {
        let text = concat!(
            "diff --git \"a/we ird\" \"b/we ird\"\n",
            "index 123..456\n",
            "--- \"a/we ird\"\n",
            "+++ \"b/we ird\"\n",
            "@@ -1 +1 @@\n",
            "-x\n",
            "+y\n",
        );
        let view = CommitPatchView::parse("q", text);
        assert_eq!(view.files[0].path, "we ird");
    }

    #[test]
    fn the_no_newline_marker_is_not_a_row() {
        let text = concat!(
            "diff --git a/x b/x\n",
            "--- a/x\n",
            "+++ b/x\n",
            "@@ -1 +1 @@\n",
            "-a\n",
            "\\ No newline at end of file\n",
            "+b\n",
            "\\ No newline at end of file\n",
        );
        let view = CommitPatchView::parse("n", text);
        let f = &view.files[0];
        assert_eq!(f.body.len(), 2, "the marker rows are not hunks' lines");
        assert!(f.body.iter().all(|l| !l.text.starts_with('\\')));
    }

    #[test]
    fn scroll_clamps_to_the_patch() {
        let mut view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        view.last_area = Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 4,
        };
        let max = view.max_scroll(view.last_area);
        assert_eq!(max, view.rows.len() - 4);
        view.scroll_by(-5);
        assert_eq!(view.scroll, 0, "never above the top");
        view.scroll_by(isize::MAX / 2);
        assert_eq!(view.scroll, max, "never below the end");
        view.scroll_to(usize::MAX);
        assert_eq!(view.scroll, max);
    }

    #[test]
    fn number_width_keeps_the_two_digit_floor() {
        let view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        assert_eq!(view.number_width(), MIN_NUMBER_WIDTH);
    }

    #[test]
    fn render_paints_names_rules_and_signed_rows() {
        let mut view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 24,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        render(
            &mut view,
            area,
            &mut buf,
            ratatui::style::Color::Black,
            crate::theme::Theme::default(),
        );
        let text = (0..area.height)
            .map(|row| {
                (0..area.width)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("f +1 \u{2212}1"),
            "the name line carries its counts:\n{text}"
        );
        assert!(
            text.contains('\u{2500}'),
            "a rule separates the files:\n{text}"
        );
        assert!(
            text.contains("-old line"),
            "the removed row keeps its sign:\n{text}"
        );
        assert!(
            text.contains("+old line fixed"),
            "the added row keeps its sign:\n{text}"
        );
        assert!(
            text.contains("+z"),
            "the new file's hunk reads too:\n{text}"
        );
    }

    #[test]
    fn the_sticky_name_follows_file_boundaries_both_ways() {
        let mut view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        let mut pinned = |scroll: usize| {
            view.scroll = scroll;
            view.sticky_row().map(|i| match view.rows[i] {
                PatchRow::FileName(fi) => view.files[fi].path.clone(),
                _ => unreachable!("sticky_row only names FileName rows"),
            })
        };
        assert_eq!(pinned(0), None, "the commit block pins nothing");
        assert_eq!(
            pinned(7),
            None,
            "the spacer before the first file pins nothing"
        );
        assert_eq!(
            pinned(8).as_deref(),
            Some("f"),
            "the name pins the moment it reaches the top row"
        );
        assert_eq!(
            pinned(13).as_deref(),
            Some("f"),
            "deep in f's hunks it stays pinned"
        );
        assert_eq!(
            pinned(14).as_deref(),
            Some("f"),
            "across the spacer it is still f"
        );
        assert_eq!(
            pinned(15).as_deref(),
            Some("g"),
            "crossing into g re-pins to g"
        );
        assert_eq!(
            pinned(18).as_deref(),
            Some("g"),
            "and stays until the next boundary"
        );
        assert_eq!(
            pinned(14).as_deref(),
            Some("f"),
            "scrolling back across the boundary re-pins to f at once"
        );
    }

    #[test]
    fn the_pinned_name_owns_the_top_row_while_text_scrolls_under_it() {
        let mut view = CommitPatchView::parse("5da4a0c", TWO_FILE_SHOW);
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 24,
        };
        let paint = |view: &mut CommitPatchView| {
            let mut buf = ratatui::buffer::Buffer::empty(area);
            render(
                view,
                area,
                &mut buf,
                ratatui::style::Color::Black,
                crate::theme::Theme::default(),
            );
            (0..usize::from(area.height))
                .map(|row| {
                    (0..area.width)
                        .map(|col| buf[(col, row as u16)].symbol().to_string())
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect::<Vec<_>>()
        };
        view.scroll = 10; // deep into f's hunks; f's name line is far above
        let lines = paint(&mut view);
        assert!(
            lines[0].contains("f +1 \u{2212}1"),
            "the pinned name owns the top row:\n{lines:?}"
        );
        assert!(
            !lines[0].contains("keep"),
            "the covered row does not show through"
        );
        assert!(
            lines[1].contains("-old line"),
            "the text scrolls under it:\n{lines:?}"
        );
        assert!(
            lines[5].contains("g +1"),
            "g's real name line arrives below as usual:\n{lines:?}"
        );
        // Back above the boundary: f pins again, and g's header is visible just below it.
        view.scroll = 14;
        let lines = paint(&mut view);
        assert!(
            lines[0].contains("f +1"),
            "f pins again after crossing back:\n{lines:?}"
        );
        assert!(
            lines[1].contains("g +1"),
            "g's header sits under the pinned line:\n{lines:?}"
        );
    }
}
