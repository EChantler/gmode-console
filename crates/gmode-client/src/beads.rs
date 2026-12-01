//! The console's Beads view: the project's beads (bd issues) as gmode groups them, one per line as
//! `id  P2  type  title`, and one bead in full, wrapped and scrollable.
//!
//! An adapter draws a [`ListPage`] (each bead's id in [`ID`], its priority in [`priority_color`], its type in
//! [`Style::Meta`]'s colour and its title in [`title_color`], in columns as wide as the widest id and type of all the
//! beads ([`BeadsView::beads`]) plus [`COL_GAP`], indented [`INDENT`], the selected line on [`style::HIGHLIGHT`]),
//! or a [`DetailPage`].

use crate::style::{self, Rgba, rgb};
use crate::text;
use gmode_protocol::{Bead, BeadDetail, BeadGroup, BeadList};

/// A bead line's indent, and a detail body's, in the reference console's pixels.
pub const INDENT: f32 = 14.0;
/// The space after the id and type columns, in the reference console's pixels.
pub const COL_GAP: f32 = 18.0;
/// A bead's id.
pub const ID: Rgba = rgb(130, 190, 255);

/// A line of the list: a group's header or a bead (its index in the list).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row {
    Header(BeadGroup, usize),
    Bead(usize),
}

/// The list's lines: each group that has beads, its header then its beads, in the view's group order.
pub fn rows(beads: &[Bead]) -> Vec<Row> {
    let mut out = Vec::new();
    for g in BeadGroup::ALL {
        let members: Vec<usize> = (0..beads.len()).filter(|&i| beads[i].group == g).collect();
        if members.is_empty() {
            continue;
        }
        out.push(Row::Header(g, members.len()));
        out.extend(members.into_iter().map(Row::Bead));
    }
    out
}

/// How a line of the detail looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Style {
    Title,
    Meta,
    Heading,
    Body,
    Error,
}

impl Style {
    pub fn color(self) -> Rgba {
        match self {
            Style::Title => rgb(235, 235, 235),
            Style::Meta => rgb(150, 160, 190),
            Style::Heading => rgb(200, 180, 110),
            Style::Body => rgb(210, 212, 220),
            Style::Error => rgb(255, 110, 100),
        }
    }

    /// Body lines are indented by [`INDENT`].
    pub fn indented(self) -> bool {
        self == Style::Body
    }
}

/// A group header's colour.
pub fn group_color(g: BeadGroup) -> Rgba {
    match g {
        BeadGroup::InProgress => rgb(130, 190, 255),
        BeadGroup::Ready => rgb(120, 210, 140),
        BeadGroup::Blocked => rgb(230, 170, 90),
        BeadGroup::Deferred => rgb(150, 150, 165),
        BeadGroup::Closed => rgb(120, 120, 135),
    }
}

/// `P0` red, `P1` amber, the rest plain.
pub fn priority_color(p: i64) -> Rgba {
    match p {
        0 => rgb(255, 110, 100),
        1 => rgb(255, 186, 64),
        _ => rgb(150, 160, 190),
    }
}

/// A bead's title: dim once it's closed.
pub fn title_color(b: &Bead) -> Rgba {
    if b.group == BeadGroup::Closed {
        style::DIM
    } else {
        Style::Body.color()
    }
}

/// A bead's detail as paragraphs: title, status line, then each section that has text, then its dependencies.
pub fn detail_lines(d: &BeadDetail) -> Vec<(Style, String)> {
    let mut out = vec![(Style::Title, format!("{}  {}", d.id, d.title))];
    if let Some(e) = &d.error {
        out.push((Style::Error, e.clone()));
        return out;
    }
    let mut meta = format!("{}   P{}   {}", d.status, d.priority, d.issue_type);
    if let Some(a) = &d.assignee {
        meta.push_str(&format!("   {a}"));
    }
    out.push((Style::Meta, meta));
    for (heading, text) in [
        ("Description", &d.description),
        ("Design", &d.design),
        ("Acceptance criteria", &d.acceptance),
        ("Notes", &d.notes),
    ] {
        if text.trim().is_empty() {
            continue;
        }
        out.push((Style::Body, String::new()));
        out.push((Style::Heading, heading.to_string()));
        out.push((Style::Body, text.trim_end().to_string()));
    }
    for (heading, deps) in [
        ("Depends on", &d.dependencies),
        ("Needed by", &d.dependents),
    ] {
        if deps.is_empty() {
            continue;
        }
        out.push((Style::Body, String::new()));
        out.push((Style::Heading, heading.to_string()));
        for dep in deps {
            out.push((
                Style::Body,
                format!("{}  {}  {}  ({})", dep.id, dep.status, dep.title, dep.kind),
            ));
        }
    }
    out
}

/// The bead opened in the view.
#[derive(Debug, Clone)]
pub struct Detail {
    pub id: String,
    pub title: String,
    /// Until gmode answers.
    pub data: Option<BeadDetail>,
    scroll: usize,
    /// Wrapped for this width.
    wrapped: Option<(f32, Vec<(Style, String)>)>,
}

/// What the list shows in `rows` lines.
#[derive(Debug, Clone, PartialEq)]
pub enum ListPage<'a> {
    /// No beads to list: these lines instead ("Reading beads...", bd's error, how to start a beads database).
    Message(Vec<(String, Rgba)>),
    /// The visible lines, top to bottom.
    Rows(Vec<ListRow<'a>>),
}

/// A visible line of the list.
#[derive(Debug, Clone, PartialEq)]
pub enum ListRow<'a> {
    /// `Ready (2)`, in [`group_color`].
    Header(String, Rgba),
    Bead {
        bead: &'a Bead,
        selected: bool,
    },
}

/// What the opened bead shows in `rows` lines.
#[derive(Debug, Clone, PartialEq)]
pub enum DetailPage<'a> {
    /// gmode hasn't answered yet: the `id  title` line, then "Reading...".
    Reading(String),
    /// The visible lines, and how many more are below them (show "N more (Down)" on the last row then).
    Lines {
        lines: &'a [(Style, String)],
        below: usize,
    },
}

/// The view's state: the list, the selection, the opened bead.
#[derive(Debug, Default)]
pub struct BeadsView {
    pub list: Option<BeadList>,
    /// The selected bead, by its place among the list's bead lines.
    sel: usize,
    /// The first list line shown.
    top: usize,
    pub detail: Option<Detail>,
    visible_rows: usize,
}

/// The lines shown when the project has no beads database.
pub const NO_DATABASE: [&str; 2] = [
    "No beads database here.",
    "Run `bd init` in the project root to start one, then ask Claude to file beads.",
];
/// The line shown when the database has no beads yet.
pub const EMPTY: &str = "No beads yet. Ask Claude to file some (bd create).";

impl BeadsView {
    /// A new list from gmode; the selection stays on the same bead where it can.
    pub(crate) fn set_list(&mut self, list: BeadList) {
        let keep = self.selected().map(|b| b.id.clone());
        self.list = Some(list);
        let order = self.order();
        if let Some(id) = keep
            && let Some(pos) = order.iter().position(|&i| self.beads()[i].id == id)
        {
            self.sel = pos;
        }
        self.sel = self.sel.min(order.len().saturating_sub(1));
    }

    /// gmode's answer for the opened bead.
    pub(crate) fn set_detail(&mut self, d: BeadDetail) {
        if let Some(det) = &mut self.detail
            && det.id == d.id
        {
            if !d.title.is_empty() {
                det.title = d.title.clone();
            }
            det.data = Some(d);
            det.wrapped = None;
        }
    }

    /// The list's beads, in gmode's order (by group, then priority and recency).
    pub fn beads(&self) -> &[Bead] {
        self.list.as_ref().map_or(&[], |l| &l.beads)
    }

    /// Whether the project has no beads database (rather than bd failing).
    pub fn no_database(&self) -> bool {
        self.list
            .as_ref()
            .is_some_and(|l| l.error.as_deref() == Some(BeadList::NO_DATABASE))
    }

    /// The beads' indices in the order the list shows them.
    fn order(&self) -> Vec<usize> {
        rows(self.beads())
            .into_iter()
            .filter_map(|r| match r {
                Row::Bead(i) => Some(i),
                Row::Header(..) => None,
            })
            .collect()
    }

    pub fn selected(&self) -> Option<&Bead> {
        self.order().get(self.sel).map(|&i| &self.beads()[i])
    }

    pub(crate) fn move_by(&mut self, delta: isize) {
        let n = self.order().len();
        if n > 0 {
            self.sel = self.sel.saturating_add_signed(delta).min(n - 1);
        }
    }

    /// One page for PageUp and PageDown: the rows last drawn less one.
    pub(crate) fn page(&self) -> isize {
        self.visible_rows.saturating_sub(1).max(1) as isize
    }

    /// Opens the selected bead; returns its id for gmode.
    pub(crate) fn open(&mut self) -> Option<String> {
        let b = self.selected()?.clone();
        self.detail = Some(Detail {
            id: b.id.clone(),
            title: b.title,
            data: None,
            scroll: 0,
            wrapped: None,
        });
        Some(b.id)
    }

    pub(crate) fn close_detail(&mut self) {
        self.detail = None;
    }

    pub(crate) fn scroll_detail(&mut self, delta: isize) {
        if let Some(d) = &mut self.detail {
            d.scroll = d.scroll.saturating_add_signed(delta);
        }
    }

    /// The line under the body: what the keys do.
    pub fn hint(&self) -> &'static str {
        if self.detail.is_some() {
            "c  work on it in the console     Esc  back     Up/Down  scroll"
        } else {
            "Up/Down  select     Enter  open     Tab  console     Esc  close"
        }
    }

    /// A one-line summary for the status line.
    pub fn status(&self) -> (String, Rgba) {
        match &self.list {
            None => ("Reading beads...".into(), style::DIM),
            Some(_) if self.no_database() => ("No beads database".into(), style::DIM),
            Some(l) => match &l.error {
                Some(e) => (e.clone(), Style::Error.color()),
                None => {
                    let open = l
                        .beads
                        .iter()
                        .filter(|b| b.group != BeadGroup::Closed)
                        .count();
                    (format!("{open} open beads"), style::DIM)
                }
            },
        }
    }

    /// The list in `n` lines, scrolled to keep the selection in view (with its group's header when it's the
    /// group's first bead).
    pub(crate) fn list_page(&mut self, n: usize) -> ListPage<'_> {
        self.visible_rows = n;
        let Some(list) = &self.list else {
            return ListPage::Message(vec![("Reading beads...".into(), style::DIM)]);
        };
        if self.no_database() {
            return ListPage::Message(NO_DATABASE.map(|l| (l.to_string(), style::DIM)).into());
        }
        if let Some(e) = &list.error {
            return ListPage::Message(vec![(e.clone(), Style::Error.color())]);
        }
        if list.beads.is_empty() {
            return ListPage::Message(vec![(EMPTY.into(), style::DIM)]);
        }
        let lines = rows(&list.beads);
        let sel_line = lines
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r, Row::Bead(_)))
            .nth(self.sel)
            .map_or(0, |(i, _)| i);
        let want_top = if sel_line > 0 && matches!(lines[sel_line - 1], Row::Header(..)) {
            sel_line - 1
        } else {
            sel_line
        };
        if want_top < self.top {
            self.top = want_top;
        }
        if sel_line >= self.top + n {
            self.top = sel_line + 1 - n;
        }
        self.top = self.top.min(lines.len().saturating_sub(n));
        let top = self.top;
        ListPage::Rows(
            lines
                .iter()
                .enumerate()
                .skip(top)
                .take(n)
                .map(|(i, line)| match *line {
                    Row::Header(g, count) => {
                        ListRow::Header(format!("{} ({count})", g.label()), group_color(g))
                    }
                    Row::Bead(b) => ListRow::Bead {
                        bead: &list.beads[b],
                        selected: i == sel_line,
                    },
                })
                .collect(),
        )
    }

    /// The opened bead in `n` lines `width` wide (body lines `indent` less), wrapped by `measure`; None when no bead
    /// is open.
    pub(crate) fn detail_page(
        &mut self,
        width: f32,
        indent: f32,
        n: usize,
        measure: &dyn Fn(&str) -> f32,
    ) -> Option<DetailPage<'_>> {
        self.visible_rows = n;
        let det = self.detail.as_mut()?;
        let Some(data) = &det.data else {
            return Some(DetailPage::Reading(format!("{}  {}", det.id, det.title)));
        };
        if det.wrapped.as_ref().is_none_or(|(w, _)| *w != width) {
            let lines = detail_lines(data)
                .into_iter()
                .flat_map(|(style, t)| {
                    let w = if style.indented() {
                        width - indent
                    } else {
                        width
                    };
                    text::wrap(&text::clean(&t), w, measure)
                        .into_iter()
                        .map(move |l| (style, l))
                })
                .collect();
            det.wrapped = Some((width, lines));
        }
        let lines = &det.wrapped.as_ref().expect("just set").1;
        det.scroll = det.scroll.min(lines.len().saturating_sub(n));
        let end = (det.scroll + n).min(lines.len());
        Some(DetailPage::Lines {
            lines: &lines[det.scroll..end],
            below: lines.len() - end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gmode_protocol::BeadDep;

    fn bead(id: &str, group: BeadGroup) -> Bead {
        Bead {
            id: id.into(),
            title: format!("{id} title"),
            status: "open".into(),
            priority: 2,
            issue_type: "task".into(),
            group,
        }
    }

    fn view(beads: Vec<Bead>) -> BeadsView {
        let mut v = BeadsView::default();
        v.set_list(BeadList {
            beads,
            error: None,
            fetched_at: None,
        });
        v
    }

    fn mono(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn rows_are_grouped_in_the_views_order() {
        let beads = vec![
            bead("a", BeadGroup::Ready),
            bead("b", BeadGroup::InProgress),
            bead("c", BeadGroup::Ready),
            bead("z", BeadGroup::Closed),
        ];
        assert_eq!(
            rows(&beads),
            [
                Row::Header(BeadGroup::InProgress, 1),
                Row::Bead(1),
                Row::Header(BeadGroup::Ready, 2),
                Row::Bead(0),
                Row::Bead(2),
                Row::Header(BeadGroup::Closed, 1),
                Row::Bead(3),
            ]
        );
        assert!(rows(&[]).is_empty());
    }

    #[test]
    fn selection_moves_in_view_order_and_follows_its_bead() {
        let mut v = view(vec![
            bead("a", BeadGroup::Ready),
            bead("b", BeadGroup::InProgress),
            bead("c", BeadGroup::Ready),
        ]);
        assert_eq!(v.selected().unwrap().id, "b", "in progress comes first");
        v.move_by(1);
        assert_eq!(v.selected().unwrap().id, "a");
        v.move_by(10);
        assert_eq!(v.selected().unwrap().id, "c");
        v.move_by(-10);
        assert_eq!(v.selected().unwrap().id, "b");
        v.move_by(2);
        // the list comes again with c in progress now: still on c
        v.set_list(BeadList {
            beads: vec![
                bead("a", BeadGroup::Ready),
                bead("c", BeadGroup::InProgress),
            ],
            error: None,
            fetched_at: None,
        });
        assert_eq!(v.selected().unwrap().id, "c");
        // it went away: the nearest place
        v.move_by(1);
        v.set_list(BeadList {
            beads: vec![bead("c", BeadGroup::Ready)],
            error: None,
            fetched_at: None,
        });
        assert_eq!(v.selected().unwrap().id, "c");
        let mut empty = view(vec![]);
        empty.move_by(1);
        assert!(empty.selected().is_none() && empty.open().is_none());
    }

    #[test]
    fn the_list_page_keeps_the_selection_in_view() {
        let mut v = view(
            (0..6)
                .map(|i| bead(&format!("r{i}"), BeadGroup::Ready))
                .chain([bead("p", BeadGroup::InProgress)])
                .collect(),
        );
        let ids = |page: ListPage| -> Vec<String> {
            let ListPage::Rows(rows) = page else {
                panic!("{page:?}")
            };
            rows.iter()
                .map(|r| match r {
                    ListRow::Header(h, _) => h.clone(),
                    ListRow::Bead { bead, selected } => {
                        format!("{}{}", bead.id, if *selected { "*" } else { "" })
                    }
                })
                .collect()
        };
        assert_eq!(ids(v.list_page(3)), ["In progress (1)", "p*", "Ready (6)"]);
        v.move_by(3);
        assert_eq!(ids(v.list_page(3)), ["r0", "r1", "r2*"]);
        v.move_by(-2);
        assert_eq!(
            ids(v.list_page(3)),
            ["Ready (6)", "r0*", "r1"],
            "with its header"
        );
        assert_eq!(v.page(), 2);
    }

    #[test]
    fn messages_instead_of_a_list() {
        let mut v = BeadsView::default();
        assert_eq!(
            v.list_page(5),
            ListPage::Message(vec![("Reading beads...".into(), style::DIM)])
        );
        assert_eq!(v.status().0, "Reading beads...");
        v.set_list(BeadList {
            error: Some(BeadList::NO_DATABASE.into()),
            ..Default::default()
        });
        assert!(v.no_database());
        let ListPage::Message(lines) = v.list_page(5) else {
            panic!()
        };
        assert_eq!(lines[0].0, "No beads database here.");
        assert!(lines[1].0.contains("`bd init`"), "{lines:?}");
        assert_eq!(v.status(), ("No beads database".into(), style::DIM));
        v.set_list(BeadList {
            error: Some("bd not installed".into()),
            ..Default::default()
        });
        assert_eq!(
            v.list_page(5),
            ListPage::Message(vec![("bd not installed".into(), Style::Error.color())])
        );
        assert_eq!(v.status().1, Style::Error.color());
        v.set_list(BeadList::default());
        assert_eq!(
            v.list_page(5),
            ListPage::Message(vec![(EMPTY.into(), style::DIM)])
        );
        assert_eq!(v.status().0, "0 open beads");
    }

    #[test]
    fn opens_a_bead_and_takes_only_its_own_detail() {
        let mut v = view(vec![bead("a", BeadGroup::Ready)]);
        assert_eq!(v.open().as_deref(), Some("a"));
        let det = v.detail.as_ref().unwrap();
        assert_eq!((det.title.as_str(), det.data.is_none()), ("a title", true));
        assert_eq!(
            v.detail_page(300.0, 14.0, 5, &mono),
            Some(DetailPage::Reading("a  a title".into()))
        );
        v.set_detail(BeadDetail {
            id: "other".into(),
            ..Default::default()
        });
        assert!(v.detail.as_ref().unwrap().data.is_none());
        v.set_detail(BeadDetail {
            id: "a".into(),
            title: "A, fuller".into(),
            description: "one two three four five six seven eight nine ten".into(),
            ..Default::default()
        });
        let det = v.detail.as_ref().unwrap();
        assert_eq!(
            (det.title.as_str(), det.data.is_some()),
            ("A, fuller", true)
        );
        assert!(v.hint().starts_with("c  work on it"));
        // body lines wrap 14 narrower; what doesn't fit is below
        let Some(DetailPage::Lines { lines, below }) = v.detail_page(160.0, 14.0, 4, &mono) else {
            panic!()
        };
        let texts: Vec<&str> = lines.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, ["a  A, fuller", "   P0   ", "", "Description"]);
        assert_eq!(below, 4);
        v.scroll_detail(100);
        let Some(DetailPage::Lines { lines, below }) = v.detail_page(160.0, 14.0, 4, &mono) else {
            panic!()
        };
        assert_eq!(lines[0].1, "one two three");
        assert_eq!(below, 0);
        v.close_detail();
        assert!(v.detail_page(160.0, 14.0, 4, &mono).is_none());
    }

    #[test]
    fn detail_sections() {
        let d = BeadDetail {
            id: "demo-1".into(),
            title: "Sparkles".into(),
            status: "in_progress".into(),
            priority: 1,
            issue_type: "feature".into(),
            assignee: Some("tester".into()),
            description: "Make gems sparkle.".into(),
            design: String::new(),
            acceptance: "- sparkles\n- no lag\n".into(),
            notes: "  ".into(),
            dependencies: vec![BeadDep {
                id: "demo-0".into(),
                title: "Gems".into(),
                status: "closed".into(),
                kind: "blocks".into(),
            }],
            dependents: vec![],
            error: None,
        };
        let lines = detail_lines(&d);
        let texts: Vec<&str> = lines.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            texts,
            [
                "demo-1  Sparkles",
                "in_progress   P1   feature   tester",
                "",
                "Description",
                "Make gems sparkle.",
                "",
                "Acceptance criteria",
                "- sparkles\n- no lag",
                "",
                "Depends on",
                "demo-0  closed  Gems  (blocks)",
            ]
        );
        assert_eq!(lines[3].0, Style::Heading);
        let failed = BeadDetail {
            id: "x".into(),
            error: Some("bd not installed".into()),
            ..Default::default()
        };
        assert_eq!(
            detail_lines(&failed),
            [
                (Style::Title, "x  ".into()),
                (Style::Error, "bd not installed".into())
            ]
        );
        assert_eq!(priority_color(0), rgb(255, 110, 100));
        assert_eq!(title_color(&bead("z", BeadGroup::Closed)), style::DIM);
    }
}
