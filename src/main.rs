//! A file, database and screenshot browser that runs in a Rex terminal block.
mod data;
mod kitty;
mod md;
mod ui;

use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::{execute, queue, terminal};
use data::*;
use ratatui::layout::{Position, Rect};
use std::collections::HashSet;
use std::io::{Write, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Files,
    Db,
    Shots,
}

pub enum Job {
    File { path: PathBuf, px: (u32, u32) },
    Tables(PathBuf),
    /// `table: None` runs `sql`.
    Rows { key: u64, db: PathBuf, table: Option<TableInfo>, sql: String, offset: usize },
    Payload { key: u64, db: PathBuf, table: String, id: i64 },
    Shots { root: PathBuf, db: Option<PathBuf> },
    FindDb(PathBuf),
    Index(PathBuf),
    Fuzzy { ix: Arc<Index>, query: String },
}

pub enum Done {
    File { path: PathBuf, res: Result<Preview> },
    Tables { db: PathBuf, res: Result<Vec<TableInfo>> },
    Rows { key: u64, res: Result<Grid> },
    Payload { key: u64, res: Result<Vec<(String, Cell)>> },
    Shots { root: PathBuf, shots: Vec<Shot> },
    FindDb { root: PathBuf, db: Option<PathBuf> },
    Index { root: PathBuf, ix: Arc<Index> },
    Fuzzy { query: String, res: Result<(Vec<PathBuf>, usize)> },
}

fn work(job: Job) -> Done {
    match job {
        Job::File { path, px } => {
            let res = preview(&path, px);
            Done::File { path, res }
        }
        Job::Tables(db) => {
            let res = tables(&db);
            Done::Tables { db, res }
        }
        Job::Rows { key, db, table, sql, offset } => {
            let res = match table {
                Some(t) => rows(&db, &t, offset),
                None => query(&db, &sql, 1000),
            };
            Done::Rows { key, res }
        }
        Job::Payload { key, db, table, id } => Done::Payload { key, res: payload(&db, &table, id) },
        Job::Shots { root, db } => {
            let shots = shots(&root, db.as_deref());
            Done::Shots { root, shots }
        }
        Job::FindDb(root) => {
            let db = find_db(&root);
            Done::FindDb { root, db }
        }
        Job::Index(root) => {
            let ix = index(&root);
            Done::Index { root, ix }
        }
        Job::Fuzzy { ix, query } => {
            let res = fuzzy(&ix, &query);
            Done::Fuzzy { query, res }
        }
    }
}

/// Runs jobs off the UI thread. When several of one kind are queued only the last matters.
fn worker(done: Sender<Done>) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut queue = vec![first];
            while let Ok(j) = rx.try_recv() {
                queue.retain(|q| std::mem::discriminant(q) != std::mem::discriminant(&j));
                queue.push(j);
            }
            for j in queue {
                if done.send(work(j)).is_err() {
                    return;
                }
            }
        }
    });
    tx
}

pub struct Node {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub dir: bool,
    pub size: u64,
    pub mtime: SystemTime,
}

#[derive(Default)]
pub struct GridView {
    pub grid: Grid,
    pub sel: usize,
    pub top: usize,
    pub col: usize,
}

impl GridView {
    /// Swaps in fresh rows. The first row stays "newest"; any other keeps its content.
    fn replace(&mut self, grid: Grid) {
        let old = self.grid.rows.get(self.sel).cloned();
        self.sel = match old {
            Some(r) if self.sel > 0 => {
                grid.rows.iter().position(|x| *x == r).unwrap_or(self.sel)
            }
            _ => 0,
        }
        .min(grid.rows.len().saturating_sub(1));
        self.grid = grid;
    }
}

pub struct Record {
    pub fields: Vec<(String, Cell)>,
    pub image: Option<PathBuf>,
    pub scroll: usize,
    pub loading: bool,
}

/// The fuzzy finder, while it's open.
#[derive(Default)]
pub struct Find {
    pub query: String,
    pub ix: Option<Arc<Index>>,
    pub hits: Vec<PathBuf>,
    pub matched: usize,
    pub sel: usize,
    pub err: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Input {
    Filter,
    Sql,
}

/// Where things were last drawn, for the mouse and for sizing images.
#[derive(Default, Clone)]
pub struct Areas {
    pub tabs: Vec<(Rect, usize)>,
    pub list: Rect,
    pub list_top: usize,
    pub right: Rect,
    pub grid: Rect,
    pub image: Option<Rect>,
    pub image_max: Rect,
}

pub struct App {
    pub root: PathBuf,
    pub tab: Tab,
    pub right: bool,
    pub zoom: bool,
    pub help: bool,
    pub filter: String,
    pub input: Option<(Input, String)>,
    pub status: Option<(String, Instant)>,
    pub find: Option<Find>,

    pub expanded: HashSet<PathBuf>,
    pub nodes: Vec<Node>,
    pub file_sel: usize,
    pub by_time: bool,

    pub db: Option<PathBuf>,
    pub main_db: Option<PathBuf>,
    pub tables: Vec<TableInfo>,
    pub table_sel: usize,
    pub show_all: bool,
    pub rows: GridView,
    pub rows_err: Option<String>,
    pub rows_loading: bool,
    pub offset: usize,
    /// Set while the grid shows a query rather than the selected table.
    pub sql: Option<String>,
    pub sql_table: Option<String>,
    open_first: bool,
    key: u64,
    db_stamp: Vec<Option<(SystemTime, u64)>>,

    pub shots: Vec<Shot>,
    pub shots_ready: bool,
    shots_asked: Option<Instant>,
    /// When the last search for a database began, and whether it is still going.
    db_search: Option<(Instant, bool)>,
    pub shot_sel: usize,

    pub preview: Option<(PathBuf, Preview)>,
    pub preview_err: Option<(PathBuf, String)>,
    pub preview_rev: u64,
    pub file_grid: GridView,
    pub scroll: usize,
    pub stick: bool,
    pub record: Option<Record>,
    asked: Option<(PathBuf, (u32, u32), Option<(SystemTime, u64)>)>,

    pub areas: Areas,
    pub wrap: ui::WrapCache,
    /// Show Markdown as its source.
    pub raw: bool,
    /// A shade just off the background, when the terminal says what that is.
    pub surface: Option<ratatui::style::Color>,
    files_tx: Sender<Job>,
    db_tx: Sender<Job>,
    find_tx: Sender<Job>,
    last_click: Option<(Instant, u16, u16)>,
    quit: bool,
}

impl App {
    fn new(root: PathBuf, files_tx: Sender<Job>, db_tx: Sender<Job>, find_tx: Sender<Job>) -> Self {
        let mut a = App {
            expanded: HashSet::from([root.clone()]),
            root,
            tab: Tab::Files,
            right: false,
            zoom: false,
            help: false,
            filter: String::new(),
            input: None,
            status: None,
            find: None,
            nodes: vec![],
            file_sel: 0,
            by_time: false,
            db: None,
            main_db: None,
            tables: vec![],
            table_sel: 0,
            show_all: false,
            rows: GridView::default(),
            rows_err: None,
            rows_loading: false,
            offset: 0,
            sql: None,
            sql_table: None,
            open_first: false,
            key: 0,
            db_stamp: vec![],
            shots: vec![],
            shots_ready: false,
            shots_asked: None,
            db_search: None,
            shot_sel: 0,
            preview: None,
            preview_err: None,
            preview_rev: 0,
            file_grid: GridView::default(),
            scroll: 0,
            stick: false,
            record: None,
            asked: None,
            areas: Areas::default(),
            wrap: Default::default(),
            raw: false,
            surface: None,
            files_tx,
            db_tx,
            find_tx,
            last_click: None,
            quit: false,
        };
        a.scan();
        a
    }

    pub fn say(&mut self, s: impl Into<String>) {
        self.status = Some((s.into(), Instant::now()));
    }

    // ------------------------------------------------------------ lists

    fn scan(&mut self) {
        let keep = self.file().map(|n| n.path.clone());
        let mut nodes = vec![];
        self.scan_dir(&self.root, 0, &mut nodes);
        self.nodes = nodes;
        if let Some(p) = keep
            && let Some(i) = self.visible_files().iter().position(|&i| self.nodes[i].path == p)
        {
            self.file_sel = i;
        }
        self.clamp();
    }

    fn scan_dir(&self, dir: &Path, depth: usize, out: &mut Vec<Node>) {
        let mut v: Vec<Node> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let m = std::fs::metadata(&path).or_else(|_| e.metadata()).ok()?;
                Some(Node {
                    name: clean(&e.file_name().to_string_lossy()).replace('\n', "·"),
                    depth,
                    dir: m.is_dir(),
                    size: m.len(),
                    mtime: m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    path,
                })
            })
            .collect();
        if self.by_time {
            v.sort_by_key(|n| (!n.dir, std::cmp::Reverse(n.mtime)));
        } else {
            v.sort_by_cached_key(|n| (!n.dir, n.name.to_lowercase()));
        }
        for n in v {
            let open = n.dir && self.expanded.contains(&n.path);
            let p = n.path.clone();
            out.push(n);
            // Paths grow with each level, so a link cycle can't be expanded forever by itself.
            if open {
                self.scan_dir(&p, depth + 1, out);
            }
        }
    }

    fn hit(&self, s: &str) -> bool {
        self.filter.is_empty() || s.to_lowercase().contains(&self.filter.to_lowercase())
    }
    pub fn visible_files(&self) -> Vec<usize> {
        (0..self.nodes.len()).filter(|&i| self.hit(&self.nodes[i].name)).collect()
    }
    pub fn visible_tables(&self) -> Vec<usize> {
        (0..self.tables.len())
            .filter(|&i| {
                let t = &self.tables[i];
                let shown = self.show_all || !(t.internal() || t.count == Some(0));
                // A search looks through hidden tables too.
                if self.filter.is_empty() { shown } else { self.hit(&t.name) }
            })
            .collect()
    }
    pub fn visible_shots(&self) -> Vec<usize> {
        (0..self.shots.len())
            .filter(|&i| {
                let s = &self.shots[i];
                self.hit(&s.path.to_string_lossy())
                    || s.frame.as_ref().is_some_and(|f| self.hit(&f.app) || self.hit(&f.window))
            })
            .collect()
    }
    pub fn file(&self) -> Option<&Node> {
        self.visible_files().get(self.file_sel).map(|&i| &self.nodes[i])
    }
    pub fn table(&self) -> Option<&TableInfo> {
        self.visible_tables().get(self.table_sel).map(|&i| &self.tables[i])
    }
    pub fn shot(&self) -> Option<&Shot> {
        self.visible_shots().get(self.shot_sel).map(|&i| &self.shots[i])
    }
    fn list_len(&self) -> usize {
        match self.tab {
            Tab::Files => self.visible_files().len(),
            Tab::Db => self.visible_tables().len(),
            Tab::Shots => self.visible_shots().len(),
        }
    }
    pub fn list_sel(&self) -> usize {
        match self.tab {
            Tab::Files => self.file_sel,
            Tab::Db => self.table_sel,
            Tab::Shots => self.shot_sel,
        }
    }
    fn clamp(&mut self) {
        self.file_sel = self.file_sel.min(self.visible_files().len().saturating_sub(1));
        self.table_sel = self.table_sel.min(self.visible_tables().len().saturating_sub(1));
        self.shot_sel = self.shot_sel.min(self.visible_shots().len().saturating_sub(1));
    }
    fn select(&mut self, i: usize) {
        let i = i.min(self.list_len().saturating_sub(1));
        let changed = i != self.list_sel();
        match self.tab {
            Tab::Files => self.file_sel = i,
            Tab::Db => self.table_sel = i,
            Tab::Shots => self.shot_sel = i,
        }
        if changed || (self.tab == Tab::Db && self.sql.is_some()) {
            self.selection_changed();
        }
    }
    fn selection_changed(&mut self) {
        self.record = None;
        self.scroll = 0;
        if self.tab == Tab::Db {
            self.sql = None;
            self.offset = 0;
            self.rows = GridView::default();
            self.load_rows();
        }
    }

    // ------------------------------------------------------------ jobs

    fn load_tables(&mut self) {
        if let Some(db) = self.db.clone() {
            self.db_stamp = stamp(&db);
            let _ = self.db_tx.send(Job::Tables(db));
        }
    }

    fn load_rows(&mut self) {
        let Some(db) = self.db.clone() else { return };
        let table = if self.sql.is_some() { None } else { self.table().cloned() };
        if table.is_none() && self.sql.is_none() {
            return;
        }
        self.key += 1;
        self.rows_loading = true;
        self.rows_err = None;
        let sql = self.sql.clone().unwrap_or_default();
        let _ = self.db_tx.send(Job::Rows { key: self.key, db, table, sql, offset: self.offset });
    }

    pub fn searching_db(&self) -> bool {
        self.db_search.is_none_or(|s| s.1)
    }

    /// Looks for the folder's main database, only once a view needs it.
    fn look_for_db(&mut self) {
        let wait = match self.db_search {
            Some((_, true)) => true,
            Some((at, _)) => at.elapsed() < Duration::from_secs(5),
            None => false,
        };
        if self.main_db.is_none() && !wait {
            self.db_search = Some((Instant::now(), true));
            let _ = self.db_tx.send(Job::FindDb(self.root.clone()));
        }
    }

    fn load_shots(&mut self) {
        // Not again before the last look has finished.
        if self.shots_asked.is_some() {
            return;
        }
        self.shots_asked = Some(Instant::now());
        let _ = self.db_tx.send(Job::Shots { root: self.root.clone(), db: self.main_db.clone() });
    }

    /// The file the right pane should be previewing.
    pub fn target(&self) -> Option<PathBuf> {
        if let Some(r) = &self.record {
            // A row opened from a Parquet file keeps that file as the preview.
            if r.image.is_some() || self.tab != Tab::Files {
                return r.image.clone();
            }
        }
        if let Some(f) = &self.find {
            return f.hits.get(f.sel).map(|p| self.root.join(p));
        }
        match self.tab {
            Tab::Files => self.file().map(|n| n.path.clone()),
            Tab::Shots => self.shot().map(|s| s.path.clone()),
            Tab::Db => None,
        }
    }

    /// Asks for a new preview when the target, its content, or the space for it changed.
    fn sync_preview(&mut self) {
        let Some(path) = self.target() else {
            self.asked = None;
            return;
        };
        let (cw, ch) = kitty::cell_px();
        let a = self.areas.image_max;
        let px = if is_image(&path) {
            (a.width as u32 * cw, a.height as u32 * ch)
        } else {
            (0, 0)
        };
        let meta = std::fs::metadata(&path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        let want = (path, px, meta);
        if self.asked.as_ref() != Some(&want) {
            let _ = self.files_tx.send(Job::File { path: want.0.clone(), px });
            self.asked = Some(want);
        }
    }

    fn receive(&mut self, d: Done) {
        match d {
            Done::File { path, res } => {
                if self.asked.as_ref().map(|a| &a.0) != Some(&path) {
                    return;
                }
                let same = self.preview.as_ref().is_some_and(|p| p.0 == path);
                self.preview_rev += 1;
                match res {
                    Ok(mut p) => {
                        if !same {
                            self.scroll = 0;
                            self.file_grid = GridView::default();
                            self.stick = matches!(p, Preview::Text { tail: true, .. });
                        }
                        if let Preview::Grid(g) = &mut p {
                            self.file_grid.replace(std::mem::take(g));
                        }
                        self.preview = Some((path, p));
                        self.preview_err = None;
                    }
                    Err(e) => {
                        self.preview = None;
                        self.preview_err = Some((path, clean(&format!("{e:#}"))));
                    }
                }
            }
            Done::Tables { db, res } => {
                if self.db.as_ref() != Some(&db) {
                    return;
                }
                match res {
                    Ok(t) => {
                        let keep = self.table().map(|t| t.name.clone());
                        let first = self.tables.is_empty();
                        self.tables = t;
                        let vis = self.visible_tables();
                        let find =
                            |n: &str| vis.iter().position(|&i| self.tables[i].name == n);
                        let want = if first { Some("frames".to_string()) } else { keep };
                        if let Some(i) = want.and_then(|n| find(&n)) {
                            self.table_sel = i;
                        }
                        self.clamp();
                        self.load_rows();
                    }
                    Err(e) => self.rows_err = Some(clean(&format!("{e:#}"))),
                }
            }
            Done::Rows { key, res } => {
                if key != self.key {
                    return;
                }
                self.rows_loading = false;
                match res {
                    Ok(g) => {
                        self.rows.replace(g);
                        self.rows_err = None;
                        if std::mem::take(&mut self.open_first) {
                            self.open_record();
                        }
                    }
                    Err(e) => {
                        self.rows.grid = Grid::default();
                        self.rows_err = Some(clean(&format!("{e:#}")));
                    }
                }
            }
            Done::Payload { key, res } => {
                if let Some(r) = &mut self.record
                    && key == self.key
                {
                    r.loading = false;
                    match res {
                        Ok(f) => {
                            for (k, v) in f {
                                match r.fields.iter_mut().find(|(n, _)| *n == k) {
                                    Some(x) if x.1.is_none() => x.1 = v,
                                    Some(_) => {}
                                    None => r.fields.push((k, v)),
                                }
                            }
                        }
                        Err(e) => {
                            let e = clean(&format!("{e:#}"));
                            r.fields.push(("(payload error)".into(), Some(e)));
                        }
                    }
                    self.preview_rev += 1;
                }
            }
            Done::FindDb { root, db } => {
                if root != self.root {
                    return;
                }
                self.db_search = Some((Instant::now(), false));
                self.main_db = db;
                if self.db.is_none() && self.main_db.is_some() {
                    self.db = self.main_db.clone();
                    if self.tab == Tab::Db {
                        self.load_tables();
                    }
                }
            }
            Done::Index { root, ix } => {
                if root == self.root
                    && let Some(f) = &mut self.find
                {
                    f.ix = Some(ix);
                    self.search();
                }
            }
            Done::Fuzzy { query, res } => {
                if let Some(f) = &mut self.find
                    && f.query == query
                {
                    match res {
                        Ok((hits, n)) => (f.hits, f.matched, f.err) = (hits, n, None),
                        Err(e) => {
                            (f.hits, f.matched) = (vec![], 0);
                            f.err = Some(clean(&format!("{e:#}")));
                        }
                    }
                    f.sel = 0;
                }
            }
            Done::Shots { root, shots: s } => {
                self.shots_asked = None;
                if root != self.root {
                    return;
                }
                let keep = self.shot().map(|s| s.path.clone());
                let follow = self.shot_sel == 0;
                self.shots = s;
                self.shots_ready = true;
                if !follow
                    && let Some(p) = keep
                    && let Some(i) =
                        self.visible_shots().iter().position(|&i| self.shots[i].path == p)
                {
                    self.shot_sel = i;
                }
                self.clamp();
            }
        }
    }

    /// Picks up changes made by other programs, once a second.
    fn tick(&mut self) {
        match self.tab {
            Tab::Files => self.scan(),
            Tab::Shots => {
                self.look_for_db();
                self.load_shots();
            }
            Tab::Db => {
                self.look_for_db();
                // An open row stays as it was, so it doesn't change while being read.
                if self.record.is_none()
                    && !self.rows_loading
                    && self.db.as_ref().is_some_and(|d| stamp(d) != self.db_stamp)
                {
                    self.load_tables();
                }
            }
        }
    }

    // ------------------------------------------------------------ actions

    fn go(&mut self, t: Tab) {
        if self.tab == t {
            return;
        }
        self.tab = t;
        self.filter.clear();
        self.clamp();
        self.record = None;
        self.right = false;
        self.scroll = 0;
        match t {
            Tab::Files => self.scan(),
            Tab::Db => {
                self.look_for_db();
                self.load_tables();
            }
            Tab::Shots => {
                self.look_for_db();
                self.load_shots();
            }
        }
    }

    fn open_find(&mut self) {
        self.go(Tab::Files);
        self.record = None;
        self.right = false;
        self.zoom = false;
        self.find = Some(Find::default());
        let _ = self.find_tx.send(Job::Index(self.root.clone()));
    }

    fn search(&mut self) {
        if let Some(f) = &self.find
            && let Some(ix) = f.ix.clone()
        {
            let _ = self.find_tx.send(Job::Fuzzy { ix, query: f.query.clone() });
        }
    }

    /// Selects a file in the tree, opening the folders above it.
    fn reveal(&mut self, p: &Path) {
        self.find = None;
        for d in p.ancestors().skip(1).take_while(|d| d.starts_with(&self.root)) {
            self.expanded.insert(d.to_path_buf());
        }
        self.scan();
        if let Some(i) = self.nodes.iter().position(|n| n.path == p) {
            self.file_sel = i;
        }
    }

    fn accept_find(&mut self) {
        let Some(p) = self.target() else { return };
        self.reveal(&p);
        // An image is already on show; anything else is ready to read.
        if !is_image(&p) {
            self.open_selected_file();
        }
    }

    /// Moves up to the parent folder, keeping the old one selected.
    fn go_up(&mut self) {
        let old = self.root.clone();
        let Some(up) = old.parent() else { return };
        self.root = up.to_path_buf();
        self.expanded.insert(self.root.clone());
        (self.main_db, self.db, self.db_search) = (None, None, None);
        self.tables.clear();
        self.rows = GridView::default();
        self.sql = None;
        self.shots.clear();
        self.shots_ready = false;
        self.reveal(&old);
    }

    fn find_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = (self.areas.right.height as isize / 2).max(1);
        let Some(f) = &mut self.find else { return };
        let last = f.hits.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => self.find = None,
            KeyCode::Char('c') if ctrl => self.find = None,
            KeyCode::Enter => self.accept_find(),
            KeyCode::Down => f.sel = (f.sel + 1).min(last),
            KeyCode::Char('n' | 'j') if ctrl => f.sel = (f.sel + 1).min(last),
            KeyCode::Up => f.sel = f.sel.saturating_sub(1),
            KeyCode::Char('p' | 'k') if ctrl => f.sel = f.sel.saturating_sub(1),
            KeyCode::PageDown => self.scroll_preview(page),
            KeyCode::PageUp => self.scroll_preview(-page),
            _ => {
                match k.code {
                    KeyCode::Char('u') if ctrl => f.query.clear(),
                    KeyCode::Char('w') if ctrl => cut_word(&mut f.query),
                    KeyCode::Backspace => {
                        f.query.pop();
                    }
                    KeyCode::Char(c) if !ctrl => f.query.push(c),
                    _ => return,
                }
                self.search();
            }
        }
    }

    fn scroll_preview(&mut self, d: isize) {
        self.scroll = self.scroll.saturating_add_signed(d);
        self.stick = false;
    }

    fn open_db_file(&mut self, p: PathBuf) {
        if self.db.as_ref() != Some(&p) {
            self.db = Some(p);
            self.tables.clear();
            self.rows = GridView::default();
            self.table_sel = 0;
            self.offset = 0;
            self.sql = None;
        }
        self.go(Tab::Db);
    }

    /// The grid the right pane shows, if it shows one.
    pub fn grid(&mut self) -> Option<&mut GridView> {
        match self.tab {
            Tab::Db => Some(&mut self.rows),
            Tab::Files => match &self.preview {
                Some((_, Preview::Grid(_))) => Some(&mut self.file_grid),
                _ => None,
            },
            Tab::Shots => None,
        }
    }

    fn open_record(&mut self) {
        let root = self.root.clone();
        let Some(g) = self.grid() else { return };
        let Some(row) = g.grid.rows.get(g.sel) else { return };
        let fields: Vec<(String, Cell)> =
            g.grid.cols.iter().cloned().zip(row.iter().cloned()).collect();
        let image = fields.iter().find_map(|(_, v)| {
            let p = Path::new(v.as_deref()?);
            (is_image(p) && v.as_ref()?.len() < 1024).then(|| root.join(p)).filter(|p| p.is_file())
        });
        let id = fields
            .iter()
            .find(|(k, _)| k == "id")
            .and_then(|(_, v)| v.as_ref()?.parse::<i64>().ok());
        let table = match (&self.sql, self.tab) {
            (_, Tab::Files) => None,
            (Some(_), _) => self.sql_table.clone(),
            (None, _) => self.table().map(|t| t.name.clone()),
        };
        let mut loading = false;
        if let (Some(id), Some(table), Some(db)) = (id, table, self.db.clone()) {
            self.key += 1;
            loading = self.db_tx.send(Job::Payload { key: self.key, db, table, id }).is_ok();
        }
        self.record = Some(Record { fields, image, scroll: 0, loading });
        self.preview_rev += 1;
        self.right = true;
    }

    fn run_sql(&mut self, sql: String, table: Option<String>) {
        self.sql = Some(sql);
        self.sql_table = table;
        self.record = None;
        self.rows = GridView::default();
        self.offset = 0;
        self.load_rows();
        self.right = true;
    }

    fn enter(&mut self) {
        if self.right {
            if self.record.is_none() && self.grid().is_some() {
                self.open_record();
            } else if self.tab == Tab::Files {
                self.open_selected_file();
            }
            return;
        }
        match self.tab {
            Tab::Files => {
                let Some(n) = self.file() else { return };
                if n.dir {
                    let p = n.path.clone();
                    if !self.expanded.remove(&p) {
                        self.expanded.insert(p);
                    }
                    self.scan();
                } else {
                    self.open_selected_file();
                }
            }
            Tab::Db => self.right = true,
            Tab::Shots => {
                let Some(s) = self.shot() else { return };
                match &s.frame {
                    Some(f) => {
                        let sql = format!("select * from frames where id = {}", f.id);
                        self.db = self.main_db.clone();
                        self.go(Tab::Db);
                        self.open_first = true;
                        self.run_sql(sql, Some("frames".into()));
                    }
                    None => self.say("No frames row points at this image"),
                }
            }
        }
    }

    fn open_selected_file(&mut self) {
        let Some(p) = self.file().filter(|n| !n.dir).map(|n| n.path.clone()) else { return };
        if is_sqlite(&p) {
            self.open_db_file(p);
        } else if is_image(&p) {
            self.zoom = !self.zoom;
        } else {
            self.right = true;
        }
    }

    fn escape(&mut self) {
        if self.record.take().is_some() {
            self.preview_rev += 1;
        } else if self.zoom {
            self.zoom = false;
        } else if self.right {
            self.right = false;
        } else if !self.filter.is_empty() {
            self.filter.clear();
            self.clamp();
            self.selection_changed();
        } else if self.tab == Tab::Db && self.sql.is_some() {
            self.selection_changed();
        }
    }

    fn step(&mut self, d: isize) {
        let add = |x: usize| x.saturating_add_signed(d);
        if !self.right {
            return self.select(add(self.list_sel()));
        }
        if let Some(r) = &mut self.record {
            r.scroll = add(r.scroll);
            return;
        }
        if let Some(g) = self.grid() {
            g.sel = add(g.sel).min(g.grid.rows.len().saturating_sub(1));
            return;
        }
        if self.tab == Tab::Shots {
            return self.select(add(self.shot_sel));
        }
        // Drawing turns sticking back on when the end is reached.
        self.scroll_preview(d);
    }

    fn sideways(&mut self, right: bool) {
        if !self.right {
            if self.tab == Tab::Files
                && let Some(n) = self.file()
            {
                let (p, dir) = (n.path.clone(), n.dir);
                let open = self.expanded.contains(&p);
                if right && dir {
                    if open {
                        self.step(1);
                    } else {
                        self.expanded.insert(p);
                        self.scan();
                    }
                    return;
                }
                if !right {
                    if dir && open {
                        self.expanded.remove(&p);
                        self.scan();
                    } else if let Some(i) = self
                        .visible_files()
                        .iter()
                        .position(|&i| Some(self.nodes[i].path.as_path()) == p.parent())
                    {
                        self.select(i);
                    }
                    return;
                }
            }
            self.right |= right;
            return;
        }
        if self.record.is_none()
            && let Some(g) = self.grid()
        {
            if right {
                g.col = (g.col + 1).min(g.grid.cols.len().saturating_sub(1));
                return;
            }
            if g.col > 0 {
                g.col -= 1;
                return;
            }
        }
        if !right {
            if self.record.is_some() { self.escape() } else { self.right = false }
        }
    }

    /// n / p: the next row while reading one, otherwise the next page of a table.
    fn turn(&mut self, fwd: bool) {
        if self.record.is_some() {
            if let Some(g) = self.grid() {
                let to = g.sel.saturating_add_signed(if fwd { 1 } else { -1 });
                if to != g.sel && to < g.grid.rows.len() {
                    g.sel = to;
                    self.open_record();
                }
            }
        } else if self.tab == Tab::Db && self.sql.is_none() && !self.rows_loading {
            let to = if fwd && self.rows.grid.more {
                self.offset + PAGE
            } else if !fwd {
                self.offset.saturating_sub(PAGE)
            } else {
                self.offset
            };
            if to != self.offset {
                self.offset = to;
                self.rows.sel = 0;
                self.rows.top = 0;
                self.load_rows();
            }
        }
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.target().or_else(|| if self.tab == Tab::Db { self.db.clone() } else { None })
    }

    fn copy(&mut self) {
        let fields = self.record.as_ref().map(|r| r.fields.clone()).or_else(|| {
            let right = self.right;
            let g = self.grid()?;
            let row = g.grid.rows.get(g.sel).filter(|_| right)?;
            Some(g.grid.cols.iter().cloned().zip(row.iter().cloned()).collect())
        });
        let (what, text) = match fields {
            Some(f) => {
                let m: serde_json::Map<String, serde_json::Value> =
                    f.into_iter().map(|(k, v)| (k, v.into())).collect();
                ("row as JSON", serde_json::to_string_pretty(&m).unwrap_or_default())
            }
            None => match self.current_path() {
                Some(p) => ("path", p.to_string_lossy().into_owned()),
                None => return,
            },
        };
        let ok = Command::new("pbcopy").stdin(Stdio::piped()).spawn().and_then(|mut c| {
            if let Some(mut i) = c.stdin.take() {
                i.write_all(text.as_bytes())?;
            }
            c.wait()
        });
        self.say(match ok {
            Ok(s) if s.success() => format!("Copied {what}"),
            _ => "Couldn't copy".into(),
        });
    }

    fn launch(&mut self, reveal: bool) {
        let Some(p) = self.current_path() else { return };
        let mut c = Command::new("open");
        if reveal {
            c.arg("-R");
        }
        c.arg(&p).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match c.status() {
            Ok(s) if s.success() => {
                self.say(if reveal { "Revealed in Finder" } else { "Opened in default app" })
            }
            _ => self.say("Couldn't open it"),
        }
    }

    fn key(&mut self, k: KeyEvent) {
        if self.find.is_some() {
            return self.find_key(k);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if let Some((kind, mut s)) = self.input.take() {
            match k.code {
                KeyCode::Esc => {
                    if kind == Input::Filter {
                        self.set_filter(String::new());
                    }
                    return;
                }
                KeyCode::Char('c') if ctrl => return,
                KeyCode::Enter => {
                    if kind == Input::Sql && !s.trim().is_empty() {
                        self.run_sql(s, None);
                    }
                    return;
                }
                KeyCode::Char('u') if ctrl => s.clear(),
                KeyCode::Char('w') if ctrl => {
                    cut_word(&mut s);
                }
                KeyCode::Backspace => {
                    s.pop();
                }
                KeyCode::Char(c) if !ctrl => s.push(c),
                _ => {}
            }
            if kind == Input::Filter {
                self.set_filter(s.clone());
            }
            self.input = Some((kind, s));
            return;
        }
        if self.help {
            self.help = false;
            return;
        }
        let page = (self.areas.list.height as isize / 2).max(1);
        match k.code {
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Char('p') if ctrl => self.open_find(),
            KeyCode::Char('d') if ctrl => self.step(page),
            KeyCode::Char('u') if ctrl => self.step(-page),
            _ if ctrl => {}
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('1') => self.go(Tab::Files),
            KeyCode::Char('2') => self.go(Tab::Db),
            KeyCode::Char('3') => self.go(Tab::Shots),
            KeyCode::Tab => self.right = !self.right,
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.step(page),
            KeyCode::PageUp => self.step(-page),
            KeyCode::Home | KeyCode::Char('g') => self.step(-1_000_000_000),
            KeyCode::End | KeyCode::Char('G') => self.step(1_000_000_000),
            KeyCode::Right | KeyCode::Char('l') => self.sideways(true),
            KeyCode::Left | KeyCode::Char('h') => self.sideways(false),
            KeyCode::Enter => self.enter(),
            KeyCode::Esc => self.escape(),
            KeyCode::Char('n') => self.turn(true),
            KeyCode::Char('p') => self.turn(false),
            KeyCode::Char('z') => self.zoom = !self.zoom,
            KeyCode::Char('/') if self.tab == Tab::Files => self.open_find(),
            KeyCode::Backspace | KeyCode::Char('-') if self.tab == Tab::Files => self.go_up(),
            KeyCode::Char('/') => {
                self.right = false;
                self.input = Some((Input::Filter, self.filter.clone()));
            }
            KeyCode::Char(':') => {
                self.go(Tab::Db);
                if self.db.is_none() {
                    self.say("No database found here yet");
                    return;
                }
                let s = self.sql.clone().or_else(|| {
                    Some(format!("select * from {} limit 50", quote(&self.table()?.name)))
                });
                self.input = Some((Input::Sql, s.unwrap_or_else(|| "select ".into())));
            }
            KeyCode::Char('a') if self.tab == Tab::Db => {
                let keep = self.table().map(|t| t.name.clone());
                self.show_all = !self.show_all;
                let i = self
                    .visible_tables()
                    .iter()
                    .position(|&i| Some(&self.tables[i].name) == keep.as_ref());
                match i {
                    Some(i) => self.table_sel = i,
                    None => {
                        self.table_sel = 0;
                        self.selection_changed();
                    }
                }
            }
            KeyCode::Char('s') if self.tab == Tab::Files => {
                self.by_time = !self.by_time;
                self.scan();
                self.say(if self.by_time { "Sorted newest first" } else { "Sorted by name" });
            }
            KeyCode::Char('m') if self.is_markdown() => {
                self.raw = !self.raw;
                self.scroll = 0;
                self.preview_rev += 1;
            }
            KeyCode::Char('o') => self.launch(false),
            KeyCode::Char('r') => self.launch(true),
            KeyCode::Char('y') => self.copy(),
            _ => {}
        }
    }

    pub fn is_markdown(&self) -> bool {
        matches!(&self.preview, Some((_, Preview::Text { markdown: Some(_), .. })))
    }

    fn set_filter(&mut self, s: String) {
        if s == self.filter {
            return;
        }
        self.filter = s;
        match self.tab {
            Tab::Files => self.file_sel = 0,
            Tab::Db => self.table_sel = 0,
            Tab::Shots => self.shot_sel = 0,
        }
        self.selection_changed();
    }

    fn mouse(&mut self, m: event::MouseEvent) {
        let at = Position::new(m.column, m.row);
        let a = self.areas.clone();
        if let Some(f) = &mut self.find {
            let last = f.hits.len().saturating_sub(1);
            match m.kind {
                MouseEventKind::ScrollDown if a.right.contains(at) => self.scroll_preview(3),
                MouseEventKind::ScrollUp if a.right.contains(at) => self.scroll_preview(-3),
                MouseEventKind::ScrollDown => f.sel = (f.sel + 1).min(last),
                MouseEventKind::ScrollUp => f.sel = f.sel.saturating_sub(1),
                MouseEventKind::Down(MouseButton::Left) if a.list.contains(at) => {
                    let i = a.list_top + (m.row - a.list.y) as usize;
                    // A second click on the selected file opens it.
                    if i == f.sel {
                        self.accept_find();
                    } else if i <= last {
                        f.sel = i;
                    }
                }
                _ => {}
            }
            return;
        }
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let d = if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 };
                let was = self.right;
                if a.right.contains(at) {
                    self.right = true;
                } else if a.list.contains(at) {
                    self.right = false;
                } else {
                    return;
                }
                // One screenshot per notch, or they fly past.
                self.step(if self.tab == Tab::Shots && self.record.is_none() { d / 3 } else { d });
                self.right = was;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.input = None;
                self.help = false;
                let double = self.last_click.take().is_some_and(|(t, x, y)| {
                    t.elapsed() < Duration::from_millis(400) && (x, y) == (m.column, m.row)
                });
                if !double {
                    self.last_click = Some((Instant::now(), m.column, m.row));
                }
                if let Some((_, i)) = a.tabs.iter().find(|(r, _)| r.contains(at)) {
                    self.go([Tab::Files, Tab::Db, Tab::Shots][*i]);
                } else if a.list.contains(at) {
                    let i = a.list_top + (m.row - a.list.y) as usize;
                    if i >= self.list_len() {
                        return;
                    }
                    self.right = false;
                    self.select(i);
                    if double || (self.tab == Tab::Files && self.file().is_some_and(|n| n.dir)) {
                        self.enter();
                    }
                } else if a.right.contains(at) {
                    self.right = true;
                    if self.record.is_none()
                        && a.grid.contains(at)
                        && let Some(g) = self.grid()
                    {
                        let i = g.top + (m.row - a.grid.y) as usize;
                        if i < g.grid.rows.len() {
                            g.sel = i;
                            if double {
                                self.open_record();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn cut_word(s: &mut String) {
    let keep = s.trim_end().rfind([' ', '/']).map_or(0, |i| i + 1);
    s.truncate(keep);
}

/// The image on screen: file, revision, and place.
type Shown = (u32, u64, Rect);

fn draw(term: &mut ratatui::DefaultTerminal, app: &mut App, shown: &mut Option<Shown>) -> Result<()> {
    queue!(stdout(), terminal::BeginSynchronizedUpdate)?;
    term.draw(|f| ui::draw(f, app))?;
    let mut out = stdout().lock();
    let want = match (&app.preview, app.areas.image) {
        (Some((_, Preview::Image { png, size, .. })), Some(area)) => Some((png, *size, area)),
        _ => None,
    };
    if want.as_ref().map(|w| (app.preview_rev, w.2)) != shown.map(|s| (s.1, s.2)) {
        let old = shown.take();
        if let Some((png, size, area)) = want {
            // Alternate ids so the new image is up before the old one goes.
            let id = if old.is_some_and(|o| o.0 == 7101) { 7102 } else { 7101 };
            kitty::show(&mut out, id, png, size, area)?;
            *shown = Some((id, app.preview_rev, area));
        }
        if let Some(o) = old {
            kitty::hide(&mut out, o.0)?;
        }
    }
    queue!(out, terminal::EndSynchronizedUpdate)?;
    out.flush()?;
    Ok(())
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App, rx: Receiver<Done>) -> Result<()> {
    let mut shown = None;
    let mut dirty = true;
    let mut last_tick = Instant::now();
    while !app.quit {
        if dirty {
            draw(term, app, &mut shown)?;
            // Drawing decides how much room an image has, so ask afterwards.
            app.sync_preview();
            dirty = false;
        }
        if event::poll(Duration::from_millis(25))? {
            // Take everything that's waiting before drawing again.
            while event::poll(Duration::ZERO)? {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
                    Event::Mouse(m) if !matches!(m.kind, MouseEventKind::Moved) => app.mouse(m),
                    Event::Paste(s) => {
                        for c in s.chars().filter(|c| !c.is_control()) {
                            if app.input.is_some() || app.find.is_some() {
                                app.key(KeyEvent::from(KeyCode::Char(c)));
                            }
                        }
                    }
                    Event::Resize(..) => {
                        // A resize clears the screen, images included.
                        if let Some((id, ..)) = shown.take() {
                            kitty::hide(&mut stdout(), id)?;
                        }
                    }
                    _ => {}
                }
                dirty = true;
            }
        }
        while let Ok(d) = rx.try_recv() {
            app.receive(d);
            dirty = true;
        }
        if app.status.as_ref().is_some_and(|s| s.1.elapsed() > Duration::from_secs(3)) {
            app.status = None;
            dirty = true;
        }
        if last_tick.elapsed() > Duration::from_secs(1) {
            app.tick();
            last_tick = Instant::now();
            dirty = true;
        }
    }
    if let Some((id, ..)) = shown {
        kitty::hide(&mut stdout(), id)?;
    }
    Ok(())
}

const USAGE: &str = "rexfiles [FOLDER | FILE]

Browse files, SQLite databases and screenshots in a terminal block.
Opens the current folder when no path is given. Nothing is ever modified.";

fn main() -> Result<()> {
    let arg = std::env::args_os().nth(1);
    if arg.as_ref().is_some_and(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let path = match arg {
        Some(a) => PathBuf::from(a),
        None => std::env::current_dir()?,
    };
    let path = path.canonicalize().with_context(|| format!("can't open {}", path.display()))?;
    let (root, file) = if path.is_dir() {
        (path, None)
    } else {
        (path.parent().context("no parent folder")?.to_path_buf(), Some(path))
    };
    let (tx, rx) = channel();
    // Separate threads, so a slow query or a big folder never holds up a preview.
    let mut app = App::new(root, worker(tx.clone()), worker(tx.clone()), worker(tx));
    if let Some(f) = file {
        app.reveal(&f);
        if is_sqlite(&f) {
            app.main_db = Some(f.clone());
            app.open_db_file(f);
        }
    }
    app.surface = kitty::background().map(|(r, g, b)| {
        // Towards white on a dark theme, towards black on a light one.
        let to = if r as u32 + g as u32 + b as u32 > 382 { 0.0 } else { 255.0 };
        let mix = |c: u8| (c as f32 + (to - c as f32) * 0.08) as u8;
        ratatui::style::Color::Rgb(mix(r), mix(g), mix(b))
    });
    let mut term = ratatui::init();
    execute!(stdout(), EnableMouseCapture, event::EnableBracketedPaste, terminal::SetTitle("rexfiles"))?;
    let res = run(&mut term, &mut app, rx);
    let _ = execute!(stdout(), DisableMouseCapture, event::DisableBracketedPaste);
    ratatui::restore();
    res
}
