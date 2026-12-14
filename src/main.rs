mod sessions;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use sessions::{Job, Live, Session};
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PROJECT_WIDTH: usize = 26;
const MODEL_WIDTH: usize = 16;

enum Action {
    BgResume {
        id: String,
        cwd: PathBuf,
    },
    Attach {
        short: String,
    },
    Foreground {
        id: String,
        cwd: PathBuf,
    },
    New {
        prompt: Option<String>,
        cwd: PathBuf,
        foreground: bool,
    },
}

struct Entry {
    session: Session,
    title: String,
    project: String,
    /// Titles and folder: fuzzy matched.
    short: String,
    short_lower: String,
    /// Prompts, PR links and id: substring matched only, since fuzzy matching long text hits almost any query.
    long_lower: String,
    /// Claude's replies, searched only with deep search on.
    chat_lower: String,
}

impl Entry {
    fn new(session: Session, job_name: Option<&str>) -> Self {
        let title = session.title(job_name);
        let project = session.cwd.as_deref().map(short_path).unwrap_or_default();
        let mut short = vec![title.as_str(), project.as_str()];
        short.extend(session.custom_title.as_deref());
        short.extend(session.agent_name.as_deref());
        short.extend(session.ai_title.as_deref());
        let short = short.join(" ");
        let short_lower = short.to_lowercase();
        let long_lower = format!(
            "{}\n{}\n{}\n{}",
            session.prompts,
            session.last_prompt.as_deref().unwrap_or(""),
            session.prs.join(" "),
            session.id
        )
        .to_lowercase();
        let chat_lower = session.chat.to_lowercase();
        Entry {
            session,
            title,
            project,
            short,
            short_lower,
            long_lower,
            chat_lower,
        }
    }
}

struct Query {
    pattern: Pattern,
    words: Vec<String>,
    deep: bool,
}

impl Query {
    fn new(query: &str, deep: bool) -> Self {
        Query {
            pattern: Pattern::parse(query, CaseMatching::Smart, Normalization::Smart),
            words: query_words(query),
            deep,
        }
    }

    /// (tier, fuzzy score), higher is better: exact words in title/folder, then in prompts/PRs/id, then
    /// (deep search) in Claude's replies, then fuzzy title/folder for typos. `None` filters the entry out.
    fn rank(&self, e: &Entry, matcher: &mut Matcher, buf: &mut Vec<char>) -> Option<(u8, u32)> {
        let found = |hay: &[&str]| {
            self.words
                .iter()
                .all(|w| hay.iter().any(|h| h.contains(w.as_str())))
        };
        if found(&[&e.short_lower]) {
            Some((4, 0))
        } else if found(&[&e.short_lower, &e.long_lower]) {
            Some((3, 0))
        } else if self.deep && found(&[&e.short_lower, &e.long_lower, &e.chat_lower]) {
            Some((2, 0))
        } else {
            self.pattern
                .score(Utf32Str::new(&e.short, buf), matcher)
                .map(|score| (1, score))
        }
    }
}

struct App {
    entries: Vec<Entry>,
    jobs: HashMap<String, Job>,
    live: Option<HashMap<String, Live>>,
    live_rx: mpsc::Receiver<HashMap<String, Live>>,
    query: String,
    deep: bool,
    group: bool,
    rows: Vec<usize>,
    state: ListState,
    list_area: Rect,
    deep_toggle_area: Rect,
    status: Option<String>,
    confirm: Option<String>,
    matcher: Matcher,
    cwd: PathBuf,
    now: u64,
}

fn main() {
    let jobs = sessions::load_jobs();
    let entries = sessions::load_sessions()
        .into_iter()
        .map(|session| {
            let job_name = jobs.get(&session.id).and_then(|j| j.name.as_deref());
            Entry::new(session, job_name)
        })
        .collect();

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(sessions::load_live());
    });

    let mut app = App {
        entries,
        jobs,
        live: None,
        live_rx: rx,
        query: String::new(),
        deep: false,
        group: false,
        rows: Vec::new(),
        state: ListState::default(),
        list_area: Rect::default(),
        deep_toggle_area: Rect::default(),
        status: None,
        confirm: None,
        matcher: Matcher::new(Config::DEFAULT),
        cwd: std::env::current_dir().unwrap_or_else(|_| sessions::home()),
        now: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    app.refilter();

    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let action = run(&mut terminal, &mut app);
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();

    if let Some(action) = action {
        launch(action);
    }
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Option<Action> {
    loop {
        if app.live.is_none()
            && let Ok(live) = app.live_rx.try_recv()
        {
            app.live = Some(live);
        }
        if terminal.draw(|f| draw(f, app)).is_err() {
            return None;
        }
        if !event::poll(Duration::from_millis(150)).unwrap_or(false) {
            continue;
        }
        match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                if let Some(outcome) = app.on_key(key) {
                    return outcome;
                }
            }
            Ok(Event::Mouse(m)) => match m.kind {
                MouseEventKind::ScrollDown => app.move_by(3),
                MouseEventKind::ScrollUp => app.move_by(-3),
                MouseEventKind::Down(MouseButton::Left)
                    if app.deep_toggle_area.contains((m.column, m.row).into()) =>
                {
                    app.toggle_deep();
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(row) = app.row_at(m.column, m.row) {
                        app.state.select(Some(row));
                        if let Some(action) = app.activate(false) {
                            return Some(action);
                        }
                    }
                }
                _ => {}
            },
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

impl App {
    /// `Some(None)` quits, `Some(Some(_))` launches.
    fn on_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Some(None),
            KeyCode::Char('c') if ctrl => return Some(None),
            KeyCode::Enter => return self.activate(false).map(Some),
            KeyCode::Char('f') if ctrl => return self.activate(true).map(Some),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Char('p') | KeyCode::Char('k') if ctrl => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('n') | KeyCode::Char('j') if ctrl => self.move_by(1),
            KeyCode::PageUp => self.move_by(-(self.page() as isize)),
            KeyCode::PageDown => self.move_by(self.page() as isize),
            KeyCode::Char('u') if ctrl => self.set_query(String::new()),
            KeyCode::Char('d') if ctrl => self.toggle_deep(),
            KeyCode::Char('g') if ctrl => self.toggle_group(),
            KeyCode::Char('w') if ctrl => {
                let trimmed = self.query.trim_end();
                let cut = trimmed.rfind(' ').map_or(0, |i| i + 1);
                self.set_query(trimmed[..cut].to_string());
            }
            KeyCode::Backspace => {
                let mut q = self.query.clone();
                q.pop();
                self.set_query(q);
            }
            KeyCode::Char(c) if !ctrl => {
                let mut q = self.query.clone();
                q.push(c);
                self.set_query(q);
            }
            _ => {}
        }
        None
    }

    fn set_query(&mut self, q: String) {
        if q != self.query {
            self.query = q;
            self.refilter();
        }
    }

    fn toggle_deep(&mut self) {
        self.deep = !self.deep;
        self.refilter();
    }

    fn toggle_group(&mut self) {
        self.group = !self.group;
        self.refilter();
    }

    fn refilter(&mut self) {
        self.status = None;
        self.confirm = None;
        if self.query.trim().is_empty() {
            self.rows = (0..self.entries.len()).collect();
        } else {
            let query = Query::new(&self.query, self.deep);
            let mut buf = Vec::new();
            let mut scored: Vec<(usize, (u8, u32))> = Vec::new();
            for (i, e) in self.entries.iter().enumerate() {
                if let Some(rank) = query.rank(e, &mut self.matcher, &mut buf) {
                    scored.push((i, rank));
                }
            }
            // Stable sort keeps newest-first within a tier.
            scored.sort_by_key(|&(_, rank)| std::cmp::Reverse(rank));
            self.rows = scored.into_iter().map(|(i, _)| i).collect();
        }
        if self.group {
            self.group_rows_by_model();
        }
        // Row 0 is "new session"; preselect the best match so Enter opens it.
        self.state
            .select(Some(if self.rows.is_empty() { 0 } else { 1 }));
        *self.state.offset_mut() = 0;
    }

    /// Groups ordered by their best row (newest, or best match), rows inside a group keep their order.
    fn group_rows_by_model(&mut self) {
        let mut groups: Vec<(Option<&str>, Vec<usize>)> = Vec::new();
        for &i in &self.rows {
            let model = self.entries[i].session.model.as_deref();
            match groups.iter_mut().find(|(m, _)| *m == model) {
                Some((_, rows)) => rows.push(i),
                None => groups.push((model, vec![i])),
            }
        }
        self.rows = groups.into_iter().flat_map(|(_, rows)| rows).collect();
    }

    fn row_count(&self) -> usize {
        self.rows.len() + 1
    }

    fn page(&self) -> usize {
        self.list_area.height.saturating_sub(2).max(1) as usize
    }

    fn move_by(&mut self, delta: isize) {
        let cur = self.state.selected().unwrap_or(0) as isize;
        let max = self.row_count() as isize - 1;
        self.state
            .select(Some((cur + delta).clamp(0, max) as usize));
        self.confirm = None;
    }

    fn row_at(&self, x: u16, y: u16) -> Option<usize> {
        let inner = self.list_area.inner(ratatui::layout::Margin::new(1, 1));
        if !inner.contains((x, y).into()) {
            return None;
        }
        let row = self.state.offset() + (y - inner.y) as usize;
        (row < self.row_count()).then_some(row)
    }

    fn selected_entry(&self) -> Option<&Entry> {
        let row = self.state.selected()?;
        row.checked_sub(1)
            .and_then(|r| self.rows.get(r))
            .map(|&i| &self.entries[i])
    }

    fn activate(&mut self, foreground: bool) -> Option<Action> {
        let Some(entry) = self.selected_entry() else {
            let prompt = Some(self.query.trim().to_string()).filter(|q| !q.is_empty());
            return Some(Action::New {
                prompt,
                cwd: self.cwd.clone(),
                foreground,
            });
        };
        let id = entry.session.id.clone();
        let recorded_cwd = entry.session.cwd.clone();
        // Without the running-session list the "already open" check below would silently pass.
        if self.live.is_none() {
            self.live = self.live_rx.recv_timeout(Duration::from_secs(5)).ok();
        }

        let Some(cwd) = recorded_cwd
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
        else {
            self.status = Some(format!(
                "Folder {} no longer exists; claude can only resume a session from the folder it started in",
                recorded_cwd.as_deref().unwrap_or("(unknown)")
            ));
            return None;
        };

        if let Some(Live::Interactive { pid }) = self.live.as_ref().and_then(|l| l.get(&id))
            && self.confirm.as_deref() != Some(id.as_str())
        {
            self.status = Some(format!(
                "Already open in another terminal (pid {pid}). Press enter or click again to open a second copy."
            ));
            self.confirm = Some(id);
            return None;
        }

        if foreground {
            return Some(Action::Foreground { id, cwd });
        }
        // Resuming a running background session with --bg starts a duplicate, so reattach instead.
        if let Some(job) = self.jobs.get(&id) {
            return Some(Action::Attach {
                short: job.short.clone(),
            });
        }
        Some(Action::BgResume { id, cwd })
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    let [search, list, detail, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(9),
        Constraint::Length(1),
    ])
    .areas(f.area());

    let count = format!("{}/{} ", app.rows.len(), app.entries.len());
    let toggle = if app.deep {
        "[x] deep search "
    } else {
        "[ ] deep search "
    };
    let [input, deep_toggle, counter] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(toggle.chars().count() as u16 + 2),
        Constraint::Length(count.len() as u16),
    ])
    .areas(search);
    app.deep_toggle_area = deep_toggle;
    let toggle_style = if app.deep {
        Style::new().fg(Color::Yellow).bold()
    } else {
        Style::new().dark_gray()
    };
    f.render_widget(
        Paragraph::new(Span::styled(toggle, toggle_style)),
        deep_toggle,
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("❯ ", Style::new().fg(Color::Magenta).bold()),
            Span::raw(&app.query),
        ])),
        input,
    );
    f.render_widget(Paragraph::new(count.dim()), counter);
    f.set_cursor_position((input.x + 2 + app.query.chars().count() as u16, input.y));

    app.list_area = list;
    let pattern = Pattern::parse(&app.query, CaseMatching::Smart, Normalization::Smart);
    let mut items = Vec::with_capacity(app.row_count());
    items.push(ListItem::new(new_session_line(app)));
    let mut buf = Vec::new();
    let mut indices = Vec::new();
    for &i in &app.rows {
        let e = &app.entries[i];
        indices.clear();
        if !app.query.is_empty() {
            pattern.indices(
                Utf32Str::new(&e.title, &mut buf),
                &mut app.matcher,
                &mut indices,
            );
            indices.sort_unstable();
            indices.dedup();
        }
        items.push(ListItem::new(session_line(app, e, &indices)));
    }
    let live_note = if app.live.is_none() {
        " checking running sessions… "
    } else {
        ""
    };
    let block = Block::bordered()
        .title(" Claude sessions ")
        .title_bottom(Line::from(live_note).dim().right_aligned())
        .border_style(Style::new().dark_gray());
    let list_widget = List::new(items)
        .block(block)
        .highlight_style(
            Style::new()
                .bg(Color::Rgb(50, 50, 70))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▌");
    f.render_stateful_widget(list_widget, list, &mut app.state);

    f.render_widget(detail_widget(app), detail);

    let footer_line = match &app.status {
        Some(msg) => Line::from(msg.as_str()).fg(Color::Red),
        None => Line::from(vec![
            "enter/click".bold(),
            " open (bg) · ".dim(),
            "ctrl-f".bold(),
            " open here · ".dim(),
            "↑↓ pgup/pgdn".bold(),
            " move · ".dim(),
            "ctrl-u".bold(),
            " clear · ".dim(),
            if app.group {
                "ctrl-g".fg(Color::Yellow).bold()
            } else {
                "ctrl-g".bold()
            },
            if app.group {
                " group by model: on · ".fg(Color::Yellow).bold()
            } else {
                " group by model · ".dim()
            },
            if app.deep {
                "ctrl-d".fg(Color::Yellow).bold()
            } else {
                "ctrl-d".bold()
            },
            if app.deep {
                " deep search: on".fg(Color::Yellow).bold()
            } else {
                " deep search: off".dim()
            },
            " · ".dim(),
            "esc".bold(),
            " quit   ".dim(),
            "● bg running  ◆ bg session  ▶ open in a terminal".dim(),
        ]),
    };
    f.render_widget(Paragraph::new(footer_line), footer);
}

fn new_session_line(app: &App) -> Line<'static> {
    let place = short_path(&app.cwd.to_string_lossy());
    let mut spans = vec![Span::styled("  + ", Style::new().fg(Color::Green).bold())];
    match app.query.trim() {
        "" => spans.push(Span::styled(
            format!("Start new session in {place}"),
            Style::new().fg(Color::Green),
        )),
        q => {
            spans.push(Span::styled(
                format!("Start new session in {place}: "),
                Style::new().fg(Color::Green),
            ));
            spans.push(Span::styled(
                format!("\"{q}\""),
                Style::new().fg(Color::Green).italic(),
            ));
        }
    }
    Line::from(spans)
}

fn session_line<'a>(app: &App, e: &'a Entry, hl: &[u32]) -> Line<'a> {
    let s = &e.session;
    let marker = match (
        app.live.as_ref().and_then(|l| l.get(&s.id)),
        app.jobs.contains_key(&s.id),
    ) {
        (Some(Live::Interactive { .. }), _) => Span::styled("▶ ", Style::new().fg(Color::Yellow)),
        (Some(Live::Background { status }), _) if status == "busy" => {
            Span::styled("● ", Style::new().fg(Color::Green))
        }
        (Some(Live::Background { .. }), _) => {
            Span::styled("● ", Style::new().fg(Color::Green).dim())
        }
        (None, true) => Span::styled("◆ ", Style::new().fg(Color::Blue)),
        _ => Span::raw("  "),
    };
    let mut spans = vec![
        marker,
        Span::styled(
            format!("{:>4} ", age(app.now.saturating_sub(s.mtime))),
            Style::new().dark_gray(),
        ),
        Span::styled(
            format!(
                "{:<w$} ",
                fit_left(&e.project, PROJECT_WIDTH),
                w = PROJECT_WIDTH
            ),
            Style::new().fg(Color::Cyan),
        ),
        Span::styled(
            format!("{:<w$} ", model_label(s), w = MODEL_WIDTH),
            Style::new().fg(Color::Magenta).dim(),
        ),
    ];
    let hl_style = Style::new().fg(Color::Yellow).bold();
    if hl.is_empty() {
        spans.push(Span::raw(e.title.as_str()));
    } else {
        for (ci, ch) in e.title.chars().enumerate() {
            let style = if hl.binary_search(&(ci as u32)).is_ok() {
                hl_style
            } else {
                Style::new()
            };
            spans.push(Span::styled(ch.to_string(), style));
        }
    }
    if s.continued_in.is_some() {
        spans.push(Span::styled(
            "  (continued elsewhere)",
            Style::new().dark_gray(),
        ));
    }
    Line::from(spans)
}

fn model_label(s: &Session) -> String {
    let Some(model) = &s.model else {
        return String::new();
    };
    match &s.effort {
        Some(effort) => format!("{} {effort}", sessions::short_model(model)),
        None => sessions::short_model(model),
    }
}

fn detail_widget(app: &App) -> Paragraph<'_> {
    let label = |l: &'static str| Span::styled(format!("{l:>8} "), Style::new().dark_gray());
    let Some(e) = app.selected_entry() else {
        let mut cmd = String::from("claude --bg");
        if let Some(q) = Some(app.query.trim()).filter(|q| !q.is_empty()) {
            cmd.push_str(&format!(" \"{q}\""));
        }
        let lines = vec![
            Line::from(vec![
                label("folder"),
                Span::raw(app.cwd.to_string_lossy().into_owned()),
            ]),
            Line::from(vec![
                label("runs"),
                Span::raw(format!("{cmd}, then claude attach")),
            ]),
            Line::from(vec![
                label(""),
                Span::raw("ctrl-f starts it in this terminal instead").dim(),
            ]),
        ];
        return Paragraph::new(lines).block(
            Block::bordered()
                .title(" New session ")
                .border_style(Style::new().dark_gray()),
        );
    };
    let s = &e.session;
    let mut lines = vec![Line::from(vec![
        label("folder"),
        Span::raw(s.cwd.clone().unwrap_or_default()),
    ])];
    let words = query_words(&app.query);
    if !words.is_empty() && !words.iter().all(|w| e.short_lower.contains(w.as_str())) {
        let snippet = snippet(&e.session.prompts, &words)
            .map(|s| ("match", s))
            .or_else(|| {
                app.deep
                    .then(|| snippet(&e.session.chat, &words).map(|s| ("chat", s)))
                    .flatten()
            });
        if let Some((name, snippet)) = snippet {
            let mut spans = vec![label(name)];
            spans.extend(snippet);
            lines.push(Line::from(spans));
        }
    }
    if let Some(p) = &s.last_prompt {
        lines.push(Line::from(vec![label("last"), Span::raw(one_line(p))]));
    }
    if let Some(p) = &s.first_prompt
        && s.last_prompt.as_deref() != Some(p.as_str())
    {
        lines.push(Line::from(vec![label("first"), Span::raw(one_line(p))]));
    }
    if !s.prs.is_empty() {
        lines.push(Line::from(vec![label("PRs"), Span::raw(s.prs.join("  "))]));
    }
    if s.model.is_some() {
        lines.push(Line::from(vec![label("model"), Span::raw(model_label(s))]));
    }
    let mut state = Vec::new();
    match app.live.as_ref().and_then(|l| l.get(&s.id)) {
        Some(Live::Interactive { pid }) => state.push(format!("open in a terminal (pid {pid})")),
        Some(Live::Background { status }) => state.push(format!("background, {status}")),
        None => {}
    }
    if let Some(job) = app.jobs.get(&s.id) {
        state.push(format!("background session {} ({})", job.short, job.state));
    }
    if let Some(next) = &s.continued_in {
        state.push(format!("continued in {next}"));
    }
    if !state.is_empty() {
        lines.push(Line::from(vec![
            label("status"),
            Span::raw(state.join(" · ")),
        ]));
    }
    lines.truncate(7);
    Paragraph::new(lines).block(
        Block::bordered()
            .title(format!(" {} ", s.id))
            .title_bottom(Line::from(format!(" {} ", fmt_size(s.size))).right_aligned())
            .border_style(Style::new().dark_gray()),
    )
}

fn launch(action: Action) {
    let err = match action {
        Action::Attach { short } => {
            eprintln!("claude attach {short}");
            Command::new("claude").args(["attach", &short]).exec()
        }
        Action::Foreground { id, cwd } => {
            eprintln!("cd {} && claude --resume {id}", cwd.display());
            Command::new("claude")
                .args(["--resume", &id])
                .current_dir(cwd)
                .exec()
        }
        Action::New {
            prompt,
            cwd,
            foreground: true,
        } => Command::new("claude").args(prompt).current_dir(cwd).exec(),
        Action::New {
            prompt,
            cwd,
            foreground: false,
        } => {
            let mut args = vec!["--bg".to_string()];
            args.extend(prompt);
            background_then_attach(&args, &cwd)
        }
        Action::BgResume { id, cwd } => {
            background_then_attach(&["--bg".into(), "--resume".into(), id], &cwd)
        }
    };
    eprintln!("could not run claude: {err}");
    std::process::exit(1);
}

fn background_then_attach(args: &[String], cwd: &Path) -> std::io::Error {
    eprintln!("cd {} && claude {}", cwd.display(), args.join(" "));
    let out = match Command::new("claude")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(e) => return e,
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Prints "backgrounded · <short id>" on success.
    let short = stdout
        .lines()
        .chain(stderr.lines())
        .find_map(|l| l.trim().strip_prefix("backgrounded · "))
        .and_then(|rest| rest.split_whitespace().next())
        .map(String::from);
    match short {
        Some(short) if out.status.success() => {
            eprintln!("claude attach {short}");
            Command::new("claude")
                .args(["attach", &short])
                .current_dir(cwd)
                .exec()
        }
        _ => {
            print!("{stdout}");
            eprint!("{stderr}");
            std::process::exit(out.status.code().unwrap_or(1));
        }
    }
}

fn query_words(q: &str) -> Vec<String> {
    q.to_lowercase()
        .split_whitespace()
        .map(String::from)
        .collect()
}

/// The first line containing a query word, centred on it, with the word highlighted.
fn snippet<'a>(text: &str, words: &[String]) -> Option<Vec<Span<'a>>> {
    const BEFORE: usize = 40;
    const AFTER: usize = 120;
    // Runs on every redraw for the selected session, whose chat text can be hundreds of KB.
    for line in text.lines() {
        let quick = line.to_lowercase();
        if !words.iter().any(|w| quick.contains(w.as_str())) {
            continue;
        }
        let lower: Vec<char> = line.chars().flat_map(char::to_lowercase).collect();
        let chars: Vec<char> = line.chars().collect();
        // Lowercasing can change the char count (e.g. 'İ'); skip highlighting rather than misalign.
        if lower.len() != chars.len() {
            continue;
        }
        for w in words {
            let wc: Vec<char> = w.chars().collect();
            let Some(pos) = lower.windows(wc.len()).position(|win| win == wc.as_slice()) else {
                continue;
            };
            let start = pos.saturating_sub(BEFORE);
            let end = (pos + wc.len() + AFTER).min(chars.len());
            let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
            let mut spans = Vec::new();
            if start > 0 {
                spans.push(Span::raw("…"));
            }
            spans.push(Span::raw(text(start, pos)));
            spans.push(Span::styled(
                text(pos, pos + wc.len()),
                Style::new().fg(Color::Yellow).bold(),
            ));
            spans.push(Span::raw(text(pos + wc.len(), end)));
            if end < chars.len() {
                spans.push(Span::raw("…"));
            }
            return Some(spans);
        }
    }
    None
}

fn short_path(p: &str) -> String {
    let home = sessions::home();
    let home = home.to_string_lossy();
    match p.strip_prefix(home.as_ref()) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => p.to_string(),
    }
}

fn fit_left(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n <= width {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n - (width - 1)).collect();
    format!("…{tail}")
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn age(secs: u64) -> String {
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        86_400..1_209_600 => format!("{}d", secs / 86_400),
        1_209_600..5_184_000 => format!("{}w", secs / 604_800),
        _ => format!("{}mo", secs / 2_592_000),
    }
}

fn fmt_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, cwd: &str, prompts: &str, chat: &str) -> Entry {
        Entry::new(
            Session {
                id: "00000000-0000-4000-8000-000000000001".into(),
                cwd: Some(cwd.into()),
                ai_title: Some(title.into()),
                prompts: prompts.into(),
                chat: chat.into(),
                ..Default::default()
            },
            None,
        )
    }

    fn rank(query: &str, deep: bool, e: &Entry) -> Option<u8> {
        Query::new(query, deep)
            .rank(e, &mut Matcher::new(Config::DEFAULT), &mut Vec::new())
            .map(|(tier, _)| tier)
    }

    #[test]
    fn ranks_title_above_prompts_above_chat_above_fuzzy() {
        let e = entry(
            "Checkout totals off by a cent",
            "/srv/webshop",
            "Can we add a regression test?",
            "I moved the rounding into PriceCalculator.",
        );
        assert_eq!(rank("checkout", false, &e), Some(4));
        assert_eq!(
            rank("webshop", false, &e),
            Some(4),
            "folder counts as title"
        );
        assert_eq!(rank("regression", false, &e), Some(3));
        assert_eq!(
            rank("checkout regression", false, &e),
            Some(3),
            "words may come from different fields"
        );
        assert_eq!(rank("pricecalculator", true, &e), Some(2));
        assert_eq!(
            rank("chekout", false, &e),
            Some(1),
            "typos fall back to fuzzy"
        );
    }

    #[test]
    fn chat_is_only_searched_with_deep_search() {
        let e = entry(
            "Totals",
            "/srv/x",
            "",
            "I moved the rounding into PriceCalculator.",
        );
        assert_eq!(rank("pricecalculator", false, &e), None);
        assert_eq!(rank("pricecalculator", true, &e), Some(2));
    }

    #[test]
    fn prompts_are_not_fuzzy_matched() {
        // Scattered letters across long prompts used to match almost any query.
        let e = entry(
            "Fix issue",
            "/srv/x",
            "make the widget wider and add a timeout handler",
            "",
        );
        assert_eq!(rank("maxwidth", false, &e), None);
    }

    #[test]
    fn snippet_highlights_the_first_matching_word() {
        let spans = snippet("first line\nthe Release went out", &["release".into()]).unwrap();
        let text: Vec<&str> = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, ["the ", "Release", " went out"]);
        assert!(snippet("nothing here", &["release".into()]).is_none());
    }

    #[test]
    fn fit_left_keeps_the_tail_of_long_paths() {
        assert_eq!(fit_left("~/code", 10), "~/code");
        assert_eq!(fit_left("~/code/acme/storefront", 12), "…/storefront");
    }

    #[test]
    fn age_buckets() {
        assert_eq!(age(5), "now");
        assert_eq!(age(25 * 60), "25m");
        assert_eq!(age(2 * 3600), "2h");
        assert_eq!(age(3 * 86_400), "3d");
        assert_eq!(age(15 * 86_400), "2w");
        assert_eq!(age(90 * 86_400), "3mo");
    }
}
