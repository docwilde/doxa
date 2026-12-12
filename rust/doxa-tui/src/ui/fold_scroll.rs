//! Keep a fold's own line on screen when it opens or closes.
//!
//! Panes measure their scroll position from the end of the transcript, so a
//! long fold that opens pushes its header far above the view.
use super::{transcript_tools::FoldKey, App};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum FoldScroll {
    #[default]
    Idle,
    /// A fold was toggled. `rows` is the transcript's length before that.
    Toggled { pane: usize, id: String, key: FoldKey, rows: usize, opens: bool },
    /// The position the last paint chose, not yet written to the pane.
    Settled { pane: usize, scroll: usize },
}

/// The scroll position after a fold at `line` changed the transcript from
/// `before` to `after` rows. Unchanged while that keeps the line in view, so a
/// pane that follows the end goes on following it.
pub(super) fn after_toggle(line: usize, before: usize, after: usize, viewport: usize, scroll: usize, opens: bool) -> usize {
    let top = |rows: usize| rows.saturating_sub(viewport) - scroll.min(rows.saturating_sub(viewport));
    let last = after.saturating_sub(viewport);
    if (top(after)..top(after) + viewport).contains(&line) { return scroll; }
    // An opened fold starts at the top, to show as much as fits. A closed one
    // leaves the rows above it where they were.
    last - if opens { line } else { top(before) }.min(last)
}

impl App {
    pub(super) fn note_fold_toggle(&mut self, id: &str, key: &FoldKey, opens: bool) {
        let pane = self.active_group;
        let rows = self.rendered_transcripts.borrow().iter().find(|entry| entry.pane == pane && entry.id == id).map(|entry| entry.lines.len());
        if let Some(rows) = rows {
            *self.fold_scroll.borrow_mut() = FoldScroll::Toggled { pane, id: id.to_owned(), key: key.clone(), rows, opens };
        }
    }

    /// Where to paint pane `pane`: its own position, or the corrected one for
    /// the first paint after a toggle. `extra` is the activity row, if any.
    pub(super) fn painted_scroll(&self, pane: usize, id: &str, rendered: &super::RenderedTranscript, viewport: usize, extra: usize) -> usize {
        let scroll = self.groups[pane].scroll;
        let mut state = self.fold_scroll.borrow_mut();
        match &*state {
            FoldScroll::Toggled { pane: owner, id: tab, key, rows, opens } if *owner == pane && tab == id => {
                let line = rendered.sections.iter().find(|section| section.index == *key).map(|section| section.line);
                let scroll = line.map_or(scroll, |line|
                    after_toggle(line, rows + extra, rendered.lines.len() + extra, viewport, scroll, *opens));
                *state = FoldScroll::Settled { pane, scroll };
                scroll
            }
            FoldScroll::Settled { pane: owner, scroll } if *owner == pane => *scroll,
            _ => scroll,
        }
    }

    /// Painting cannot change the pane, so the next event does.
    pub(super) fn commit_fold_scroll(&mut self) {
        if let FoldScroll::Settled { pane, scroll } = *self.fold_scroll.borrow() {
            if let Some(group) = self.groups.get_mut(pane) { group.scroll = scroll; }
        }
        self.fold_scroll.borrow_mut().settle();
    }
}

impl FoldScroll {
    fn settle(&mut self) { if matches!(self, Self::Settled { .. }) { *self = Self::Idle; } }
}

#[cfg(test)]
mod tests {
    use super::super::{DaemonUpdate, Focus, Session};
    use super::*;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn the_toggled_line_stays_in_view() {
        let shown = |line, before, after, scroll, opens| {
            let scroll = after_toggle(line, before, after, 20, scroll, opens);
            let top = after.saturating_sub(20).saturating_sub(scroll);
            (scroll, line.checked_sub(top).filter(|row| *row < 20))
        };
        assert_eq!(shown(95, 100, 103, 0, true), (0, Some(12)), "a small fold at the end keeps following");
        assert_eq!(shown(95, 100, 400, 0, true), (285, Some(0)), "a long one starts at the top");
        assert_eq!(shown(95, 400, 100, 285, false), (0, Some(15)), "and closing it returns to the end");
        assert_eq!(shown(45, 500, 200, 440, false), (140, Some(5)), "the rows above a closed fold stay put");
        assert_eq!(shown(3, 8, 10, 0, true), (0, Some(3)), "a short transcript never scrolls");
        for line in 0..60 { for grown in [0, 1, 19, 20, 21, 300] { for scroll in [0, 7, 40, 999] { for opens in [true, false] {
            let (before, after) = if opens { (60, 60 + grown) } else { (60 + grown, 60) };
            let top = |rows: usize| (rows - 20) - scroll.min(rows - 20);
            if !(top(before)..top(before) + 20).contains(&line) { continue; }
            assert!(shown(line, before, after, scroll, opens).1.is_some(),
                "line {line}, {before} to {after} rows, scroll {scroll}");
        } } } }
    }

    #[test]
    fn opening_a_long_result_shows_its_start_by_mouse_and_keyboard() {
        let mut app = App::default();
        app.preferences.set_for_test("nerd_font", "0");
        app.handle(Event::Resize(100, 30));
        let long = (1..=300).map(|row| format!("row {row}.")).collect::<Vec<_>>().join("\n");
        for (kind, data) in [("tool_call", serde_json::json!({"id":"a","name":"Bash","input":"go"})),
            ("tool_result", serde_json::json!({"id":"a","name":"Bash","result_summary":long}))] { app.tool_cards.record("s", kind, &data); }
        let talk = (1..=40).map(|line| format!("Line {line} of the answer.")).collect::<Vec<_>>().join("\n\n");
        app.apply_update(DaemonUpdate::Upsert(Session { id: "s".into(), title: "s".into(), collection: "c".into(), status: "Ready".into(),
            transcript: format!("**You:**\n\nhello\n\n**Assistant:**\n\n{talk}\n\nTool: Bash started{}\"a\"", super::super::transcript_tools::TOOL_ID_PREFIX) }));
        app.groups[0].tabs = vec!["s".into()];
        let screen = |app: &App| -> Vec<String> {
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..30).map(|y| (0..100).map(|x| buffer[(x, y)].symbol()).collect()).collect()
        };
        let find = |app: &App, text: &str| screen(app).iter().position(|line| line.contains(text));
        let click = |app: &mut App, text: &str| {
            let row = find(app, text).unwrap_or_else(|| panic!("{text}\n{:#?}", screen(app))) as u16;
            let column = screen(app)[usize::from(row)].find(text).unwrap() as u16;
            app.handle(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE }));
        };
        click(&mut app, "1 tool call");
        click(&mut app, "> Bash");
        assert!(find(&app, "row 1.").is_none());
        click(&mut app, "Result · 300 lines");
        for _ in 0..2 {
            assert!(find(&app, "v Result · 300 lines").is_some() && find(&app, "row 1.").is_some() && find(&app, "row 300.").is_none(), "{:#?}", screen(&app));
        }
        app.handle(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert!(find(&app, "row 1.").is_some(), "scrolling goes on from there");
        assert_eq!(app.focus, Focus::Transcript);
        app.handle(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
        screen(&app);
        app.handle(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(find(&app, "> Result · 300 lines").is_some() && find(&app, "row 1.").is_none(), "{:#?}", screen(&app));
        app.handle(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(find(&app, "v Result · 300 lines").is_some() && find(&app, "row 1.").is_some(), "{:#?}", screen(&app));
    }
}
