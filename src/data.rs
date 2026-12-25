//! Reading things from disk: files, SQLite, Parquet, screenshots. Never writes.
use anyhow::{Context, Result, anyhow};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::statistics::Statistics;
use parquet::record::Field;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use ratatui::style::Color;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub const PAGE: usize = 200;
const TEXT_LIMIT: u64 = 512 * 1024;
const COUNT_LIMIT: i64 = 100_000;
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);
const PAYLOAD_FILES: usize = 64;
const HIGHLIGHT_TIME: Duration = Duration::from_millis(400);
/// Entries visited in one walk, so opening a huge folder stays quick.
const WALK_LIMIT: usize = 400_000;

/// A cell; `None` is SQL NULL.
pub type Cell = Option<String>;

#[derive(Clone, Default, Debug)]
pub struct Grid {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// More rows exist beyond this page.
    pub more: bool,
    /// Sorted by rowid, newest first.
    pub newest: bool,
}

#[derive(Clone, Debug)]
pub struct TableInfo {
    pub name: String,
    pub view: bool,
    /// `None` for views and tables that can't be counted cheaply.
    pub count: Option<i64>,
}

impl TableInfo {
    pub fn count_label(&self) -> String {
        match self.count {
            Some(n) if n >= COUNT_LIMIT => format!("{}k+", COUNT_LIMIT / 1000),
            Some(n) => n.to_string(),
            None if self.view => "view".into(),
            None => "?".into(),
        }
    }
    /// Search shadow tables and screenpipe bookkeeping, hidden by default.
    pub fn internal(&self) -> bool {
        self.name.starts_with('_') || self.name.starts_with("sqlite_") || self.name.contains("_fts")
    }
}

#[derive(Clone, Debug)]
pub struct Shot {
    pub path: PathBuf,
    pub mtime: SystemTime,
    pub frame: Option<FrameInfo>,
}

#[derive(Clone, Debug)]
pub struct FrameInfo {
    pub id: i64,
    pub app: String,
    pub window: String,
    pub trigger: String,
}

/// One line as coloured pieces.
pub type Styled = Vec<(Color, String)>;

pub enum Preview {
    /// `numbered` is for real file lines, as opposed to a summary or reformatted text.
    /// `markdown` also carries the source, to lay out once the width is known.
    Text { lines: Vec<Styled>, tail: bool, numbered: bool, markdown: Option<String> },
    Grid(Grid),
    Db(Vec<TableInfo>),
    Image { png: Vec<u8>, orig: (u32, u32), size: (u32, u32), bytes: u64 },
}

// ---------------------------------------------------------------- text

/// Drops escape sequences and control characters so file content can't drive the terminal.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                Some('[') => {
                    for c in it.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = it.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            '\r' => {}
            c if c.is_control() => out.push('·'),
            // Bidirectional overrides can make a name read as something else.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn human(n: u64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB"] {
        if v < 1024.0 {
            return if u == "B" { format!("{n} B") } else { format!("{v:.1} {u}") };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB")
}

pub fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn is_image(p: &Path) -> bool {
    matches!(ext(p).as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp")
}

pub fn is_sqlite(p: &Path) -> bool {
    let mut b = [0u8; 16];
    // Regular files only: opening a FIFO would block forever.
    fs::metadata(p).is_ok_and(|m| m.is_file())
        && fs::File::open(p).and_then(|mut f| f.read_exact(&mut b)).is_ok()
        && &b == b"SQLite format 3\0"
}

pub fn pretty_json(s: &str) -> Option<String> {
    let t = s.trim_start();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    serde_json::to_string_pretty(&v).ok()
}

pub fn preview(p: &Path, max_px: (u32, u32)) -> Result<Preview> {
    let meta = fs::metadata(p)?;
    if meta.is_dir() {
        return dir_summary(p);
    }
    if !meta.is_file() {
        return Ok(text("Not a regular file.".into(), false));
    }
    if is_image(p) {
        return image_preview(p, max_px);
    }
    if is_sqlite(p) {
        return Ok(Preview::Db(tables(p)?));
    }
    if ext(p) == "parquet" {
        return Ok(Preview::Grid(parquet_rows(p, PAGE)?));
    }
    let tail = ext(p) == "log";
    let mut f = fs::File::open(p)?;
    let len = meta.len();
    let cut = len > TEXT_LIMIT;
    if tail && cut {
        f.seek(SeekFrom::Start(len - TEXT_LIMIT))?;
    }
    let mut buf = Vec::new();
    f.take(TEXT_LIMIT).read_to_end(&mut buf)?;
    if buf.is_empty() {
        return Ok(text("Empty file.".into(), false));
    }
    if buf[..buf.len().min(8192)].contains(&0) {
        return Ok(text(hexdump(&buf[..buf.len().min(4096)]), false));
    }
    let s = String::from_utf8_lossy(&buf);
    // One-line JSON is unreadable as it is; anything already laid out stays untouched.
    let pretty = if !cut && s.trim().lines().count() <= 2 { pretty_json(&s) } else { None };
    let reflowed = pretty.is_some();
    let mut body = clean(&pretty.unwrap_or_else(|| s.into_owned()));
    let mut lines = if tail { log_lines(&body) } else { highlight(p, &body, reflowed) };
    if cut {
        let note = format!("[{} of {} shown]", human(TEXT_LIMIT), human(len));
        let at = if tail { 0 } else { lines.len() };
        lines.insert(at, vec![(Color::DarkGray, note.clone())]);
        body = format!("{body}\n\n{note}\n");
    }
    let markdown = matches!(ext(p).as_str(), "md" | "markdown" | "mdx").then_some(body);
    Ok(Preview::Text { lines, tail, numbered: !tail && !reflowed, markdown })
}

fn plain(s: &str) -> Vec<Styled> {
    s.lines().map(|l| vec![(Color::Reset, l.to_string())]).collect()
}

fn text(s: String, tail: bool) -> Preview {
    Preview::Text { lines: plain(&s), tail, numbered: false, markdown: None }
}

fn log_lines(s: &str) -> Vec<Styled> {
    s.lines()
        .map(|l| {
            let c = if l.contains("ERROR") {
                Color::Red
            } else if l.contains("WARN") {
                Color::Yellow
            } else {
                Color::Reset
            };
            vec![(c, l.to_string())]
        })
        .collect()
}

/// Colours source code with the terminal's own palette. Falls back to plain text for
/// unknown types, and for whatever is left when a big file takes too long.
pub fn highlight(p: &Path, body: &str, json: bool) -> Vec<Styled> {
    use syntect::{easy::HighlightLines, highlighting::Theme, parsing::SyntaxSet};
    static SET: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    let (set, theme) = SET.get_or_init(|| {
        let theme = two_face::theme::extra().get(two_face::theme::EmbeddedThemeName::Ansi).clone();
        (two_face::syntax::extra_newlines(), theme)
    });
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    let syntax = if json { set.find_syntax_by_extension("json") } else { None }
        .or_else(|| set.find_syntax_by_extension(&name))
        .or_else(|| set.find_syntax_by_extension(&ext(p)))
        .or_else(|| set.find_syntax_by_first_line(body));
    let Some(syntax) = syntax else { return plain(body) };
    let mut h = HighlightLines::new(syntax, theme);
    let start = Instant::now();
    let mut out = vec![];
    let mut give_up = false;
    for l in body.lines() {
        give_up |= start.elapsed() > HIGHLIGHT_TIME;
        // Very long lines are minified code, which is slow to colour and no clearer for it.
        let line = format!("{l}\n");
        let spans = if give_up || l.len() > 2000 {
            None
        } else {
            h.highlight_line(&line, set).ok()
        };
        out.push(match spans {
            Some(v) => v
                .into_iter()
                .map(|(st, t)| (ansi(st.foreground), t.trim_end_matches('\n').to_string()))
                .filter(|(_, t)| !t.is_empty())
                .collect(),
            None => vec![(Color::Reset, l.to_string())],
        });
    }
    out
}

/// This theme stores palette numbers in the red channel, marked by a zero alpha.
fn ansi(c: syntect::highlighting::Color) -> Color {
    match c.a {
        0 => match c.r {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            n => Color::Indexed(n),
        },
        1 => Color::Reset,
        _ => Color::Rgb(c.r, c.g, c.b),
    }
}

fn hexdump(b: &[u8]) -> String {
    let mut s = String::from("Binary file, first 4 KB\n\n");
    for (i, c) in b.chunks(16).enumerate() {
        let hex: Vec<String> = c.iter().map(|x| format!("{x:02x}")).collect();
        let asc: String =
            c.iter().map(|&x| if (32..127).contains(&x) { x as char } else { '.' }).collect();
        s.push_str(&format!("{:06x}  {:<47}  {asc}\n", i * 16, hex.join(" ")));
    }
    s
}

fn dir_summary(p: &Path) -> Result<Preview> {
    let (mut dirs, mut files, mut bytes) = (0, 0, 0);
    let mut kinds: HashMap<String, (usize, u64)> = HashMap::new();
    let mut newest: Option<(SystemTime, String)> = None;
    for e in fs::read_dir(p)?.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            dirs += 1;
            continue;
        }
        files += 1;
        bytes += m.len();
        let path = e.path();
        let x = ext(&path);
        let k = kinds.entry(if x.is_empty() { "other".into() } else { x }).or_default();
        k.0 += 1;
        k.1 += m.len();
        if let Ok(t) = m.modified()
            && newest.as_ref().is_none_or(|n| t > n.0)
        {
            newest = Some((t, e.file_name().to_string_lossy().into_owned()));
        }
    }
    let n = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    let mut s = format!("{}, {}, {} directly inside\n", n(dirs, "folder"), n(files, "file"), human(bytes));
    if let Some((t, n)) = newest {
        s.push_str(&format!("Newest file: {} ({})\n", clean(&n), ago(t)));
    }
    let mut k: Vec<_> = kinds.into_iter().collect();
    k.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
    s.push('\n');
    for (x, (n, b)) in k {
        s.push_str(&format!("{:<12} {n:>6}  {:>10}\n", clean(&x), human(b)));
    }
    Ok(text(s, false))
}

pub fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

// ---------------------------------------------------------------- images

fn image_preview(p: &Path, max: (u32, u32)) -> Result<Preview> {
    let bytes = fs::metadata(p)?.len();
    let img = image::ImageReader::open(p)?
        .with_guessed_format()?
        .decode()
        .context("can't decode image (it may still be being written)")?;
    let orig = (img.width(), img.height());
    let (mw, mh) = (max.0.max(1), max.1.max(1));
    let img = if orig.0 > mw || orig.1 > mh {
        img.resize(mw, mh, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let size = (img.width(), img.height());
    let mut png = Vec::new();
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let enc = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub);
    if img.color().has_alpha() {
        img.to_rgba8().write_with_encoder(enc)?;
    } else {
        img.to_rgb8().write_with_encoder(enc)?;
    }
    Ok(Preview::Image { png, orig, size, bytes })
}

// ---------------------------------------------------------------- sqlite

fn sidecar(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

/// Opens a database strictly read-only.
///
/// A WAL database whose writer has exited has no `-wal` file, and a plain read-only
/// open then fails because SQLite wants to create one. `immutable` avoids that without
/// touching the folder. Connections are short-lived, so once the writer is back the
/// next query sees the `-wal` file and takes the normal, live path.
pub fn open_db(p: &Path) -> Result<Connection> {
    let mut head = [0u8; 20];
    fs::File::open(p)?.read_exact(&mut head).context("not a SQLite database")?;
    let idle = head[18] == 2 && !sidecar(p, "-wal").exists();
    let mut uri = String::from("file:");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' => {
                uri.push(b as char)
            }
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri.push_str(if idle { "?immutable=1" } else { "?mode=ro" });
    let mut c = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(Duration::from_millis(1500))?;
    let start = Instant::now();
    c.progress_handler(10_000, Some(move || start.elapsed() > QUERY_TIMEOUT))?;
    Ok(c)
}

pub fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

pub fn tables(p: &Path) -> Result<Vec<TableInfo>> {
    let c = open_db(p)?;
    let mut st = c.prepare("select name, type from sqlite_master where type in ('table','view')")?;
    let names: Vec<(String, String)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out: Vec<TableInfo> = names
        .into_iter()
        .map(|(name, ty)| {
            let view = ty == "view";
            let sql = format!(
                "select count(*) from (select 1 from {} limit {COUNT_LIMIT})",
                quote(&name)
            );
            let count =
                if view { None } else { c.query_row(&sql, [], |r| r.get(0)).ok() };
            let count = count.or_else(|| if view { None } else { bulk_count(&c, &name) });
            TableInfo { name, view, count }
        })
        .collect();
    // Tables with data first, then alphabetical.
    out.sort_by_key(|t| (t.internal(), t.view, t.count == Some(0), t.name.clone()));
    Ok(out)
}

fn cell(v: ValueRef) -> Cell {
    match v {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) => Some(clean(&String::from_utf8_lossy(t))),
        ValueRef::Blob(b) => Some(format!("<blob {}>", human(b.len() as u64))),
    }
}

pub fn query(p: &Path, sql: &str, max: usize) -> Result<Grid> {
    let c = open_db(p)?;
    run(&c, sql, max)
}

fn run(c: &Connection, sql: &str, max: usize) -> Result<Grid> {
    let mut st = c.prepare(sql)?;
    let cols: Vec<String> = st.column_names().into_iter().map(clean).collect();
    let mut g = Grid { cols, ..Default::default() };
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        if g.rows.len() == max {
            g.more = true;
            break;
        }
        g.rows.push((0..g.cols.len()).map(|i| r.get_ref(i).map(cell)).collect::<Result<_, _>>()?);
    }
    Ok(g)
}

/// One page of a table, newest rows first when it has a rowid.
pub fn rows(p: &Path, table: &TableInfo, offset: usize) -> Result<Grid> {
    let c = open_db(p)?;
    let t = quote(&table.name);
    let tail = format!("limit {} offset {offset}", PAGE + 1);
    if !table.view
        && let Ok(mut g) = run(&c, &format!("select * from {t} order by rowid desc {tail}"), PAGE)
    {
        g.newest = true;
        return Ok(g);
    }
    match run(&c, &format!("select * from {t} {tail}"), PAGE) {
        // screenpipe's `elements` is a virtual table only its own binary can read, but the
        // rows behind it are in Parquet files.
        Err(e) if e.to_string().contains("no such module") => {
            bulk_rows(p, &c, &table.name, offset)?.ok_or(e)
        }
        r => r,
    }
}

fn bulk_count(c: &Connection, table: &str) -> Option<i64> {
    let sql = "select sum(rows) from _bulk_files where table_name = ?1 and state = 'published'";
    c.query_row(sql, [table], |r| r.get(0)).ok().flatten()
}

fn bulk_files(c: &Connection, table: &str) -> Result<Vec<String>> {
    let mut st = c.prepare(
        "select path from _bulk_files where table_name = ?1 and state = 'published' order by id desc",
    )?;
    Ok(st.query_map([table], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// A page of a table read straight from its Parquet files, newest file first.
fn bulk_rows(db: &Path, c: &Connection, table: &str, offset: usize) -> Result<Option<Grid>> {
    let (Some(root), Ok(files)) = (data_root(db), bulk_files(c, table)) else { return Ok(None) };
    let mut out: Option<Grid> = None;
    let mut skip = offset;
    for f in files {
        let r = SerializedFileReader::new(fs::File::open(root.join(f))?)?;
        let n = r.metadata().file_metadata().num_rows() as usize;
        if skip >= n {
            skip -= n;
            continue;
        }
        let have = out.as_ref().map_or(0, |g| g.rows.len());
        let mut g = parquet_page(&r, skip, PAGE - have)?;
        skip = 0;
        match &mut out {
            Some(o) if o.cols == g.cols => {
                o.rows.append(&mut g.rows);
                o.more = g.more;
            }
            // Written by another version with other columns: leave it for the next page.
            Some(o) => o.more = true,
            None => out = Some(g),
        }
        if out.as_ref().is_some_and(|g| g.more || g.rows.len() >= PAGE) {
            break;
        }
    }
    if let Some(g) = &mut out {
        let total = bulk_count(c, table).unwrap_or(0) as usize;
        g.more = offset + g.rows.len() < total;
    }
    Ok(out)
}

/// screenpipe's data folder: the ancestor that holds `storage.json`.
fn data_root(db: &Path) -> Option<PathBuf> {
    db.ancestors().skip(1).take(5).find(|d| d.join("storage.json").is_file()).map(Into::into)
}

/// Newer screenpipe versions keep long text out of SQLite, in Parquet files that share
/// the row's id. Returns those extra columns for one row.
pub fn payload(db: &Path, table: &str, id: i64) -> Result<Vec<(String, Cell)>> {
    let Some(root) = data_root(db) else { return Ok(vec![]) };
    let c = open_db(db)?;
    let mut files: Vec<String> = vec![];
    if table == "frames" {
        let r = c.query_row(
            "select f.search_path, f.detail_path from frame_payloads p \
             join payload_files f on f.id = p.file_id where p.frame_id = ?1",
            [id],
            |r| Ok([r.get::<_, String>(0)?, r.get(1)?]),
        );
        files.extend(r.into_iter().flatten());
    } else if let Ok(f) = bulk_files(&c, table) {
        files = f;
    }
    let mut out = vec![];
    let mut opened = 0;
    for f in files {
        let path = root.join(&f);
        if Path::new(&f).components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue;
        }
        if opened == PAYLOAD_FILES {
            out.push(("(payload)".into(), Some(format!("not in the newest {PAYLOAD_FILES} files"))));
            break;
        }
        opened += 1;
        let hit = parquet_find(&path, id).unwrap_or_default();
        let found = !hit.is_empty();
        out.extend(hit.into_iter().filter(|(k, _)| k != "id" && k != "generation"));
        if found && table != "frames" {
            break;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- parquet

fn field(f: &Field) -> Cell {
    match f {
        Field::Null => None,
        Field::Str(s) => Some(clean(s)),
        Field::Bytes(b) => Some(match std::str::from_utf8(b.data()) {
            Ok(s) => clean(s),
            Err(_) => format!("<blob {}>", human(b.len() as u64)),
        }),
        o => Some(clean(&o.to_string())),
    }
}

pub fn parquet_rows(p: &Path, max: usize) -> Result<Grid> {
    parquet_page(&SerializedFileReader::new(fs::File::open(p)?)?, 0, max)
}

fn parquet_page(r: &SerializedFileReader<fs::File>, skip: usize, max: usize) -> Result<Grid> {
    let meta = r.metadata().file_metadata();
    let cols = meta.schema().get_fields().iter().map(|f| clean(f.name())).collect();
    let more = meta.num_rows() as usize > skip + max;
    let mut rows = vec![];
    for row in r.get_row_iter(None)?.skip(skip).take(max) {
        rows.push(row?.get_column_iter().map(|(_, f)| field(f)).collect());
    }
    Ok(Grid { cols, rows, more, newest: false })
}

fn parquet_find(p: &Path, id: i64) -> Result<Vec<(String, Cell)>> {
    let r = SerializedFileReader::new(fs::File::open(p)?)?;
    for g in 0..r.num_row_groups() {
        let rg = r.get_row_group(g)?;
        let col = rg
            .metadata()
            .columns()
            .iter()
            .find(|c| c.column_path().string() == "id")
            .ok_or_else(|| anyhow!("no id column"))?;
        if let Some(Statistics::Int64(s)) = col.statistics()
            && let (Some(lo), Some(hi)) = (s.min_opt(), s.max_opt())
            && !(*lo..=*hi).contains(&id)
        {
            continue;
        }
        for row in rg.get_row_iter(None)? {
            let row = row?;
            if row.get_column_iter().any(|(k, f)| k == "id" && *f == Field::Long(id)) {
                return Ok(row.get_column_iter().map(|(k, f)| (clean(k), field(f))).collect());
            }
        }
    }
    Ok(vec![])
}

// ---------------------------------------------------------------- discovery

/// Folders of generated files, which would bury everything else.
const SKIP: [&str; 7] =
    ["node_modules", ".git", "target", ".next", ".turbo", ".venv", "__pycache__"];

fn walk(dir: &Path, depth: usize, f: &mut impl FnMut(PathBuf)) {
    // macOS guards parts of ~/Library with permission prompts, and none of it is of interest.
    let home = std::env::var_os("HOME").is_some_and(|h| Path::new(&h) == dir);
    walk_in(dir, depth, home, &mut WALK_LIMIT.clone(), f)
}

fn walk_in(dir: &Path, depth: usize, home: bool, left: &mut usize, f: &mut impl FnMut(PathBuf)) {
    if depth == 0 {
        return;
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if *left == 0 {
            return;
        }
        *left -= 1;
        // file_type doesn't follow links, so the walk can't loop.
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            let n = e.file_name();
            if !SKIP.iter().any(|s| n == *s) && !(home && n == "Library") {
                walk_in(&e.path(), depth - 1, false, left, f);
            }
        } else if t.is_file() {
            f(e.path());
        }
    }
}

/// Every file under a folder, as NUL-separated relative paths, ready to feed to fzf.
pub struct Index {
    pub paths: Vec<u8>,
    pub count: usize,
}

pub fn index(root: &Path) -> Arc<Index> {
    use std::os::unix::ffi::OsStrExt;
    let mut v: Vec<(usize, Vec<u8>)> = vec![];
    walk(root, 24, &mut |p| {
        if let Ok(r) = p.strip_prefix(root) {
            v.push((r.components().count(), r.as_os_str().as_bytes().to_vec()));
        }
    });
    // With nothing typed yet, files near the top come first.
    v.sort();
    let mut paths = vec![];
    for (_, p) in &v {
        paths.extend_from_slice(p);
        paths.push(0);
    }
    Arc::new(Index { paths, count: v.len() })
}

fn fzf() -> Command {
    let dirs = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];
    // An app-launched block may not have Homebrew on its PATH.
    let found = std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .chain(dirs.iter().map(PathBuf::from))
        .map(|d| d.join("fzf"))
        .find(|p| p.is_file());
    Command::new(found.unwrap_or_else(|| "fzf".into()))
}

/// Ranks the files with fzf itself. Returns the best matches and how many there were.
pub fn fuzzy(ix: &Arc<Index>, query: &str) -> Result<(Vec<PathBuf>, usize)> {
    use std::os::unix::ffi::OsStrExt;
    let out = if query.trim().is_empty() {
        ix.paths.clone()
    } else {
        let mut c = fzf()
            .args(["--read0", "--print0", "--scheme=path"])
            .arg(format!("--filter={query}"))
            .env_remove("FZF_DEFAULT_OPTS")
            .env_remove("FZF_DEFAULT_OPTS_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("can't run fzf (install it with: brew install fzf)")?;
        let mut stdin = c.stdin.take().context("no stdin")?;
        let ix = ix.clone();
        // Fed from another thread so neither side can block on a full pipe.
        let feed = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &ix.paths));
        let out = c.wait_with_output()?;
        let _ = feed.join();
        // 1 means no match.
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(anyhow!("fzf failed ({})", out.status));
        }
        out.stdout
    };
    let all = || out.split(|&b| b == 0).filter(|p| !p.is_empty());
    let top = all().take(500).map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p))).collect();
    Ok((top, all().count()))
}

pub fn is_screenpipe(root: &Path) -> bool {
    root.join("storage.json").is_file()
        || root.join("db.sqlite").is_file()
        || root.file_name().is_some_and(|n| n == ".screenpipe")
}

/// The main database: the one storage.json names, then the older `db.sqlite`, then any.
pub fn find_db(root: &Path) -> Option<PathBuf> {
    if let Ok(s) = fs::read_to_string(root.join("storage.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&s)
        && let Some(i) = v["index"].as_str()
    {
        let p = root.join(i);
        if is_sqlite(&p) {
            return Some(p);
        }
    }
    let old = root.join("db.sqlite");
    if is_sqlite(&old) {
        return Some(old);
    }
    let mut all = vec![];
    walk(root, 5, &mut |p| {
        if matches!(ext(&p).as_str(), "sqlite" | "sqlite3" | "db") && is_sqlite(&p) {
            all.push(p);
        }
    });
    all.sort_by_key(|p| std::cmp::Reverse(fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
    all.into_iter().next()
}

/// Every image under the root, newest first, joined to its `frames` row when there is one.
pub fn shots(root: &Path, db: Option<&Path>) -> Vec<Shot> {
    let data = root.join("data");
    let mut paths = vec![];
    walk(if is_screenpipe(root) && data.is_dir() { &data } else { root }, 8, &mut |p| {
        if is_image(&p) {
            paths.push(p);
        }
    });
    let mut frames = HashMap::new();
    if let Some(db) = db
        && let Ok(g) = query(
            db,
            "select snapshot_path, id, app_name, window_name, capture_trigger from frames \
             where snapshot_path is not null order by id desc",
            20_000,
        )
    {
        for r in g.rows {
            let mut r = r.into_iter().map(Option::unwrap_or_default);
            let mut next = || r.next().unwrap_or_default();
            let path = next();
            let id = next().parse().unwrap_or(0);
            let info = FrameInfo { id, app: next(), window: next(), trigger: next() };
            frames.insert(path, info);
        }
    }
    let mut out: Vec<Shot> = paths
        .into_iter()
        .filter_map(|path| {
            let mtime = fs::metadata(&path).ok()?.modified().ok()?;
            let frame = frames.remove(path.to_string_lossy().as_ref());
            Some(Shot { path, mtime, frame })
        })
        .collect();
    out.sort_by(|a, b| b.mtime.cmp(&a.mtime).then(b.path.cmp(&a.path)));
    out
}

/// Changes whenever the database or its write-ahead log does.
pub fn stamp(p: &Path) -> Vec<Option<(SystemTime, u64)>> {
    [p.to_path_buf(), sidecar(p, "-wal")]
        .iter()
        .map(|p| fs::metadata(p).ok().and_then(|m| Some((m.modified().ok()?, m.len()))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rexfiles-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn listing(d: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn clean_strips_escapes() {
        assert_eq!(clean("\x1b[31mred\x1b[0m\ta\x07\x1b]0;t\x07z"), "red    a·z");
    }

    #[test]
    fn idle_wal_db_opens_without_leaving_files() {
        let d = tmp("idle # 100%");
        let p = d.join("a?b.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch("pragma journal_mode=wal; create table t(a); insert into t values (1),(2)")
            .unwrap();
        drop(c);
        assert_eq!(listing(&d), ["a?b.sqlite"]);
        let t = tables(&p).unwrap();
        assert_eq!(t[0].count, Some(2));
        let g = rows(&p, &t[0], 0).unwrap();
        assert_eq!(g.rows[0][0].as_deref(), Some("2"), "newest first");
        assert_eq!(listing(&d), ["a?b.sqlite"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn live_wal_db_shows_uncheckpointed_rows_and_refuses_writes() {
        let d = tmp("live");
        let p = d.join("db.sqlite");
        let w = Connection::open(&p).unwrap();
        w.execute_batch("pragma journal_mode=wal; create table t(a)").unwrap();
        let before = stamp(&p);
        w.execute_batch("insert into t values (7)").unwrap();
        assert_ne!(before, stamp(&p));
        assert_eq!(query(&p, "select a from t", 10).unwrap().rows, [[Some("7".to_string())]]);
        for sql in ["delete from t", "insert into t values (1)", "drop table t"] {
            assert!(query(&p, sql, 10).is_err(), "{sql} must fail");
        }
        assert_eq!(query(&p, "select a from t", 10).unwrap().rows.len(), 1);
        drop(w);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fuzzy_finds_files_and_skips_generated_ones() {
        let d = tmp("find");
        for f in ["src/main.rs", "docs/read me.md", "node_modules/x/main.rs", "a\nb.txt", ".env"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "x").unwrap();
        }
        let ix = index(&d);
        assert_eq!(ix.count, 4);
        let get = |q: &str| fuzzy(&ix, q).unwrap().0;
        assert_eq!(get("smn"), [PathBuf::from("src/main.rs")]);
        assert_eq!(get("rdme"), [PathBuf::from("docs/read me.md")]);
        assert_eq!(get("'b.txt"), [PathBuf::from("a\nb.txt")]);
        assert_eq!(get("--help").len(), 0, "a query is never read as an option");
        assert_eq!(get("zzzz").len(), 0);
        assert_eq!(fuzzy(&ix, "").unwrap().1, 4);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn highlights_without_changing_text() {
        let src = "use std::fs;\n\nfn main() { let s = \"hi\"; } // done";
        for name in ["a.rs", "a.ts", "Makefile", "a.unknown"] {
            let l = highlight(Path::new(name), src, false);
            let back: Vec<String> =
                l.iter().map(|l| l.iter().map(|s| s.1.as_str()).collect()).collect();
            assert_eq!(back.join("\n"), src, "{name}");
            let coloured = l.iter().flatten().any(|s| s.0 != Color::Reset);
            assert_eq!(coloured, name == "a.rs" || name == "a.ts" || coloured && name == "Makefile");
        }
    }

    #[test]
    fn paging_and_without_rowid() {
        let d = tmp("page");
        let p = d.join("db.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "create table w(k text primary key) without rowid; insert into w values ('x');
             create table n(a); with recursive s(i) as (select 1 union all select i+1 from s where i<450)
             insert into n select i from s; create view v as select * from n",
        )
        .unwrap();
        let ts = tables(&p).unwrap();
        let get = |n: &str| ts.iter().find(|t| t.name == n).unwrap();
        assert_eq!(rows(&p, get("w"), 0).unwrap().rows.len(), 1);
        let g = rows(&p, get("n"), 0).unwrap();
        assert!(g.more && g.rows.len() == PAGE);
        let g = rows(&p, get("n"), 400).unwrap();
        assert!(!g.more && g.rows.len() == 50);
        assert_eq!(rows(&p, get("v"), 0).unwrap().rows.len(), PAGE);
        fs::remove_dir_all(d).unwrap();
    }
}
