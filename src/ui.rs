//! Drawing. Uses the terminal's own palette, so it follows the Rex theme.
use crate::data::*;
use crate::{App, GridView, Input, Tab};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use std::path::Path;

const DIM: Style = Style::new().fg(Color::DarkGray);
const ACCENT: Style = Style::new().fg(Color::Cyan);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

/// Wrapped text, kept until the content or width changes.
#[derive(Default)]
pub struct WrapCache {
    key: Option<(u64, u16)>,
    lines: Vec<Line<'static>>,
}

fn sel(focused: bool) -> Style {
    if focused { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new().bg(Color::DarkGray).fg(Color::White) }
}

fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Cuts to a display width, marking the cut.
fn fit(s: &str, w: usize) -> String {
    let s: String = s.chars().take(w * 4 + 1).map(|c| if c == '\n' { '⏎' } else { c }).collect();
    if width(&s) <= w {
        return s;
    }
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        let cw = width(c.encode_utf8(&mut [0; 4]));
        if n + cw + 1 > w {
            break;
        }
        n += cw;
        out.push(c);
    }
    if w > 0 {
        out.push('…');
    }
    out
}

/// Like `fit`, but a path keeps its end, which is the part that tells rows apart.
fn fit_cell(s: &str, w: usize) -> String {
    if s.starts_with('/') && !s.contains('\n') && s.is_ascii() { tail(s, w) } else { fit(s, w) }
}

/// Text on the left, a quieter note on the right, filling `w`.
fn row(left: &str, right: &str, w: usize, style: Style, note: Style) -> Line<'static> {
    let right = fit(right, w / 2);
    let rw = width(&right);
    let left = fit(left, w.saturating_sub(rw + 1));
    let gap = w.saturating_sub(width(&left) + rw);
    Line::from(vec![Span::styled(left + &" ".repeat(gap), style), Span::styled(right, note)])
}

/// Wraps one coloured line, with its number in a gutter when `num` is given.
fn wrap_styled(l: &Styled, w: usize, num: Option<(usize, usize)>, out: &mut Vec<Line<'static>>) {
    let digits = num.map_or(0, |n| n.1);
    let gutter = |first: bool| match num {
        Some((n, d)) if first => vec![Span::styled(format!("{n:>d$}  "), DIM)],
        Some((_, d)) => vec![Span::raw(" ".repeat(d + 2))],
        None => vec![],
    };
    let w = w.saturating_sub(if num.is_some() { digits + 2 } else { 0 }).max(1);
    let mut line = gutter(true);
    let mut n = 0;
    for (color, text) in l {
        let style = Style::new().fg(*color);
        let mut cur = String::new();
        for c in text.chars() {
            let cw = if c.is_ascii() { 1 } else { width(c.encode_utf8(&mut [0; 4])) };
            if n + cw > w {
                line.push(Span::styled(std::mem::take(&mut cur), style));
                out.push(Line::from(std::mem::replace(&mut line, gutter(false))));
                n = 0;
            }
            cur.push(c);
            n += cw;
        }
        line.push(Span::styled(cur, style));
    }
    out.push(Line::from(line));
}

fn wrap(s: &str, w: usize, style: Style, out: &mut Vec<Line<'static>>) {
    let w = w.max(1);
    let (mut cur, mut n) = (String::new(), 0);
    for c in s.chars() {
        let cw = if c.is_ascii() { 1 } else { width(c.encode_utf8(&mut [0; 4])) };
        if n + cw > w {
            out.push(Line::styled(std::mem::take(&mut cur), style));
            n = 0;
        }
        cur.push(c);
        n += cw;
    }
    out.push(Line::styled(cur, style));
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let all = f.area();
    app.areas = Default::default();
    if all.width < 20 || all.height < 6 {
        return;
    }
    header(f, app, Rect { height: 1, ..all });
    footer(f, app, Rect { y: all.bottom() - 1, height: 1, ..all });
    let body = Rect { y: all.y + 2, height: all.height - 4, ..all };

    let (list, right) = if app.zoom {
        (Rect::default(), body)
    } else if body.width >= 90 {
        let w = (body.width * 3 / 10).clamp(30, 52);
        let bar = Rect { x: body.x + w, width: 1, ..body };
        f.render_widget(Paragraph::new(vec![Line::styled("│", DIM); bar.height as usize]), bar);
        (Rect { width: w, ..body }, Rect { x: body.x + w + 2, width: body.width - w - 2, ..body })
    } else {
        // Narrow blocks stack, so an image still gets the full width.
        let h = (body.height * 2 / 5).max(3).min(body.height);
        let bar = Rect { y: body.y + h, height: 1.min(body.height - h), ..body };
        f.render_widget(Line::styled("─".repeat(bar.width as usize), DIM), bar);
        let y = (body.y + h + 1).min(body.bottom());
        (Rect { height: h, ..body }, Rect { y, height: body.bottom() - y, ..body })
    };
    app.areas.list = list;
    app.areas.right = right;
    if !list.is_empty() {
        if app.find.is_some() {
            finder(f, app, list);
        } else {
            sidebar(f, app, list);
        }
    }
    if !right.is_empty() {
        detail(f, app, right);
    }
    if app.help {
        app.areas.image = None;
        help(f, all);
    }
}

fn header(f: &mut Frame, app: &mut App, a: Rect) {
    let mut x = a.x;
    let images = if is_screenpipe(&app.root) { "3 Screenshots" } else { "3 Images" };
    for (i, (t, name)) in
        [(Tab::Files, "1 Files"), (Tab::Db, "2 Database"), (Tab::Shots, images)]
            .into_iter()
            .enumerate()
    {
        let r = Rect { x, width: name.len() as u16 + 2, ..a }.intersection(a);
        let st = if app.tab == t { sel(true) } else { DIM };
        f.render_widget(Line::styled(format!(" {name} "), st), r);
        app.areas.tabs.push((r, i));
        x += r.width + 1;
    }
    let p = match app.tab {
        Tab::Db => app.db.as_deref().unwrap_or(&app.root),
        _ => &app.root,
    };
    let left = Rect { x: x + 1, width: a.right().saturating_sub(x + 1), ..a };
    let p = tail(&home(p), left.width as usize);
    f.render_widget(Line::styled(p, DIM).right_aligned(), left);
}

fn home(p: &Path) -> String {
    let s = clean(&p.to_string_lossy());
    match std::env::var("HOME") {
        Ok(h) if s == h => "~".into(),
        Ok(h) if s.starts_with(&format!("{h}/")) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// Keeps the end of a path, which is the part that tells files apart.
fn tail(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        return s.into();
    }
    if w == 0 {
        return String::new();
    }
    format!("…{}", s.chars().skip(n + 1 - w).collect::<String>())
}

fn footer(f: &mut Frame, app: &App, a: Rect) {
    if app.find.is_some() {
        let keys = "enter open  esc cancel  ↑/↓ choose  pgup/pgdn scroll preview  'exact  !not  ^start  end$";
        f.render_widget(Line::styled(keys, DIM), a);
        return;
    }
    if let Some((k, s)) = &app.input {
        let label = if *k == Input::Sql { "SQL " } else { "Filter " };
        let room = (a.width as usize).saturating_sub(label.len() + 1);
        let shown = tail(s, room);
        f.render_widget(Line::from(vec![Span::styled(label, ACCENT), Span::raw(shown.clone())]), a);
        f.set_cursor_position((a.x + (label.len() + width(&shown)) as u16, a.y));
        return;
    }
    if let Some((s, _)) = &app.status {
        f.render_widget(Line::styled(s.clone(), ACCENT), a);
        return;
    }
    let keys = match (app.tab, app.record.is_some()) {
        (_, true) => "? keys  esc back  n/p next row  j/k scroll  y copy JSON  o open  z zoom",
        (Tab::Files, _) => "? keys  / find files  enter open  - parent folder  s sort  o open in app  r reveal  y copy path  z zoom",
        (Tab::Db, _) => "? keys  enter open row  : SQL  n/p page  h/l columns  a all tables  / filter",
        (Tab::Shots, _) => "? keys  enter frame row and text  / filter by app  o open in app  r reveal  z zoom",
    };
    let line = if app.filter.is_empty() {
        Line::styled(keys, DIM)
    } else {
        let hint = Span::styled("  esc clears  ", DIM);
        Line::from(vec![Span::styled(format!("Filter: {}", app.filter), ACCENT), hint, Span::styled(keys, DIM)])
    };
    f.render_widget(line, a);
}

/// The fuzzy finder: what's typed, how many match, and the best matches.
fn finder(f: &mut Frame, app: &mut App, a: Rect) {
    let Some(find) = &app.find else { return };
    let w = a.width as usize;
    let q = tail(&find.query, w.saturating_sub(3));
    let count = match &find.ix {
        Some(ix) => format!("{}/{}", find.matched, ix.count),
        None => "reading folder…".into(),
    };
    let mut prompt = vec![Span::styled("> ", ACCENT), Span::styled(q.clone(), BOLD)];
    let gap = w.saturating_sub(2 + width(&q) + width(&count));
    if gap > 1 {
        prompt.push(Span::raw(" ".repeat(gap)));
        prompt.push(Span::styled(count, DIM));
    }
    f.render_widget(Line::from(prompt), Rect { height: 1, ..a });
    f.set_cursor_position((a.x + 2 + width(&q) as u16, a.y));
    let body = Rect { y: a.y + 1, height: a.height - 1, ..a };
    if let Some(e) = &find.err {
        return message(f, body, e, Style::new().fg(Color::Red));
    }
    let h = body.height as usize;
    let top = find.sel.saturating_sub(h / 2).min(find.hits.len().saturating_sub(h));
    let lines: Vec<Line> = find
        .hits
        .iter()
        .enumerate()
        .skip(top)
        .take(h)
        .map(|(i, p)| {
            let part = |p: &std::ffi::OsStr| clean(&p.to_string_lossy()).replace('\n', "·");
            let name = format!("  {}", part(p.file_name().unwrap_or_default()));
            let dir = part(p.parent().unwrap_or(Path::new("")).as_os_str());
            // The folder takes whatever room the name leaves.
            let dir = tail(&dir, w.saturating_sub(width(&name) + 2).min(w / 2));
            let on = i == find.sel;
            if on { row(&name, &dir, w, sel(true), sel(true)) } else { row(&name, &dir, w, Style::new(), DIM) }
        })
        .collect();
    f.render_widget(Paragraph::new(lines), body);
    app.areas.list = body;
    app.areas.list_top = top;
}

fn icon(n: &crate::Node, open: bool) -> &'static str {
    match (n.dir, open) {
        (true, true) => "▾ ",
        (true, false) => "▸ ",
        _ => "  ",
    }
}

fn sidebar(f: &mut Frame, app: &mut App, a: Rect) {
    let h = a.height as usize;
    let w = a.width as usize;
    let cur = app.list_sel();
    let vis = match app.tab {
        Tab::Files => app.visible_files(),
        Tab::Db => app.visible_tables(),
        Tab::Shots => app.visible_shots(),
    };
    if vis.is_empty() {
        let s = match app.tab {
            _ if !app.filter.is_empty() => "Nothing matches the filter.",
            Tab::Files => "This folder is empty.",
            Tab::Db if app.db.is_none() && app.searching_db() => "Looking for a database…",
            Tab::Db if app.db.is_none() => "No SQLite database found here.",
            Tab::Db if app.rows_err.is_some() => "Couldn't read this database.",
            Tab::Db if app.tables.is_empty() => "Loading…",
            Tab::Db => "Every table is empty. Press a to show all.",
            Tab::Shots if !app.shots_ready => "Loading…",
            Tab::Shots => "No images here.",
        };
        f.render_widget(Paragraph::new(s).style(DIM).wrap(Default::default()), a);
        return;
    }
    let top = cur.saturating_sub(h / 2).min(vis.len().saturating_sub(h));
    app.areas.list_top = top;
    let lines: Vec<Line> = vis
        .iter()
        .enumerate()
        .skip(top)
        .take(h)
        .map(|(i, &ix)| {
            let (left, right, base) = match app.tab {
                Tab::Files => {
                    let n = &app.nodes[ix];
                    let left = format!(
                        "{}{}{}",
                        "  ".repeat(n.depth),
                        icon(n, app.expanded.contains(&n.path)),
                        n.name
                    );
                    let st = if n.dir { ACCENT } else { Style::new() };
                    let right = match (n.dir, app.by_time) {
                        (true, false) => String::new(),
                        (_, true) => ago(n.mtime),
                        _ => human(n.size),
                    };
                    (left, right, st)
                }
                Tab::Db => {
                    let t = &app.tables[ix];
                    let st = if t.internal() || t.count == Some(0) { DIM } else { Style::new() };
                    (format!(" {}", clean(&t.name)), t.count_label(), st)
                }
                Tab::Shots => {
                    let s = &app.shots[ix];
                    let what = match &s.frame {
                        Some(fr) if !fr.app.is_empty() && !fr.window.is_empty() => {
                            format!(" {}  {}", fr.app, fr.window)
                        }
                        Some(fr) if !fr.app.is_empty() => format!(" {}", fr.app),
                        Some(fr) => format!(" frame {}  {}", fr.id, fr.trigger),
                        None => {
                            format!(" {}", clean(&s.path.file_name().unwrap_or_default().to_string_lossy()))
                        }
                    };
                    (what, ago(s.mtime), Style::new())
                }
            };
            if i == cur {
                let st = sel(!app.right);
                row(&left, &right, w, st, st)
            } else {
                row(&left, &right, w, base, DIM)
            }
        })
        .collect();
    f.render_widget(Paragraph::new(lines), a);
}

/// Draws a title line and returns the space under it.
fn title(f: &mut Frame, a: Rect, name: &str, note: &str) -> Rect {
    f.render_widget(row(name, note, a.width as usize, BOLD, DIM), Rect { height: 1, ..a });
    let used = 2.min(a.height);
    Rect { y: a.y + used, height: a.height - used, ..a }
}

fn message(f: &mut Frame, a: Rect, s: &str, st: Style) {
    f.render_widget(Paragraph::new(s.to_string()).style(st).wrap(Default::default()), a);
}

fn detail(f: &mut Frame, app: &mut App, a: Rect) {
    if app.record.is_some() {
        return record(f, app, a);
    }
    if app.tab == Tab::Db {
        return database(f, app, a);
    }
    let Some(target) = app.target() else { return };
    let mut name = clean(&target.file_name().unwrap_or_default().to_string_lossy());
    if app.find.is_some() {
        let rel = target.strip_prefix(&app.root).unwrap_or(&target);
        name = clean(&rel.to_string_lossy()).replace('\n', "·");
    }
    if app.tab == Tab::Shots
        && let Some(fr) = app.shot().and_then(|s| s.frame.as_ref())
    {
        let parts = [format!("frame {}", fr.id), fr.app.clone(), fr.window.clone(), fr.trigger.clone()];
        name = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ");
    }
    if let Some((p, e)) = &app.preview_err
        && *p == target
    {
        let e = e.clone();
        let body = title(f, a, &name, "");
        return message(f, body, &e, Style::new().fg(Color::Red));
    }
    let same = app.preview.as_ref().is_some_and(|p| p.0 == target);
    let body = Rect { y: a.y + 2.min(a.height), height: a.height.saturating_sub(2), ..a };
    app.areas.image_max = body;
    match &app.preview {
        // While the next image loads the previous one stays up, which avoids a flash.
        Some((_, Preview::Image { orig, bytes, .. })) if same || is_image(&target) => {
            let note = if same { format!("{}×{}  {}", orig.0, orig.1, human(*bytes)) } else { String::new() };
            title(f, a, &name, &note);
            app.areas.image = Some(body);
        }
        Some((_, Preview::Text { lines, numbered, markdown, .. })) if same => {
            let source = markdown.as_ref().filter(|_| !app.raw);
            let note = match (markdown, source) {
                (Some(_), Some(_)) => "m shows source".into(),
                (Some(_), None) => "m shows formatted".into(),
                _ if *numbered => format!("{} lines", lines.len()),
                _ => String::new(),
            };
            title(f, a, &name, &note);
            let key = (app.preview_rev, body.width);
            if app.wrap.key != Some(key) {
                let digits = lines.len().to_string().len();
                let mut out = vec![];
                if let Some(src) = source {
                    out = crate::md::render(src, body.width as usize, app.surface);
                } else {
                    for (i, l) in lines.iter().enumerate() {
                        let num = numbered.then_some((i + 1, digits));
                        wrap_styled(l, body.width as usize, num, &mut out);
                    }
                }
                app.wrap = WrapCache { key: Some(key), lines: out };
            }
            let max = app.wrap.lines.len().saturating_sub(body.height as usize);
            // Logs stay on their last line until scrolled up.
            if app.stick {
                app.scroll = max;
            }
            app.scroll = app.scroll.min(max);
            if app.scroll == max && matches!(&app.preview, Some((_, Preview::Text { tail: true, .. }))) {
                app.stick = true;
            }
            lines_at(f, &app.wrap.lines, app.scroll, body);
        }
        Some((_, Preview::Db(ts))) if same => {
            let shown: Vec<_> = ts.iter().filter(|t| !t.internal() && t.count != Some(0)).collect();
            let hidden = ts.len() - shown.len();
            title(f, a, &name, "enter opens it");
            let mut v: Vec<Line> = shown
                .iter()
                .map(|t| row(&clean(&t.name), &t.count_label(), (body.width as usize).min(50), Style::new(), DIM))
                .collect();
            v.push(Line::styled(format!("{hidden} empty or internal tables hidden"), DIM));
            lines_at(f, &v, 0, body);
        }
        Some((_, Preview::Grid(_))) if same => {
            let g = &app.file_grid.grid;
            let note = format!("{}{} rows", g.rows.len(), if g.more { "+" } else { "" });
            title(f, a, &name, &note);
            let focus = app.right;
            app.areas.grid = grid(f, &mut app.file_grid, body, focus);
        }
        _ => {
            title(f, a, &name, "");
        }
    }
}

fn lines_at(f: &mut Frame, lines: &[Line<'static>], top: usize, a: Rect) {
    let v: Vec<Line> = lines.iter().skip(top).take(a.height as usize).cloned().collect();
    f.render_widget(Paragraph::new(v), a);
}

fn database(f: &mut Frame, app: &mut App, a: Rect) {
    let name = match (&app.sql, app.table()) {
        (Some(s), _) => s.clone(),
        (None, Some(t)) => clean(&t.name),
        _ => String::new(),
    };
    let n = app.rows.grid.rows.len();
    let more = if app.rows.grid.more { "+" } else { "" };
    let note = if app.rows_loading && n == 0 {
        "loading…".into()
    } else if app.sql.is_some() {
        format!("{n}{more} rows")
    } else if n > 0 {
        let order = if app.rows.grid.newest { ", newest first" } else { "" };
        format!("rows {}–{}{more}{order}", app.offset + 1, app.offset + n)
    } else {
        String::new()
    };
    let body = title(f, a, &name, &note);
    if let Some(e) = &app.rows_err {
        return message(f, body, e, Style::new().fg(Color::Red));
    }
    if n == 0 {
        if !app.rows_loading && (app.sql.is_some() || app.table().is_some()) {
            message(f, body, "No rows.", DIM);
        }
        return;
    }
    let focus = app.right;
    app.areas.grid = grid(f, &mut app.rows, body, focus);
}

/// Draws rows and returns the area they fill, without the header.
fn grid(f: &mut Frame, g: &mut GridView, a: Rect, focus: bool) -> Rect {
    if a.height < 3 {
        return Rect::default();
    }
    // Columns that are empty on the whole page only push the useful ones away.
    let used: Vec<usize> = (0..g.grid.cols.len())
        .filter(|&c| g.grid.rows.iter().any(|r| r[c].as_ref().is_some_and(|s| !s.is_empty())))
        .collect();
    g.col = g.col.min(used.len().saturating_sub(1));
    let hidden = g.grid.cols.len() - used.len();
    let h = a.height as usize - 2;
    g.top = g.top.clamp((g.sel + 1).saturating_sub(h), g.sel);

    let mut cols = vec![];
    let mut x = 0;
    for &c in &used[g.col..] {
        if x >= a.width as usize {
            break;
        }
        let longest = g.grid.rows.iter().skip(g.top).take(h).filter_map(|r| r[c].as_ref());
        let w = longest.map(|s| width(&fit_cell(s, 36))).max().unwrap_or(0).max(width(&g.grid.cols[c]).min(36));
        let w = w.min(a.width as usize - x);
        cols.push((c, w));
        x += w + 2;
    }
    let pad = |s: &str, w: usize| {
        let s = fit_cell(s, w);
        let n = w.saturating_sub(width(&s));
        s + &" ".repeat(n + 2)
    };
    let head: String = cols.iter().map(|&(c, w)| pad(&g.grid.cols[c], w)).collect();
    f.render_widget(Line::styled(head, ACCENT), Rect { height: 1, ..a });
    let body = Rect { y: a.y + 1, height: h as u16, ..a };
    let lines: Vec<Line> = g
        .grid
        .rows
        .iter()
        .enumerate()
        .skip(g.top)
        .take(h)
        .map(|(i, r)| {
            let on = i == g.sel;
            let spans = cols.iter().map(|&(c, w)| match &r[c] {
                Some(s) => Span::raw(pad(s, w)),
                None => Span::styled(pad("null", w), if on { Style::new() } else { DIM }),
            });
            let l = Line::from_iter(spans);
            if on { l.style(sel(focus)) } else { l }
        })
        .collect();
    f.render_widget(Paragraph::new(lines), body);
    let mut note = format!("row {} of {}", g.sel + 1, g.grid.rows.len());
    if g.col > 0 || cols.len() < used.len() {
        note += &format!("  columns {}–{} of {}", g.col + 1, g.col + cols.len(), used.len());
    }
    if hidden > 0 {
        note += &format!("  {hidden} empty columns hidden");
    }
    f.render_widget(Line::styled(note, DIM), Rect { y: a.bottom() - 1, height: 1, ..a });
    body
}

fn record(f: &mut Frame, app: &mut App, a: Rect) {
    let Some(r) = &app.record else { return };
    let get = |k: &str| r.fields.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.clone());
    let source = match (&app.sql, app.tab) {
        (_, Tab::Files) => app.file().map(|n| n.name.clone()).unwrap_or_default(),
        (Some(_), _) => app.sql_table.clone().unwrap_or_else(|| "query result".into()),
        (None, _) => app.table().map(|t| clean(&t.name)).unwrap_or_default(),
    };
    let name = match get("id") {
        Some(id) => format!("{source}  id {id}"),
        None => source,
    };
    let mut body = title(f, a, &name, if r.loading { "loading text…" } else { "" });
    if let Some(img) = &r.image {
        let top = Rect { height: body.height * 11 / 20, ..body };
        app.areas.image_max = top;
        if app.preview.as_ref().is_some_and(|p| p.0 == *img) {
            app.areas.image = Some(top);
        }
        body = Rect { y: top.bottom() + 1, height: body.height.saturating_sub(top.height + 1), ..body };
        if app.zoom {
            // Zoomed, the picture gets everything.
            app.areas.image_max = Rect { height: a.bottom() - top.y, ..top };
            app.areas.image = app.areas.image.map(|_| app.areas.image_max);
            return;
        }
    }
    let key = (app.preview_rev, body.width);
    if app.wrap.key != Some(key) {
        let w = body.width as usize;
        let mut out = vec![];
        let nulls: Vec<&str> =
            r.fields.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.as_str()).collect();
        for (k, v) in &r.fields {
            let Some(v) = v else { continue };
            let v = pretty_json(v).unwrap_or_else(|| v.clone());
            if !v.contains('\n') && width(&v) + 26 < w {
                out.push(Line::from(vec![
                    Span::styled(format!("{:<25} ", fit(k, 25)), ACCENT),
                    Span::raw(v),
                ]));
            } else {
                out.push(Line::styled(k.clone(), ACCENT));
                for l in v.lines() {
                    wrap(l, w, Style::new(), &mut out);
                }
                out.push(Line::default());
            }
        }
        if !nulls.is_empty() {
            out.push(Line::default());
            wrap(&format!("null: {}", nulls.join(", ")), w, DIM, &mut out);
        }
        app.wrap = WrapCache { key: Some(key), lines: out };
    }
    let max = app.wrap.lines.len().saturating_sub(body.height as usize);
    if let Some(r) = &mut app.record {
        r.scroll = r.scroll.min(max);
        lines_at(f, &app.wrap.lines, r.scroll, body);
    }
}

fn help(f: &mut Frame, all: Rect) {
    let keys = [
        ("1 2 3", "Files, Database, Images"),
        ("j k  ↑ ↓", "move, or scroll the right side"),
        ("h l  ← →", "folders open and close, columns scroll"),
        ("tab", "switch between the two sides"),
        ("enter", "open a folder, database, row or frame"),
        ("esc", "go back"),
        ("g G space", "first, last, half a page down"),
        ("/", "find files with fzf, or filter tables and images"),
        ("ctrl-p", "find files from any view"),
        ("-", "go up to the parent folder"),
        (":", "run SQL (read-only)"),
        ("n p", "next and previous page, or row"),
        ("a", "show empty and internal tables"),
        ("s", "sort files by name or newest"),
        ("m", "Markdown: formatted or source"),
        ("z", "give the right side the whole block"),
        ("o r", "open in default app, reveal in Finder"),
        ("y", "copy the path, or the row as JSON"),
        ("q", "quit"),
    ];
    let w = 66.min(all.width);
    let h = (keys.len() as u16 + 2).min(all.height);
    let a = Rect { x: all.x + (all.width - w) / 2, y: all.y + (all.height - h) / 2, width: w, height: h };
    let lines: Vec<Line> = keys
        .iter()
        .map(|(k, d)| Line::from(vec![Span::styled(format!(" {k:<12}"), ACCENT), Span::raw(*d)]))
        .collect();
    f.render_widget(Clear, a);
    f.render_widget(Paragraph::new(lines).block(Block::bordered().title(" Keys ").border_style(DIM)), a);
}
