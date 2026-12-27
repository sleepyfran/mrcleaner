//! The interactive checklist. It only changes which candidates are ticked.

use std::io;
use std::path::Path;
use std::time::SystemTime;

use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use crate::model::{Action, Candidate, Category};
use crate::report::{age, short, size, total};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Group(Category),
    Item(usize),
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Stay,
    Accept,
    Cancel,
}

struct Picker<'a> {
    items: &'a mut [Candidate],
    suggested: Vec<bool>,
    rows: Vec<Row>,
    list: ListState,
    home: &'a Path,
    now: SystemTime,
}

/// Lets the user change the ticks. Returns false if they cancelled.
pub fn pick(items: &mut [Candidate], home: &Path, now: SystemTime) -> io::Result<bool> {
    let mut picker = Picker::new(items, home, now);
    let mut terminal = ratatui::try_init()?;
    let result = loop {
        if let Err(e) = terminal.draw(|f| picker.draw(f)) {
            break Err(e);
        }
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => match picker.key(key) {
                Step::Stay => {}
                Step::Accept => break Ok(true),
                Step::Cancel => break Ok(false),
            },
            Ok(_) => {}
            Err(e) => break Err(e),
        }
    };
    ratatui::restore();
    result
}

impl<'a> Picker<'a> {
    /// Sorts `items` by group, then size.
    fn new(items: &'a mut [Candidate], home: &'a Path, now: SystemTime) -> Picker<'a> {
        items.sort_by(|a, b| (a.category, b.bytes, &a.path).cmp(&(b.category, a.bytes, &b.path)));
        let mut rows = Vec::new();
        for (i, c) in items.iter().enumerate() {
            if i == 0 || items[i - 1].category != c.category {
                rows.push(Row::Group(c.category));
            }
            rows.push(Row::Item(i));
        }
        Picker {
            suggested: items.iter().map(|c| c.selected).collect(),
            items,
            rows,
            list: ListState::default().with_selected(Some(0)),
            home,
            now,
        }
    }

    fn current(&self) -> Option<Row> {
        self.rows.get(self.list.selected()?).copied()
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        let at = self.list.selected().unwrap_or(0);
        self.list
            .select(Some(at.saturating_add_signed(delta).min(last)));
    }

    fn toggle(&mut self) {
        match self.current() {
            Some(Row::Item(i)) => self.items[i].selected ^= true,
            // Clears the group, or brings back its suggestions. It never ticks
            // everything, since that would include the risky items.
            Some(Row::Group(category)) => {
                let any = self
                    .items
                    .iter()
                    .any(|c| c.category == category && c.selected);
                for (c, suggested) in self.items.iter_mut().zip(&self.suggested) {
                    if c.category == category {
                        c.selected = !any && *suggested;
                    }
                }
            }
            None => {}
        }
    }

    fn key(&mut self, key: KeyEvent) -> Step {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Step::Cancel;
            }
            KeyCode::Char('q') | KeyCode::Esc => return Step::Cancel,
            KeyCode::Enter => return Step::Accept,
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::PageDown => self.move_by(10),
            KeyCode::Home | KeyCode::Char('g') => self.move_by(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => self.move_by(isize::MAX),
            KeyCode::Char(' ') => self.toggle(),
            _ => {}
        }
        Step::Stay
    }

    fn row(&self, row: Row) -> Line<'static> {
        match row {
            Row::Group(category) => {
                let group = || self.items.iter().filter(|c| c.category == category);
                Line::styled(
                    format!(
                        "{} - {} of {}",
                        category.title(),
                        size(total(group().filter(|c| c.selected))),
                        size(total(group()))
                    ),
                    Style::new().add_modifier(Modifier::BOLD),
                )
            }
            Row::Item(i) => {
                let c = &self.items[i];
                let mark = if c.selected { "x" } else { " " };
                let mut spans = vec![Span::raw(format!(
                    "  [{mark}] {:>8} {:>6}  {}  ",
                    size(c.bytes),
                    age(c.last_used, self.now),
                    c.label
                ))];
                if !c.notes.is_empty() {
                    spans.push(Span::styled("! ", Style::new().fg(Color::Yellow)));
                }
                spans.push(Span::styled(
                    short(&c.path, self.home),
                    Style::new().add_modifier(Modifier::DIM),
                ));
                Line::from(spans)
            }
        }
    }

    fn details(&self) -> Vec<Line<'static>> {
        let Some(Row::Item(i)) = self.current() else {
            return vec![Line::raw(
                "Space clears this group, or restores its suggested ticks.",
            )];
        };
        let c = &self.items[i];
        let how = match c.action {
            Action::Trash => "Moves to the Trash",
            _ => "Deletes permanently",
        };
        let mut lines = vec![
            Line::raw(short(&c.path, self.home)),
            Line::raw(format!("{how}. To get it back: {}.", c.cost)),
        ];
        lines.extend(
            c.notes
                .iter()
                .map(|n| Line::styled(format!("! {n}"), Style::new().fg(Color::Yellow))),
        );
        lines
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [top, middle, bottom] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(7),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let ticked = || self.items.iter().filter(|c| c.selected);
        let title = format!(
            " {} ticked, up to {} ",
            ticked().count(),
            size(total(ticked()))
        );
        let rows: Vec<ListItem> = self
            .rows
            .iter()
            .map(|r| ListItem::new(self.row(*r)))
            .collect();
        let list = List::new(rows)
            .block(Block::bordered().title(title))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        let details = Paragraph::new(self.details())
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Details "));
        frame.render_stateful_widget(list, top, &mut self.list);
        frame.render_widget(details, middle);
        frame.render_widget(
            "Up/Down move   Space tick   Enter review and confirm   q cancel",
            bottom,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn item(category: Category, bytes: u64, selected: bool) -> Candidate {
        Candidate {
            category,
            label: format!("item{bytes}"),
            path: format!("/Users/me/{bytes}").into(),
            selected,
            bytes,
            last_used: None,
            cost: "rebuild",
            notes: vec!["careful".into()],
            action: Action::Trash,
            identity: None,
            in_use: false,
        }
    }

    fn press(p: &mut Picker, code: KeyCode) -> Step {
        p.key(KeyEvent::from(code))
    }

    #[test]
    fn toggles_items_and_groups() {
        let mut items = vec![
            item(Category::PackageCache, 1, false),
            item(Category::PackageCache, 2, true),
            item(Category::Project, 3, true),
        ];
        let mut p = Picker::new(&mut items, Path::new("/Users/me"), SystemTime::now());
        let ticks = |p: &Picker| p.items.iter().map(|c| c.selected).collect::<Vec<_>>();
        assert_eq!(ticks(&p), [true, true, false]);

        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(ticks(&p), [false, true, false]);

        press(&mut p, KeyCode::Down);
        assert_eq!(p.current(), Some(Row::Group(Category::PackageCache)));
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(ticks(&p), [false, false, false]);
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(ticks(&p), [false, true, false], "only suggestions return");
    }

    #[test]
    fn stays_in_bounds_and_exits() {
        let mut items = vec![item(Category::Project, 1, true)];
        let mut p = Picker::new(&mut items, Path::new("/"), SystemTime::now());
        press(&mut p, KeyCode::Up);
        assert_eq!(p.list.selected(), Some(0));
        press(&mut p, KeyCode::End);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.list.selected(), Some(1));
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Accept);
        assert_eq!(press(&mut p, KeyCode::Esc), Step::Cancel);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(p.key(ctrl_c), Step::Cancel);
    }

    #[test]
    fn shows_how_the_current_item_is_removed() {
        let mut items = vec![item(Category::Project, 5_000_000, true)];
        let mut p = Picker::new(&mut items, Path::new("/Users/me"), SystemTime::now());
        press(&mut p, KeyCode::Down);
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| p.draw(f)).unwrap();
        let text = t.backend().to_string();
        for part in [
            "1 ticked, up to 5 MB",
            "[x]",
            "Moves to the Trash",
            "! careful",
        ] {
            assert!(text.contains(part), "{part} missing:\n{text}");
        }
    }
}
