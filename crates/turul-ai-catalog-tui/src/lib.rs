#![doc = include_str!("../README.md")]
#![warn(missing_docs)]

use std::fmt;
use std::io::{self, IsTerminal};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use turul_ai_catalog::canonical::CanonicalError;
use turul_ai_catalog::json::{self, Json};
use turul_ai_catalog::model::ArtifactSource;
use turul_ai_catalog_client::{Child, DisplayText, EntryRow, ResolvedCatalog, SkipReason};

const DETAIL_HEIGHT: u16 = 12;
/// A string longer than this many characters is shortened in the formatted artifact view.
const LONG_STRING: usize = 120;
/// How many leading characters of a shortened string stay visible.
const KEPT: usize = 60;

/// What the session does after a key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Action {
    /// Keep the session running.
    Continue,
    /// End the session.
    Quit,
    /// Open the selected entry's artifact: the session retrieves it and passes the result to
    /// [`ViewState::show`].
    Open,
}

/// How an opened artifact's bytes compare with its entry's `digest`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Integrity {
    /// The bytes hash to the entry's digest.
    Matches,
    /// The bytes were not compared; carries why (for example, the entry has no digest).
    Unchecked(String),
    /// The comparison failed; carries why (for example, a digest mismatch).
    Failed(String),
}

/// What the entry's trust manifests came to when the artifact was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Signature {
    /// The entry has no trust manifest.
    Unsigned,
    /// An accepted signature covers the entry release: its identifier, type, version and digest.
    Endorsed {
        /// The signer's DID.
        signer: String,
        /// Whether the signer is the entry's `urn:air` publisher.
        publisher: bool,
    },
    /// No signature can be relied on; carries why.
    NotRelied(String),
}

/// The result of opening an entry's artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Opened {
    /// The artifact bytes and how they compare with the entry's digest.
    Artifact {
        /// The bytes as retrieved.
        body: Vec<u8>,
        /// The digest comparison.
        integrity: Integrity,
        /// What the entry's trust manifests came to.
        signature: Signature,
    },
    /// The artifact could not be retrieved; carries why.
    Failed(String),
}

/// Holds the selection over every entry row of the tree, in the order [`render`] draws them,
/// and the artifact shown in place of the list, if any.
#[derive(Clone, Debug, Default)]
pub struct ViewState {
    selected: usize,
    opened: Option<Shown>,
}

/// An artifact shown in place of the list: how far it is scrolled, and whether its exact text
/// or its formatted JSON is drawn.
#[derive(Clone, Debug)]
struct Shown {
    opened: Opened,
    scroll: u16,
    raw: bool,
}

impl ViewState {
    /// Creates a state with the first entry selected.
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies a key press and returns what the session does next.
    ///
    /// In the list, Up/Down and `k`/`j` move the selection within bounds, Enter gives
    /// [`Action::Open`] when there is an entry, and `q`, Esc and Ctrl-C quit. While an artifact is
    /// shown, Up/Down and `k`/`j` scroll it, Esc returns to the list, and `q` and Ctrl-C quit.
    /// Every other key changes nothing.
    pub fn on_key(&mut self, key: KeyEvent, catalog: &ResolvedCatalog) -> Action {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Action::Quit;
        }
        if let Some(shown) = &mut self.opened {
            match key.code {
                KeyCode::Char('q') => return Action::Quit,
                KeyCode::Esc => self.opened = None,
                KeyCode::Char('r') => {
                    shown.raw = !shown.raw;
                    shown.scroll = 0;
                }
                KeyCode::Up | KeyCode::Char('k') => shown.scroll = shown.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    let lines = body_lines(&shown.opened, shown.raw).len();
                    let last = u16::try_from(lines.saturating_sub(1)).unwrap_or(u16::MAX);
                    shown.scroll = (shown.scroll + 1).min(last);
                }
                _ => {}
            }
            return Action::Continue;
        }
        match key.code {
            KeyCode::Enter if count_rows(catalog) > 0 => Action::Open,
            KeyCode::Char('q') | KeyCode::Esc => Action::Quit,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                Action::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let last = count_rows(catalog).saturating_sub(1);
                self.selected = (self.selected + 1).min(last);
                Action::Continue
            }
            _ => Action::Continue,
        }
    }

    /// Returns the selected entry row and the catalog node that holds it.
    pub fn selected<'a>(
        &self,
        catalog: &'a ResolvedCatalog,
    ) -> Option<(&'a ResolvedCatalog, &'a EntryRow)> {
        nth_row(catalog, &mut self.selected.clone())
    }

    /// Shows `opened` in place of the list, scrolled to its top and formatted, until Esc.
    pub fn show(&mut self, opened: Opened) {
        self.opened = Some(Shown {
            opened,
            scroll: 0,
            raw: false,
        });
    }
}

fn nth_row<'a>(
    node: &'a ResolvedCatalog,
    n: &mut usize,
) -> Option<(&'a ResolvedCatalog, &'a EntryRow)> {
    if let Some(row) = node.rows.get(*n) {
        return Some((node, row));
    }
    *n -= node.rows.len();
    node.children.iter().find_map(|nested| match &nested.child {
        Child::Catalog(c) => nth_row(c, n),
        _ => None,
    })
}

/// The artifact body as display lines. Formatted (the default): a JSON body is drawn indented,
/// one member or element per line, with strings longer than `LONG_STRING` characters shortened
/// and their length named. Raw, or a body that is not JSON: its UTF-8 text (invalid sequences as
/// U+FFFD), split at line breaks. Every document-derived string goes through `DisplayText`.
fn body_lines(opened: &Opened, raw: bool) -> Vec<Line<'static>> {
    let Opened::Artifact { body, .. } = opened else {
        return Vec::new();
    };
    if !raw && let Ok(value) = json::read(body) {
        let mut out = Vec::new();
        formatted(&value, 0, Vec::new(), false, &mut out);
        return out;
    }
    String::from_utf8_lossy(body)
        .lines()
        .map(|l| Line::raw(shown(l)))
        .collect()
}

fn key_style() -> Style {
    Style::new().fg(Color::Cyan)
}

fn quoted(text: &str) -> String {
    shown(&format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn scalar(value: &Json) -> Vec<Span<'static>> {
    match value {
        Json::String(text) => {
            let count = text.chars().count();
            if count > LONG_STRING {
                let kept: String = text.chars().take(KEPT).collect();
                vec![
                    Span::styled(quoted(&format!("{kept}…")), Style::new().fg(Color::Green)),
                    Span::styled(
                        format!(" ({count} characters; r shows all)"),
                        Style::new().add_modifier(Modifier::DIM),
                    ),
                ]
            } else {
                vec![Span::styled(quoted(text), Style::new().fg(Color::Green))]
            }
        }
        Json::Number(n) => vec![Span::styled(
            shown(n.as_str()),
            Style::new().fg(Color::Yellow),
        )],
        Json::Bool(b) => vec![Span::styled(b.to_string(), Style::new().fg(Color::Magenta))],
        Json::Null => vec![Span::styled("null", Style::new().fg(Color::Magenta))],
        Json::Array(_) | Json::Object(_) => Vec::new(),
    }
}

/// Appends `value` as indented lines: `prefix` (a member name) leads its first line, and a comma
/// follows its last when `comma`.
fn formatted(
    value: &Json,
    depth: usize,
    prefix: Vec<Span<'static>>,
    comma: bool,
    out: &mut Vec<Line<'static>>,
) {
    let pad = Span::raw("  ".repeat(depth));
    let tail = if comma { "," } else { "" };
    let line = |mut spans: Vec<Span<'static>>, end: String| {
        let mut all = vec![pad.clone()];
        all.append(&mut prefix.clone());
        all.append(&mut spans);
        all.push(Span::raw(end));
        Line::from(all)
    };
    match value {
        Json::Array(items) if !items.is_empty() => {
            out.push(line(Vec::new(), "[".into()));
            for (i, item) in items.iter().enumerate() {
                formatted(item, depth + 1, Vec::new(), i + 1 < items.len(), out);
            }
            out.push(Line::from(vec![pad.clone(), Span::raw(format!("]{tail}"))]));
        }
        Json::Object(members) if !members.is_empty() => {
            out.push(line(Vec::new(), "{".into()));
            let last = members.len();
            for (i, (name, member)) in members.iter().enumerate() {
                let key = vec![Span::styled(quoted(name), key_style()), Span::raw(": ")];
                formatted(member, depth + 1, key, i + 1 < last, out);
            }
            out.push(Line::from(vec![
                pad.clone(),
                Span::raw(format!("}}{tail}")),
            ]));
        }
        Json::Array(_) => out.push(line(Vec::new(), format!("[]{tail}"))),
        Json::Object(_) => out.push(line(Vec::new(), format!("{{}}{tail}"))),
        _ => out.push(line(scalar(value), tail.to_string())),
    }
}

fn artifact_header(
    selected: Option<(&ResolvedCatalog, &EntryRow)>,
    opened: &Opened,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some((node, row)) = selected {
        let entry = &node.document.entries[row.index];
        lines.push(Line::raw(format!(
            "identifier: {}",
            shown(entry.identifier.as_str())
        )));
        if let ArtifactSource::Url(u) = &entry.source {
            lines.push(Line::raw(format!("url: {}", shown(u))));
        }
    }
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let Opened::Artifact {
        integrity,
        signature,
        ..
    } = opened
    else {
        if let Opened::Failed(why) = opened {
            lines.push(Line::styled(format!("not opened: {}", shown(why)), bold));
        }
        return lines;
    };
    // A signature is relied on only for the bytes shown: they must match the digest it covers.
    let endorsed = match (integrity, signature) {
        (Integrity::Matches, Signature::Endorsed { signer, publisher }) => {
            Some((signer, *publisher))
        }
        _ => None,
    };
    lines.push(Line::styled(
        match integrity {
            Integrity::Matches if endorsed.is_some() => "digest matches".to_string(),
            Integrity::Matches => "digest matches (source not authenticated)".to_string(),
            Integrity::Unchecked(why) => format!("digest not checked: {}", shown(why)),
            Integrity::Failed(why) => format!("digest check failed: {}", shown(why)),
        },
        bold,
    ));
    lines.push(Line::styled(
        match (endorsed, signature) {
            (Some((signer, true)), _) => {
                format!("signed by {}, the entry's publisher", shown(signer))
            }
            (Some((signer, false)), _) => {
                format!("signed by {}, not the entry's publisher", shown(signer))
            }
            (None, Signature::Endorsed { .. }) => {
                "signature not relied on: the artifact shown does not match the digest".to_string()
            }
            (None, Signature::NotRelied(why)) => {
                format!("signature not relied on: {}", shown(why))
            }
            (None, _) => "not signed".to_string(),
        },
        bold,
    ));
    lines
}

fn count_rows(node: &ResolvedCatalog) -> usize {
    node.rows.len()
        + node
            .children
            .iter()
            .map(|n| match &n.child {
                Child::Catalog(c) => count_rows(c),
                _ => 0,
            })
            .sum::<usize>()
}

struct Drawn<'a> {
    lines: Vec<Line<'a>>,
    selected_line: usize,
    detail: Option<(&'a ResolvedCatalog, &'a EntryRow)>,
    next_row: usize,
}

fn skip_label(reason: &SkipReason) -> &'static str {
    match reason {
        SkipReason::Budget => "budget",
        SkipReason::Depth => "depth",
        SkipReason::Cycle => "cycle",
        SkipReason::Unresolvable => "unresolvable",
        SkipReason::Fetch(_) => "fetch",
        _ => "other",
    }
}

fn shown(text: &str) -> String {
    DisplayText::new(text).to_string()
}

fn draw_node<'a>(node: &'a ResolvedCatalog, depth: usize, selected: usize, out: &mut Drawn<'a>) {
    let pad = "  ".repeat(depth);
    let source = node.base.as_deref().map_or("file".to_string(), shown);
    let host = node.document.host.as_ref().map_or(String::new(), |h| {
        format!("  host: {}", shown(&h.display_name))
    });
    out.lines.push(Line::styled(
        format!(
            "{pad}catalog {source}{host}  conformance: {:?}",
            node.report.conformance()
        ),
        Style::new().add_modifier(Modifier::BOLD),
    ));
    for row in &node.rows {
        let version = row
            .version
            .as_deref()
            .map_or(String::new(), |v| format!("  {}", shown(v)));
        let is_selected = out.next_row == selected;
        let marker = if is_selected { ">" } else { " " };
        let style = if is_selected {
            out.selected_line = out.lines.len();
            out.detail = Some((node, row));
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        out.lines.push(Line::styled(
            format!("{pad}{marker} {}{version}", shown(&row.name)),
            style,
        ));
        out.next_row += 1;
    }
    for nested in &node.children {
        if let Child::Skipped { url, reason } = &nested.child {
            let cause = match reason {
                SkipReason::Fetch(e) => format!(": {}", shown(&e.to_string())),
                _ => String::new(),
            };
            out.lines.push(Line::raw(format!(
                "{pad}  skipped {} {}{cause}",
                skip_label(reason),
                shown(url)
            )));
        }
    }
    for w in &node.warnings {
        out.lines.push(Line::raw(format!(
            "{pad}  warning {}: {}",
            w.code(),
            shown(&w.to_string())
        )));
    }
    for d in node.report.diagnostics() {
        out.lines.push(Line::raw(format!(
            "{pad}  {} {} {}",
            format!("{:?}", d.severity).to_lowercase(),
            d.code,
            shown(&d.path.to_string())
        )));
    }
    for nested in &node.children {
        if let Child::Catalog(c) = &nested.child {
            draw_node(c, depth + 1, selected, out);
        }
    }
}

fn detail_lines(node: &ResolvedCatalog, row: &EntryRow) -> Vec<Line<'static>> {
    let entry = &node.document.entries[row.index];
    let none = || "-".to_string();
    let mut lines = vec![
        Line::raw(format!("identifier: {}", shown(entry.identifier.as_str()))),
        Line::raw(format!("type: {}", shown(entry.artifact_type.as_str()))),
        Line::raw(format!(
            "version: {}",
            row.version.as_deref().map_or_else(none, shown)
        )),
        Line::raw(format!("display name: {}", shown(&row.name))),
        Line::raw(format!(
            "description: {}",
            row.description.as_deref().map_or_else(none, shown)
        )),
    ];
    lines.push(match &entry.source {
        ArtifactSource::Url(u) => Line::raw(format!("url: {}", shown(u))),
        ArtifactSource::Data(j) => match j.to_canonical_vec() {
            Ok(bytes) => Line::raw(format!("data: {}", shown(&String::from_utf8_lossy(&bytes)))),
            Err(CanonicalError::NotIJson { pointer }) => Line::raw(format!(
                "data not shown: not I-JSON at {}",
                shown(&pointer.to_string())
            )),
            Err(e) => Line::raw(format!("data not shown: {}", shown(&e.to_string()))),
        },
    });
    lines.push(Line::raw(format!(
        "trust manifests (not verified): {}",
        entry.trust_manifests.as_ref().map_or(0, Vec::len)
    )));
    lines
}

/// Draws the whole tree and the selected entry's detail into `frame`, or, while an artifact is
/// shown, that artifact: the entry's identifier and `url`, how it compares with the digest, and
/// its text.
///
/// Reads only its arguments: the same catalog and state always draw the same buffer.
pub fn render(catalog: &ResolvedCatalog, state: &ViewState, frame: &mut Frame) {
    if let Some(view) = &state.opened {
        // The header lines stay; the scroll moves the body.
        let header = artifact_header(state.selected(catalog), &view.opened);
        let [head_area, body_area] = Layout::vertical([
            Constraint::Length(u16::try_from(header.len()).unwrap_or(u16::MAX)),
            Constraint::Min(1),
        ])
        .areas(frame.area());
        let title = if view.raw {
            "artifact, exact text (Esc: back, r: formatted)"
        } else {
            "artifact (Esc: back, r: exact text)"
        };
        frame.render_widget(Paragraph::new(header), head_area);
        frame.render_widget(
            Paragraph::new(body_lines(&view.opened, view.raw))
                .wrap(Wrap { trim: false })
                .scroll((view.scroll, 0))
                .block(Block::bordered().title(title)),
            body_area,
        );
        return;
    }
    let mut out = Drawn {
        lines: Vec::new(),
        selected_line: 0,
        detail: None,
        next_row: 0,
    };
    draw_node(catalog, 0, state.selected, &mut out);

    let [list_area, detail_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(DETAIL_HEIGHT)])
            .areas(frame.area());
    let height = usize::from(list_area.height);
    let scroll = (out.selected_line + 1).saturating_sub(height);
    let scroll = u16::try_from(scroll).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(out.lines).scroll((scroll, 0)), list_area);

    let detail = out
        .detail
        .map_or_else(Vec::new, |(node, row)| detail_lines(node, row));
    frame.render_widget(
        Paragraph::new(detail).block(Block::bordered().title("entry")),
        detail_area,
    );
}

/// Describes why a terminal session did not run or failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum RunError {
    /// Stdin or stdout is not a terminal.
    NotATerminal,
    /// Reading events or drawing to the terminal failed.
    Io(io::Error),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::NotATerminal => f.write_str("stdin and stdout must both be terminals"),
            RunError::Io(_) => f.write_str("terminal error"),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RunError::Io(e) => Some(e),
            RunError::NotATerminal => None,
        }
    }
}

impl From<io::Error> for RunError {
    fn from(e: io::Error) -> Self {
        RunError::Io(e)
    }
}

/// Shows the catalog until a quit key, then restores the terminal. On Enter, `open` retrieves
/// the selected entry's artifact and its result is shown until Esc.
///
/// # Errors
///
/// Returns [`RunError::NotATerminal`], before touching the terminal, unless stdin and stdout are
/// both terminals. Returns [`RunError::Io`] if reading events or drawing fails.
pub fn run(
    catalog: ResolvedCatalog,
    open: impl FnMut(&ResolvedCatalog, &EntryRow) -> Opened,
) -> Result<(), RunError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(RunError::NotATerminal);
    }
    let mut terminal = ratatui::init();
    let result = session(&mut terminal, &catalog, open);
    ratatui::restore();
    result
}

fn session(
    terminal: &mut ratatui::DefaultTerminal,
    catalog: &ResolvedCatalog,
    mut open: impl FnMut(&ResolvedCatalog, &EntryRow) -> Opened,
) -> Result<(), RunError> {
    let mut state = ViewState::new();
    loop {
        terminal.draw(|f| render(catalog, &state, f))?;
        if let Event::Key(key) = crossterm::event::read()?
            && key.kind == KeyEventKind::Press
        {
            match state.on_key(key, catalog) {
                Action::Quit => return Ok(()),
                Action::Open => {
                    if let Some((node, row)) = state.selected(catalog) {
                        state.show(open(node, row));
                    }
                }
                Action::Continue => {}
            }
        }
    }
}
