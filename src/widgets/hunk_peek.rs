//! The hunk peek: the panel a click on a git change bar opens over the
//! editor, VS Code's "inline change" peek. As wide as the editor pane it
//! belongs to, it shows the file's change set — every hunk against HEAD with
//! both sides' line numbers, long runs of unchanged rows collapsed to a
//! marker — and opens centred on the row that was clicked, so the wheel
//! carries the reader between hunks without leaving the file behind. Rows
//! wear the diff tab's own tints: a dark band for the row, a brighter one
//! for the characters inside it that differ. Its action row is `+` stage
//! (only while the hunk is unstaged), `↩` revert, `✕` close, and the peek
//! retires on any key but its own arrows — while it is open the plain
//! arrows read it: Up/Down carry the body between hunks as the wheel does,
//! Left/Right slide long rows sideways — an outside click, or a second
//! click on the same bar: it is a glance, not a mode, and borrows only the
//! arrows.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, Widget},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::widgets::editor::{DiffTints, diff_tints};

/// A drawn body row's kind: the colour its sign, band and text wear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkLine {
    Context,
    Added,
    Removed,
    /// A run of unchanged rows too long to be worth painting, standing for
    /// `N` of them in its text.
    Folded,
}

/// One body row: which side's line number each column of its gutter shows,
/// and what the row says.
#[derive(Clone, Debug)]
pub struct PeekLine {
    pub kind: HunkLine,
    /// The HEAD line the row came from, 0-based. `None` where the row has no
    /// old side: an added row, a fold marker.
    pub old: Option<usize>,
    /// The file's line the row is at, 0-based. `None` for a removed row.
    pub new: Option<usize>,
    pub text: String,
    /// The chars of `text` the row's partner line differs in, as
    /// [`crate::diff::changed_char_ranges`] finds them — the same reading
    /// the diff tab underlines. Painted on the brighter tint, so a
    /// one-word edit is found without reading the row.
    pub change: Option<(usize, usize)>,
}

impl PeekLine {
    pub fn context(text: impl Into<String>, old: usize, new: usize) -> Self {
        Self {
            kind: HunkLine::Context,
            old: Some(old),
            new: Some(new),
            text: text.into(),
            change: None,
        }
    }

    /// A `+` row; `change` marks the chars its removed partner differs in.
    pub fn added(text: impl Into<String>, change: Option<(usize, usize)>, new: usize) -> Self {
        Self {
            kind: HunkLine::Added,
            old: None,
            new: Some(new),
            text: text.into(),
            change,
        }
    }

    /// A `-` row; see [`PeekLine::added`].
    pub fn removed(text: impl Into<String>, change: Option<(usize, usize)>, old: usize) -> Self {
        Self {
            kind: HunkLine::Removed,
            old: Some(old),
            new: None,
            text: text.into(),
            change,
        }
    }

    pub fn folded(rows: usize) -> Self {
        Self {
            kind: HunkLine::Folded,
            old: None,
            new: None,
            text: format!("\u{22ef} {rows} unchanged"),
            change: None,
        }
    }
}

const MIN_WIDTH: u16 = 30;
const MAX_WIDTH: u16 = 78;
/// Body-row ceiling: the peek summarises a change set, the diff tab reads it.
const MAX_BODY: u16 = 14;
/// The narrowest a number column may be, so a one-digit file's rows do not
/// shift their signs about the gutter.
const MIN_NUMBER_WIDTH: u16 = 2;

pub struct HunkPeek {
    /// The file the peek was opened for; a tab switch retires the peek.
    pub path: std::path::PathBuf,
    /// The buffer line whose change bar was clicked; the action row works
    /// on its hunk, whatever the body is scrolled to.
    pub line: usize,
    /// Border title: "<file>: changed · line N".
    pub label: String,
    /// The change set: hunks, three rows of context around each, and a
    /// fold marker for every longer run between them.
    pub lines: Vec<PeekLine>,
    /// The `lines` index the body opens on: the clicked line's row.
    pub focus: usize,
    /// Whether the mark was a staged one; a staged hunk gets no `+`.
    pub staged: bool,
    /// The editor pane the peek belongs to. As wide as that, its rows line
    /// up with the file's and it reads as a panel of the file rather than a
    /// tooltip over it; `Rect::default()` leaves it its content's width.
    pub pane: Rect,
    pub theme: crate::theme::Theme,
    /// Pointer cell, for the buttons' hover lift.
    pub pointer: Option<(u16, u16)>,
    /// Body rows scrolled off the top.
    pub scroll: u16,
    /// Body columns slid off the left edge of long rows: the peek's own
    /// Left/Right axis, marked by `‹` and `›`, while the wheel and
    /// Up/Down carry the vertical one.
    pub hscroll: u16,
    /// The change-bar cell `(x, y)` the peek anchors to.
    pub anchor: (u16, u16),
    /// Where the peek last painted, so the mouse knows it is over it.
    pub last_area: Rect,
    /// The button cells as last painted; `+` stays `Rect::default()` for a
    /// staged hunk, so its click cell can never linger open.
    pub btn_stage: Rect,
    pub btn_revert: Rect,
    pub btn_close: Rect,
    /// Centering the body on `focus` waits for the first render, which is
    /// the first moment the body's height is known.
    recenter: bool,
}

impl HunkPeek {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: std::path::PathBuf,
        line: usize,
        label: String,
        lines: Vec<PeekLine>,
        focus: usize,
        staged: bool,
        anchor: (u16, u16),
    ) -> Self {
        Self {
            path,
            line,
            label,
            lines,
            focus,
            staged,
            pane: Rect::default(),
            theme: crate::theme::Theme::default(),
            pointer: None,
            scroll: 0,
            hscroll: 0,
            anchor,
            last_area: Rect::default(),
            btn_stage: Rect::default(),
            btn_revert: Rect::default(),
            btn_close: Rect::default(),
            recenter: true,
        }
    }

    /// Cells one number column takes: enough digits for the largest line
    /// the body shows, and never fewer than [`MIN_NUMBER_WIDTH`].
    fn number_width(&self) -> u16 {
        let tallest = self
            .lines
            .iter()
            .filter_map(|l| l.old.max(l.new))
            .map(|n| n + 1)
            .max()
            .unwrap_or(0);
        (tallest.to_string().len() as u16).max(MIN_NUMBER_WIDTH)
    }

    /// Cells a body row spends before its text: the two number columns, a
    /// space each side, and the `+`/`-` sign. Shared with the commit patch
    /// view, which paints the same rows.
    pub(crate) fn gutter_cells(numw: u16) -> usize {
        usize::from(numw) * 2 + 3
    }

    fn content_width(&self) -> u16 {
        let cols = Self::gutter_cells(self.number_width()) as u16;
        self.lines
            .iter()
            .map(|l| cols + UnicodeWidthStr::width(l.text.as_str()) as u16)
            .max()
            .unwrap_or(0)
            .max(UnicodeWidthStr::width(self.label.as_str()) as u16)
    }

    /// Body rows the `area` interior shows: everything between the button
    /// row and the bottom border.
    fn body_rows(area: Rect) -> u16 {
        area.height.saturating_sub(3)
    }

    pub fn max_scroll(&self, area: Rect) -> u16 {
        self.lines
            .len()
            .saturating_sub(usize::from(Self::body_rows(area))) as u16
    }

    pub fn scroll_by(&mut self, delta: i32) {
        let max = self.max_scroll(self.last_area);
        self.scroll = (i32::from(self.scroll) + delta).clamp(0, i32::from(max)) as u16;
    }

    /// The widest body row's text, in display cells.
    fn max_text_width(&self) -> usize {
        self.lines
            .iter()
            .map(|l| UnicodeWidthStr::width(l.text.as_str()))
            .max()
            .unwrap_or(0)
    }

    /// Cells a body row's text has inside `area`: the interior minus the
    /// two number columns, their spaces and the sign.
    fn text_room(&self, area: Rect) -> usize {
        usize::from(area.width.saturating_sub(2))
            .saturating_sub(Self::gutter_cells(self.number_width()))
    }

    /// How far the body slides sideways before the longest row's end
    /// shows. Once anything has slid, one cell of the room stands as the
    /// `‹` marking the hidden left edge, so the window is one narrower
    /// than the room and the far end lands one cell earlier.
    pub fn max_hscroll(&self, area: Rect) -> u16 {
        let room = self.text_room(area);
        if room < 2 || self.max_text_width() <= room {
            return 0;
        }
        (self.max_text_width() - (room - 1)).min(u16::MAX as usize) as u16
    }

    /// Slide the body sideways by `delta` cells, clamped like the
    /// vertical scroll.
    pub fn hscroll_by(&mut self, delta: i32) {
        let max = self.max_hscroll(self.last_area);
        self.hscroll = (i32::from(self.hscroll) + delta).clamp(0, i32::from(max)) as u16;
    }

    /// Placement like [`crate::widgets::hover_popup::HoverPopup`] for its
    /// height and its flip above the anchor row. Widthwise the peek takes
    /// the editor pane it belongs to; with no pane to take, it keeps its
    /// content's width and hangs off the anchor cell.
    pub fn area_for(&self, viewport: Rect) -> Rect {
        let content = self
            .content_width()
            .saturating_add(2)
            .clamp(MIN_WIDTH, MAX_WIDTH);
        let spans = self.pane.width >= MIN_WIDTH.max(content);
        let width = if spans { self.pane.width } else { content };
        let max_body = (viewport.height / 2).max(MAX_BODY.min(viewport.height));
        let body = (self.lines.len() as u16).clamp(1, max_body.min(MAX_BODY));
        let note = u16::from(self.lines.len() as u16 > body);
        let height = body.saturating_add(note).saturating_add(3);
        let (cx, cy) = self.anchor;
        let mut x = if spans {
            self.pane.x
        } else {
            cx.saturating_add(1)
        };
        let mut y = cy.saturating_add(1);
        if y.saturating_add(height) > viewport.bottom() {
            y = if cy >= height {
                cy - height
            } else {
                viewport.y
            };
        }
        if x.saturating_add(width) > viewport.right() {
            x = viewport.right().saturating_sub(width);
        }
        x = x.max(viewport.x);
        y = y.max(viewport.y);
        Rect {
            x,
            y,
            width: width
                .min(viewport.width.saturating_sub(x.saturating_sub(viewport.x)))
                .max(2),
            height: height
                .min(viewport.height.saturating_sub(y.saturating_sub(viewport.y)))
                .max(4),
        }
    }

    fn paint_button(
        buf: &mut Buffer,
        x: u16,
        y: u16,
        glyph: &str,
        pointer: Option<(u16, u16)>,
        theme: crate::theme::Theme,
        out: &mut Rect,
    ) {
        let rect = Rect {
            x,
            y,
            width: 1,
            height: 1,
        };
        let on = crate::widgets::hover::contains(rect, pointer);
        let style = Style::default().add_modifier(Modifier::BOLD);
        let style = if on {
            style.bg(crate::widgets::hover::hover_bg(theme))
        } else {
            style
        };
        buf[(x, y)].set_symbol(glyph).set_style(style);
        *out = rect;
    }
}

/// `s` clipped to `w` display cells, marking the cut with an ellipsis.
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

/// One `right`-aligned line number of `width` cells at `x`.
fn paint_number(buf: &mut Buffer, x: u16, y: u16, width: u16, right: Option<usize>, style: Style) {
    let text = right.map(|n| (n + 1).to_string()).unwrap_or_default();
    let pad = usize::from(width).saturating_sub(UnicodeWidthStr::width(text.as_str()));
    buf.set_string(x, y, " ".repeat(pad), style);
    if !text.is_empty() {
        buf.set_string(x + pad as u16, y, text.as_str(), style);
    }
}

/// Paint one body row across the peek's interior: its band, its two line
/// numbers, its sign, the text clipped to the room, and the changed
/// characters on the brighter fill. Cells are counted in display columns, so
/// a wide character before a change does not shift the mark. A change
/// clipped off the right edge leaves a `›` in its own fill rather than
/// vanishing. `hscroll` slides the text left by that many cells,
/// reserving the first text cell for the `‹` that marks what the slide
/// hides. The commit patch view paints its body rows through this, so the
/// two reads are one read; it never slides and passes 0.
#[allow(clippy::too_many_arguments)] // the row's whole paint contract; callers pass it whole
pub(crate) fn paint_row(
    buf: &mut Buffer,
    area: Rect,
    ry: u16,
    line: &PeekLine,
    ink: Style,
    tints: &DiffTints,
    numw: u16,
    hscroll: usize,
) {
    let (band, hit): (Option<Color>, Option<Color>) = match line.kind {
        HunkLine::Context | HunkLine::Folded => (None, None),
        HunkLine::Removed => (Some(tints.removed_bg), Some(tints.intraline_removed)),
        HunkLine::Added => (Some(tints.added_bg), Some(tints.intraline_added)),
    };
    let on = |style: Style, bg: Option<Color>| match bg {
        Some(bg) => style.bg(bg),
        None => style,
    };
    let x = area.x + 1;
    let w = usize::from(area.width.saturating_sub(2));
    let cols = HunkPeek::gutter_cells(numw);
    if w <= cols {
        return;
    }
    if let Some(bg) = band {
        for cx in x..x + w as u16 {
            buf[(cx, ry)].set_bg(bg);
        }
    }
    let numbers = on(Style::default().fg(tints.gutter_fg), band);
    paint_number(buf, x, ry, numw, line.old, numbers);
    paint_number(buf, x + numw + 1, ry, numw, line.new, numbers);
    let sign = match line.kind {
        HunkLine::Context | HunkLine::Folded => " ",
        HunkLine::Added => "+",
        HunkLine::Removed => "-",
    };
    let sign_x = x + (cols - 1) as u16;
    buf[(sign_x, ry)]
        .set_symbol(sign)
        .set_style(on(ink, band.or(ink.bg)));

    let room = w - cols;
    let text_x = x + cols as u16;
    // The sideways slide: once anything has slid, the first text cell
    // stands for the `‹` that marks what the scroll hid on the left —
    // reserved for every row, so the text columns stay aligned mid-slide.
    let window = if hscroll > 0 { room - 1 } else { room };
    let chars: Vec<(char, usize)> = line
        .text
        .chars()
        .map(|ch| (ch, UnicodeWidthChar::width(ch).unwrap_or(0).max(1)))
        .collect();
    let mut start = 0usize;
    let mut slid = 0usize;
    while start < chars.len() && slid < hscroll {
        slid += chars[start].1;
        start += 1;
    }
    // A row shorter than the slide has nothing left to show and nothing
    // hanging off the left; a partly skipped row keeps its `‹`, since its
    // own text does hang off that edge.
    let hidden_left = hscroll > 0 && start > 0 && start < chars.len();
    if hidden_left {
        // A change the slide hid entirely behind the marker keeps the
        // brighter fill, mirroring the right-edge flag below: the row must
        // not read as edited nowhere when it was edited off-screen.
        let past = line.change.is_some_and(|(_, end)| end <= start);
        let bg = if past { hit.or(band) } else { band };
        buf[(text_x, ry)]
            .set_symbol("\u{2039}")
            .set_style(on(ink, bg));
    }
    if window == 0 {
        return;
    }
    let text_from = if hscroll > 0 { text_x + 1 } else { text_x };
    let rest_width: usize = chars[start..].iter().map(|&(_, cw)| cw).sum();
    let fits = rest_width <= window;
    let mut runs: Vec<(String, Style)> = Vec::new();
    let mut cur = String::new();
    let mut cur_style = on(ink, band);
    let mut cell = 0usize;
    let mut cut = false;
    let mut cut_at = chars.len();
    for (i, &(ch, cw)) in chars.iter().enumerate().skip(start) {
        if !fits && cell + cw > window - 1 {
            cut = true;
            cut_at = i;
            break;
        }
        let style = if line.change.is_some_and(|(s, e)| i >= s && i < e) {
            on(ink, hit)
        } else {
            on(ink, band)
        };
        if style != cur_style {
            if !cur.is_empty() {
                runs.push((std::mem::take(&mut cur), cur_style));
            }
            cur_style = style;
        }
        cur.push(ch);
        cell += cw;
    }
    if !cur.is_empty() {
        runs.push((cur, cur_style));
    }
    let mut cx = text_from;
    for (s, style) in runs {
        buf.set_string(cx, ry, s.as_str(), style);
        cx += UnicodeWidthStr::width(s.as_str()) as u16;
    }
    if cut {
        let flag = text_from + (window - 1) as u16;
        // A change the clipping pushed off the edge keeps its own fill, so
        // the row can't look edited nowhere when it was edited everywhere.
        let past = line.change.is_some_and(|(s, _)| s >= cut_at);
        if past && hit.is_some() {
            buf[(flag, ry)]
                .set_symbol("\u{203a}")
                .set_style(on(ink, hit.or(band)));
        } else {
            buf[(flag, ry)]
                .set_symbol("\u{2026}")
                .set_style(on(ink, band));
        }
    }
}

impl Widget for &mut HunkPeek {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < 4 || area.height < 4 {
            self.btn_stage = Rect::default();
            self.btn_revert = Rect::default();
            self.btn_close = Rect::default();
            return;
        }
        self.last_area = area;
        // A narrower pane than the one the slide learned about must not
        // leave the text past what the new room can show.
        self.hscroll = self.hscroll.min(self.max_hscroll(area));
        Clear.render(area, buf);
        let title = clip_cells(&self.label, (area.width - 4).max(1) as usize);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!(" {title} "));
        block.render(area, buf);

        // The action row, right aligned inside the top: `+  ↩  ✕`.
        let y = area.y + 1;
        let right = area.x + area.width - 2;
        self.btn_close = Rect::default();
        self.btn_revert = Rect::default();
        self.btn_stage = Rect::default();
        HunkPeek::paint_button(
            buf,
            right,
            y,
            "\u{2715}",
            self.pointer,
            self.theme,
            &mut self.btn_close,
        );
        HunkPeek::paint_button(
            buf,
            right.saturating_sub(2),
            y,
            "\u{21a9}",
            self.pointer,
            self.theme,
            &mut self.btn_revert,
        );
        if !self.staged {
            HunkPeek::paint_button(
                buf,
                right.saturating_sub(4),
                y,
                "+",
                self.pointer,
                self.theme,
                &mut self.btn_stage,
            );
        }

        let body_h = HunkPeek::body_rows(area);
        if self.recenter {
            self.recenter = false;
            // Open on the clicked row, a third of the way down so the rows
            // before it — the hunk's own context — stay readable.
            let body = usize::from(body_h).max(1);
            let top = self
                .focus
                .saturating_sub(body / 3)
                .min(self.lines.len().saturating_sub(body));
            self.scroll = (top as u16).min(self.max_scroll(area));
        }
        let shown_total = self.lines.len().saturating_sub(usize::from(self.scroll));
        let shown = shown_total.min(usize::from(body_h));
        let note = shown_total > usize::from(body_h);
        let drawn = if note { shown.saturating_sub(1) } else { shown };
        let tints = diff_tints(self.theme);
        let numw = self.number_width();
        for (i, line) in self
            .lines
            .iter()
            .skip(usize::from(self.scroll))
            .take(drawn)
            .enumerate()
        {
            let ry = area.y + 2 + i as u16;
            let ink = match line.kind {
                HunkLine::Context => Style::default(),
                HunkLine::Added => Style::default().fg(self.theme.git_added()),
                HunkLine::Removed => Style::default().fg(self.theme.git_deleted()),
                HunkLine::Folded => Style::default().add_modifier(Modifier::ITALIC),
            };
            paint_row(
                buf,
                area,
                ry,
                line,
                ink,
                &tints,
                numw,
                usize::from(self.hscroll),
            );
        }
        if note {
            let hidden = shown_total - drawn;
            let above = usize::from(self.scroll);
            let note_row = area.y + 2 + drawn as u16;
            let text = if above == 0 {
                format!("\u{22ef} {hidden} more (scroll)")
            } else {
                format!("\u{2191} {above} \u{b7} \u{2193} {hidden} (scroll)")
            };
            let text_x = area.x + 1 + HunkPeek::gutter_cells(numw) as u16;
            buf.set_string(
                text_x,
                note_row,
                clip_cells(&text, (area.right() - text_x) as usize),
                Style::default().add_modifier(Modifier::ITALIC),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn painted(peek: &mut HunkPeek, w: u16, h: u16) -> String {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let area = peek.area_for(Rect::new(0, 0, w, h));
        peek.render(area, &mut buf);
        (0..h)
            .map(|row| {
                (0..w)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn peek(staged: bool) -> HunkPeek {
        HunkPeek::new(
            std::path::PathBuf::from("v.txt"),
            4,
            String::from("v.txt: changed \u{b7} line 5"),
            vec![
                PeekLine::context("value_3", 2, 2),
                PeekLine::removed("value_5", Some((6, 6)), 4),
                PeekLine::added("value_FIVE", Some((6, 10)), 4),
                PeekLine::context("value_6", 5, 5),
            ],
            1,
            staged,
            (4, 5),
        )
    }

    #[test]
    fn an_unstaged_peek_paints_the_hunk_and_all_three_buttons() {
        let screen = painted(&mut peek(false), 40, 10);
        assert!(screen.contains("value_FIVE"), "{screen}");
        assert!(screen.contains("value_5"), "{screen}");
        assert!(screen.contains('+'), "{screen}");
        assert!(screen.contains('\u{2715}'), "{screen}");
        assert!(screen.contains('\u{21a9}'), "{screen}");
    }

    #[test]
    fn a_staged_peek_hides_the_stage_button_entirely() {
        let mut p = peek(true);
        let w = 40;
        let h = 10;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let area = p.area_for(Rect::new(0, 0, w, h));
        p.render(area, &mut buf);
        let row: String = (0..w)
            .map(|col| buf[(col, area.y + 1)].symbol().to_string())
            .collect();
        assert!(!row.contains('+'), "no plus cell: {row}");
        assert!(row.contains('\u{2715}'), "{row}");
        assert_eq!(p.btn_stage, Rect::default(), "its click cell is dead");
    }

    #[test]
    fn long_change_sets_scroll_and_note_what_is_out_of_view() {
        let mut p = peek(false);
        p.lines = (0..30)
            .map(|i| PeekLine::context(format!("line {i}"), i, i))
            .collect();
        p.focus = 0;
        p.recenter = true;
        let screen = painted(&mut p, 44, 12);
        assert!(screen.contains("more (scroll)"), "{screen}");
        assert!(
            screen.contains("line 0") && !screen.contains("line 29"),
            "{screen}"
        );
        p.scroll_by(5);
        let screen = painted(&mut p, 44, 12);
        assert!(
            screen.contains("\u{2191} 5"),
            "the note counts what the scroll moved above too: {screen}"
        );
        p.scroll_by(40);
        assert_eq!(p.scroll, p.max_scroll(p.last_area), "scroll clamps");
        assert!(painted(&mut p, 44, 12).contains("line 29"));
    }

    /// The peek opens on the row that was clicked, not at the top of the
    /// file's changes, and keeps that scroll across repaints.
    #[test]
    fn the_peek_opens_scrolled_to_the_line_that_was_clicked() {
        let mut p = peek(false);
        p.lines = (0..40)
            .map(|i| PeekLine::context(format!("line {i}"), i, i))
            .collect();
        p.focus = 30;
        let screen = painted(&mut p, 44, 12);
        assert!(screen.contains("line 30"), "{screen}");
        assert!(p.scroll > 0, "the body opened past the top of the file");
        assert!(
            !screen.contains("line 0"),
            "rows far above the click stay off-screen: {screen}"
        );
        let scroll = p.scroll;
        painted(&mut p, 44, 12);
        assert_eq!(p.scroll, scroll, "a repaint keeps the reader's place");
    }

    /// A changed row wears a dark band; the characters that actually differ
    /// wear the brighter fill on top of it, and a plain context row wears
    /// neither.
    #[test]
    fn a_changed_row_bands_and_its_changed_characters_are_highlit() {
        let mut p = peek(false);
        let w = 40;
        let h = 10;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let area = p.area_for(Rect::new(0, 0, w, h));
        p.render(area, &mut buf);
        let inks = diff_tints(p.theme);
        assert_ne!(inks.removed_bg, inks.intraline_removed);
        let counted = |bg: Color| {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|(x, y)| buf[(*x, *y)].style().bg == Some(bg))
                .count()
        };
        let band = counted(inks.removed_bg);
        let hit = counted(inks.intraline_removed);
        assert!(
            band > 8 && band < usize::from(w),
            "the - row's band: {band}"
        );
        assert_eq!(hit, 0, "value_5 changed nothing at char 6");
        assert_eq!(
            counted(inks.intraline_added),
            4,
            "the -FIVE of value_FIVE is what differs from value_5"
        );
        assert_eq!(
            counted(inks.added_bg),
            usize::from(area.width) - 2 - 4,
            "the + row is banded end to end, its four changed cells brighter"
        );
    }

    /// Each row's own gutter shows the line it is at on each side: a `-` row
    /// only HEAD's, a `+` row only the file's, context both.
    #[test]
    fn every_row_carries_its_line_numbers_on_both_sides() {
        let mut p = peek(false);
        let w = 40;
        let h = 10;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let area = p.area_for(Rect::new(0, 0, w, h));
        p.render(area, &mut buf);
        let numw = p.number_width();
        let x = area.x + 1;
        let row_of = |needle: &str| {
            (area.y..area.bottom())
                .find(|&y| {
                    (x..area.right()).any(|cx| {
                        let s: String = (cx..area.right())
                            .map(|i| buf[(i, y)].symbol().to_string())
                            .collect();
                        s.contains(needle)
                    })
                })
                .expect("the row was painted")
        };
        let cols = |y: u16, from: u16| -> String {
            (x + from..x + from + numw)
                .map(|cx| buf[(cx, y)].symbol().to_string())
                .collect()
        };
        let removed = row_of("value_5");
        assert_eq!(cols(removed, 0), " 5", "HEAD's line 5");
        assert_eq!(cols(removed, numw + 1), "  ", "the file has no such line");
        let added = row_of("value_FIVE");
        assert_eq!(cols(added, 0), "  ", "HEAD had nothing there");
        assert_eq!(cols(added, numw + 1), " 5", "the file's line 5");
        let context = row_of("value_3");
        assert_eq!(cols(context, 0), " 3");
        assert_eq!(cols(context, numw + 1), " 3");
    }

    /// As wide as the editor pane, so the peek's rows line up with the
    /// file's columns instead of hanging over one of them.
    #[test]
    fn the_peek_spans_the_editor_pane() {
        let mut p = peek(false);
        p.pane = Rect::new(12, 1, 60, 20);
        let area = p.area_for(Rect::new(0, 0, 100, 30));
        assert_eq!((area.x, area.width), (12, 60), "{area:?}");
    }

    /// The collapsed run says what it stands for, so a peek that jumps from
    /// hunk to hunk never reads as a contiguous one.
    #[test]
    fn a_fold_marker_reads_as_collapsed_context() {
        let mut p = peek(false);
        p.lines = vec![
            PeekLine::removed("value_5", None, 4),
            PeekLine::folded(42),
            PeekLine::added("value_9", None, 5),
        ];
        p.focus = 0;
        let screen = painted(&mut p, 40, 10);
        assert!(screen.contains("42 unchanged"), "{screen}");
    }

    /// A row longer than the body slides sideways under the peek's own
    /// Left/Right axis: the head gives way to the tail, `‹` marks what
    /// hangs off the left edge, and the slide clamps at the longest row's
    /// end.
    #[test]
    fn long_rows_slide_sideways_and_mark_the_hidden_left_edge() {
        let mut p = peek(false);
        let long = format!("HEAD_{}TAIL", "x".repeat(40));
        p.lines = vec![
            PeekLine::context("short_row", 0, 0),
            PeekLine::added(long.as_str(), None, 1),
        ];
        p.focus = 1;
        let screen = painted(&mut p, 44, 10);
        assert!(
            p.max_hscroll(p.last_area) > 0,
            "the long row hangs off the right edge"
        );
        assert!(screen.contains("HEAD_"), "{screen}");
        assert!(!screen.contains("TAIL"), "the tail is off-screen: {screen}");
        p.hscroll_by(10);
        let screen = painted(&mut p, 44, 10);
        assert!(
            screen.contains('\u{2039}'),
            "the left edge marks what hangs off it: {screen}"
        );
        assert!(!screen.contains("HEAD_"), "the head slid away: {screen}");
        p.hscroll_by(1000);
        assert_eq!(p.hscroll, p.max_hscroll(p.last_area), "the slide clamps");
        let screen = painted(&mut p, 44, 10);
        assert!(
            screen.contains("TAIL"),
            "the tail is finally readable: {screen}"
        );
        assert!(!screen.contains("HEAD_"), "{screen}");
    }
}
