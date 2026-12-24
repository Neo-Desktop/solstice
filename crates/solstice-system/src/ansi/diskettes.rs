//! A System/38's diskette drive in the terminal panel: `d` opens it in place of the glass, the
//! magazines' slots and the I/O slots in a grid.  The arrows choose a place (a magazine whole,
//! one of its slots, or an I/O slot), `e` empties it, and Enter opens a list of the files a
//! place can take: the directories and the ImageDisk files (`.imd`) of a directory, each file
//! with the volume its label names.  Above the list is the path, which the operator may type
//! as well as browse: the directory listed, then the name being typed, which narrows the list.
//! Enter loads the file chosen or named, or for a magazine the directory's files all together;
//! the list's first entry makes a blank diskette there, in a format and under a name chosen in
//! a one-line form, and loads it;
//! the place is asked of the run as `solstice media --diskette` asks it.  Every line fits 80
//! columns.

use std::path::{Path, PathBuf};

use super::{diskette_request, expand_home, Ink, Line, Outcome, Screen};
use crate::media::Location;
use solstice_formats::imd::Format;
use crate::viewer::{Fact, HeldOnPanel};

/// The grid: the magazines' two rows each, the whole magazine first, then the I/O slots.
const GRID: [[Option<Location>; 6]; 5] = [
    [Some(Location::M1), Some(Location::InMagazine(1)), Some(Location::InMagazine(2)), Some(Location::InMagazine(3)), Some(Location::InMagazine(4)), Some(Location::InMagazine(5))],
    [None, Some(Location::InMagazine(6)), Some(Location::InMagazine(7)), Some(Location::InMagazine(8)), Some(Location::InMagazine(9)), Some(Location::InMagazine(10))],
    [Some(Location::M2), Some(Location::InMagazine(11)), Some(Location::InMagazine(12)), Some(Location::InMagazine(13)), Some(Location::InMagazine(14)), Some(Location::InMagazine(15))],
    [None, Some(Location::InMagazine(16)), Some(Location::InMagazine(17)), Some(Location::InMagazine(18)), Some(Location::InMagazine(19)), Some(Location::InMagazine(20))],
    [None, Some(Location::Slot(1)), Some(Location::Slot(2)), Some(Location::Slot(3)), None, None],
];

/// The columns a grid cell takes: its mark, the slot, the volume (the label column and five
/// cells: 61 columns, within 80).
const CELL: usize = 11;
const _: () = assert!(6 + 5 * CELL <= 80, "the grid fits 80 columns");

/// The drive as the panel shows it: the place chosen, and the file list when one is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Picker {
    /// The chosen cell of [`GRID`], (row, column).
    at: (usize, usize),
    files: Option<Files>,
}

/// The files a place can take, from one directory, and the path typed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Files {
    place: Location,
    /// The path as typed: a directory (ending in `/`), then the name being typed.  `~` is the
    /// home directory; a relative path is taken from `base`.
    field: String,
    /// The directory the list opened in.
    base: PathBuf,
    /// The directory listed, and its entries.
    listed: PathBuf,
    entries: Vec<Entry>,
    /// The entry chosen, of those shown: by the arrows, or the first a typed name matches.
    at: Option<usize>,
    /// The blank diskette being made, while its form is shown.
    making: Option<Making>,
}

/// A blank diskette to make in the directory listed: its format and its file's name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Making {
    format: Format,
    name: String,
}

/// What a format's data tracks hold, as the form names it.
fn format_text(f: Format) -> &'static str {
    match f {
        Format::One => "26 x 128, everywhere",
        Format::TwoD256 => "26 x 256",
        Format::TwoD512 => "15 x 512",
        Format::TwoD1K => "8 x 1024, as SAVSYS writes",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// A blank diskette made here and loaded.
    New,
    /// The directory above.
    Up,
    /// Every ImageDisk file here, into a magazine, this many.
    All(usize),
    Dir(String),
    /// An ImageDisk file and what it is: its volume, `unlabeled`, or why it is no diskette.
    File { name: String, what: String },
}

impl Entry {
    fn name(&self) -> &str {
        match self {
            Entry::Up => "..",
            Entry::New | Entry::All(_) => "",
            Entry::Dir(n) | Entry::File { name: n, .. } => n,
        }
    }
}

/// A key as the terminal sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Tab,
    /// Ctrl-U: the path cleared.
    Clear,
    /// Ctrl-W: the path's last name dropped.
    DropName,
    Enter,
    Esc,
    Back,
    Char(char),
}

/// The keys in one read's bytes: the cursor keys' escape sequences, Esc alone, the rest as text.
fn parse(bytes: &[u8]) -> Vec<Key> {
    let mut out = Vec::new();
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let key = match c {
            '\x1b' => match chars.peek() {
                Some('[') | Some('O') => {
                    chars.next();
                    let mut arg = String::new();
                    while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit() || **d == ';') {
                        arg.push(d);
                        chars.next();
                    }
                    match (chars.next(), arg.as_str()) {
                        (Some('A'), _) => Key::Up,
                        (Some('B'), _) => Key::Down,
                        (Some('C'), _) => Key::Right,
                        (Some('D'), _) => Key::Left,
                        (Some('H'), _) | (Some('~'), "1" | "7") => Key::Home,
                        (Some('F'), _) | (Some('~'), "4" | "8") => Key::End,
                        (Some('~'), "3") => Key::Delete,
                        (Some('~'), "5") => Key::PageUp,
                        (Some('~'), "6") => Key::PageDown,
                        _ => continue,
                    }
                }
                _ => Key::Esc,
            },
            '\r' | '\n' => Key::Enter,
            '\x7f' | '\x08' => Key::Back,
            '\t' => Key::Tab,
            '\x15' => Key::Clear,
            '\x17' => Key::DropName,
            '\x03' => Key::Esc,
            c if !c.is_control() => Key::Char(c),
            _ => continue,
        };
        out.push(key);
    }
    out
}

impl Picker {
    /// The drive, magazine 1's first slot chosen.
    pub(super) fn new() -> Picker {
        Picker { at: (0, 1), files: None }
    }

    /// The drive, the cell (`row`, `col`) of the grid chosen.
    #[cfg(test)]
    pub(super) fn new_at(row: usize, col: usize) -> Picker {
        Picker { at: (row, col), files: None }
    }

    fn place(&self) -> Location {
        GRID[self.at.0][self.at.1].expect("the chosen cell is a place")
    }

    /// The cursor moved a row (`dr`) or a column (`dc`), past the cells that are no place, kept
    /// in the grid.
    fn step(&mut self, dr: isize, dc: isize) {
        let (rows, cols) = (GRID.len() as isize, GRID[0].len() as isize);
        let (mut r, mut c) = (self.at.0 as isize, self.at.1 as isize);
        loop {
            r += dr;
            c += dc;
            if !(0..rows).contains(&r) || !(0..cols).contains(&c) {
                return;
            }
            // a row move lands on the nearest place of that row
            if dr != 0 {
                let row = &GRID[r as usize];
                let near = (0..cols).filter(|&k| row[k as usize].is_some()).min_by_key(|&k| (k - c).abs());
                if let Some(k) = near {
                    self.at = (r as usize, k as usize);
                    return;
                }
                continue;
            }
            if GRID[r as usize][c as usize].is_some() {
                self.at = (r as usize, c as usize);
                return;
            }
        }
    }
}

/// `path` as the path line shows it: the home directory as `~`.
fn shown_path(path: &Path) -> String {
    let home = expand_home("~");
    let text = path.display().to_string();
    match text.strip_prefix(&home) {
        Some(rest) if home != "~" && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ => text,
    }
}

impl Files {
    /// The list for `place` from `dir`, the path line naming it.
    fn open(place: Location, dir: PathBuf) -> Files {
        let field = format!("{}/", shown_path(&dir).trim_end_matches('/'));
        let mut f = Files { place, field, base: dir, listed: PathBuf::new(), entries: Vec::new(), at: None, making: None };
        f.edited();
        f
    }

    /// `text` as a path: `~` the home directory, a relative one under `base`.
    fn resolve(&self, text: &str) -> PathBuf {
        if text.starts_with('~') || text.starts_with('/') {
            PathBuf::from(expand_home(text))
        } else {
            self.base.join(text)
        }
    }

    /// The path line split: the directory it names (to its last `/`), and the name after it.
    fn split(&self) -> (PathBuf, &str) {
        match self.field.rfind('/') {
            Some(i) => (self.resolve(&self.field[..=i]), &self.field[i + 1..]),
            None => (self.base.clone(), self.field.as_str()),
        }
    }

    /// The path line changed: its directory listed (read again when it is another), and the
    /// first entry the name being typed matches chosen.
    fn edited(&mut self) {
        let (dir, name) = self.split();
        let typed = !name.is_empty();
        if dir != self.listed {
            self.listed = dir;
            self.read();
        }
        self.at = (typed && !self.shown().is_empty()).then_some(0);
    }

    /// The directory listed read: `..`, every diskette at once (for a magazine), the
    /// directories, the ImageDisk files, each in name order.
    fn read(&mut self) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        if let Ok(list) = std::fs::read_dir(&self.listed) {
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                if std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()) {
                    dirs.push(name);
                } else if name.to_ascii_lowercase().ends_with(".imd") {
                    let what = match solstice_media::s38_diskette::read(&e.path()) {
                        Ok(d) if d.volume.is_empty() => "unlabeled".to_string(),
                        Ok(d) => d.volume,
                        Err(_) => "not a diskette".to_string(),
                    };
                    files.push(Entry::File { name, what });
                }
            }
        }
        dirs.sort();
        files.sort_by(|a, b| a.name().cmp(b.name()));
        self.entries = Vec::new();
        self.entries.push(Entry::New);
        if self.listed.parent().is_some() {
            self.entries.push(Entry::Up);
        }
        if self.place.magazine() && !files.is_empty() {
            self.entries.push(Entry::All(files.len().min(10)));
        }
        self.entries.extend(dirs.into_iter().map(Entry::Dir));
        self.entries.extend(files);
    }

    /// The entries shown: all of them, or while a name is typed the directories and files whose
    /// names hold it, whatever the case.
    fn shown(&self) -> Vec<&Entry> {
        let name = self.split().1.to_lowercase();
        self.entries.iter().filter(|e| name.is_empty() || (matches!(e, Entry::Dir(_) | Entry::File { .. }) && e.name().to_lowercase().contains(&name))).collect()
    }

    /// The path line set to the directory `dir`.
    fn go(&mut self, dir: &Path) {
        self.field = format!("{}/", shown_path(dir).trim_end_matches('/'));
        self.edited();
    }

    /// Ctrl-W: the path's last name dropped, back to the `/` before it (the name being typed,
    /// else the directory).
    fn drop_name(&mut self) {
        let end = self.field.trim_end_matches('/').len();
        let keep = self.field[..end].rfind('/').map_or(0, |i| i + 1);
        self.field.truncate(keep);
        self.edited();
    }

    /// Tab: the name being typed completed as far as the names that begin with it agree, a
    /// directory's with its `/` when it is the only one.
    fn complete(&mut self) {
        let (_, name) = self.split();
        let names: Vec<(String, bool)> = self
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Dir(d) if d.starts_with(name) => Some((d.clone(), true)),
                Entry::File { name: n, .. } if n.starts_with(name) => Some((n.clone(), false)),
                _ => None,
            })
            .collect();
        let head = self.field.len() - name.len();
        let done = match names.as_slice() {
            [] => return,
            [(one, dir)] => format!("{one}{}", if *dir { "/" } else { "" }),
            many => {
                let first = &many[0].0;
                let n = many.iter().map(|(m, _)| first.chars().zip(m.chars()).take_while(|(a, b)| a == b).count()).min().unwrap_or(0);
                first.chars().take(n).collect()
            }
        };
        self.field.truncate(head);
        self.field.push_str(&done);
        self.edited();
    }
}

/// The keys while the drive is shown.  The panel's own keys wait until it is closed.
pub(super) fn keys(s: &mut Screen, bytes: &[u8]) -> Outcome {
    for key in parse(bytes) {
        let Some(mut p) = s.picker.take() else { break };
        let open = match p.files.take() {
            None => places_key(s, &mut p, key),
            Some(f) => {
                p.files = files_key(s, f, key);
                true
            }
        };
        if open {
            s.picker = Some(p);
        }
    }
    Outcome::Stay
}

/// A key on the grid: whether the drive stays shown.
fn places_key(s: &mut Screen, p: &mut Picker, key: Key) -> bool {
    match key {
        Key::Up => p.step(-1, 0),
        Key::Down => p.step(1, 0),
        Key::Left => p.step(0, -1),
        Key::Right => p.step(0, 1),
        Key::Enter => p.files = Some(list_for(s, p.place())),
        Key::Char('e' | 'E') | Key::Delete => {
            let place = p.place();
            let note = diskette_request(s.control.as_ref(), &place.to_string());
            s.say(&note);
        }
        Key::Esc | Key::Char('q' | 'Q' | 'd' | 'D') => return false,
        _ => {}
    }
    true
}

/// The file list a place opens: in the directory of the file the place holds, that file chosen
/// (for a magazine, the directory its diskettes are in), as the machine's
/// `storage/diskettes.json` names them; else where the last load came from, else the working
/// directory.
fn list_for(s: &Screen, place: Location) -> Files {
    let storage = crate::assets::storage(Path::new(&s.machine));
    let held = solstice_media::s38_diskette::held(&storage).unwrap_or_default();
    let mine = held.iter().find(|h| place.holds(h.position));
    let dir = mine
        .and_then(|h| h.path.parent())
        .map(Path::to_path_buf)
        .or_else(|| s.diskette_dir.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let mut f = Files::open(place, dir);
    if let Some(name) = mine.filter(|_| !place.magazine()).and_then(|h| h.path.file_name()).map(|n| n.to_string_lossy().to_string()) {
        f.at = f.shown().iter().position(|e| e.name() == name);
    }
    f
}

/// The first name `blank.imd`, `blank-2.imd`, ... that is no file in `dir`.
fn free_name(dir: &Path) -> String {
    (1..).map(|n| if n == 1 { "blank.imd".to_string() } else { format!("blank-{n}.imd") }).find(|n| !dir.join(n).exists()).expect("a free name")
}

/// A key on the blank diskette's form: ←→ the format, the name typed, Enter makes it in the
/// directory listed and loads it (the list closes), Esc puts the form away.
fn making_key(s: &mut Screen, mut f: Files, mut m: Making, key: Key) -> Option<Files> {
    let at = Format::ALL.iter().position(|x| *x == m.format).unwrap_or(0);
    let n = Format::ALL.len();
    match key {
        Key::Left => m.format = Format::ALL[(at + n - 1) % n],
        Key::Right | Key::Tab => m.format = Format::ALL[(at + 1) % n],
        Key::Char(c) if c != '/' => m.name.push(c),
        Key::Back => {
            m.name.pop();
        }
        Key::Clear => m.name.clear(),
        Key::Esc => return Some(f),
        Key::Enter => {
            let name = m.name.trim();
            if name.is_empty() {
                s.say("a blank diskette needs a name");
            } else {
                let name = if name.to_ascii_lowercase().ends_with(".imd") { name.to_string() } else { format!("{name}.imd") };
                let path = f.listed.join(&name);
                match solstice_media::s38_diskette::blank(&path, m.format, &crate::media::imd_stamp()) {
                    Ok(()) => return load(s, &f, &path),
                    Err(e) => s.say(&e),
                }
            }
        }
        _ => {}
    }
    f.making = Some(m);
    Some(f)
}

/// A key on the file list: the list, or `None` when it is closed (a load asked, or Esc).
fn files_key(s: &mut Screen, mut f: Files, key: Key) -> Option<Files> {
    if let Some(m) = f.making.take() {
        return making_key(s, f, m, key);
    }
    let n = f.shown().len();
    let last = n.saturating_sub(1);
    let page = 10;
    let moved = |at: Option<usize>, by: isize| if n == 0 { None } else { Some((at.map_or(-1, |a| a as isize) + by).clamp(0, last as isize) as usize) };
    match key {
        Key::Up => f.at = moved(f.at, -1),
        Key::Down => f.at = moved(f.at, 1),
        Key::PageUp => f.at = moved(f.at, -page),
        Key::PageDown => f.at = moved(f.at, page),
        Key::Home => f.at = moved(None, 1),
        Key::End => f.at = moved(Some(last), 0),
        Key::Esc => return None,
        Key::Char(c) => {
            f.field.push(c);
            f.edited();
        }
        Key::Back => {
            f.field.pop();
            f.edited();
        }
        Key::Clear => {
            f.field.clear();
            f.edited();
        }
        Key::DropName => f.drop_name(),
        Key::Tab => f.complete(),
        Key::Enter => {
            let chosen = f.at.and_then(|i| f.shown().get(i).map(|e| (*e).clone()));
            match chosen {
                Some(Entry::New) => f.making = Some(Making { format: Format::TwoD1K, name: free_name(&f.listed) }),
                Some(Entry::Up) => {
                    let up = f.listed.parent().map(Path::to_path_buf).unwrap_or_else(|| f.listed.clone());
                    f.go(&up);
                }
                Some(Entry::Dir(d)) => {
                    let to = f.listed.join(d);
                    f.go(&to);
                }
                Some(Entry::All(_)) => {
                    let dir = f.listed.clone();
                    return load(s, &f, &dir);
                }
                Some(Entry::File { name, .. }) => {
                    let file = f.listed.join(name);
                    return load(s, &f, &file);
                }
                // nothing chosen: the path as typed
                None => {
                    let to = f.resolve(&f.field);
                    if to.is_file() {
                        return load(s, &f, &to);
                    } else if to.is_dir() {
                        f.go(&to);
                    } else {
                        s.say(&format!("{}: no such directory or file", shown_path(&to)));
                    }
                }
            }
        }
        _ => {}
    }
    Some(f)
}

/// `path` loaded into the list's place, asked of the run; the list closes and the directory
/// listed is where the next list opens.
fn load(s: &mut Screen, f: &Files, path: &Path) -> Option<Files> {
    let note = diskette_request(s.control.as_ref(), &format!("{} {}", f.place, path.display()));
    s.say(&note);
    s.diskette_dir = Some(f.listed.clone());
    None
}

/// The volumes the drive holds, by position, as the run's facts give them.
fn held(s: &Screen) -> Vec<HeldOnPanel> {
    let mut out = Vec::new();
    for fact in s.readout.machine.diskettes() {
        if let Fact::Diskette { held, .. } = fact {
            out.extend(held.iter().cloned());
        }
    }
    out
}

/// `text` cut to `n` columns from its start, an ellipsis where it was cut.
fn cut(text: &str, n: usize, ascii: bool) -> String {
    if text.chars().count() <= n {
        return text.to_string();
    }
    let keep: String = text.chars().take(n.saturating_sub(1)).collect();
    format!("{keep}{}", if ascii { "~" } else { "…" })
}

/// `text` cut to `n` columns keeping its end (a path: where it is), an ellipsis where it was cut.
fn cut_front(text: &str, n: usize, ascii: bool) -> String {
    let len = text.chars().count();
    if len <= n {
        return text.to_string();
    }
    let keep: String = text.chars().skip(len + 1 - n).collect();
    format!("{}{keep}", if ascii { "~" } else { "…" })
}

/// The frame while the drive is shown: its lines, the keys last.
pub(super) fn frame(s: &Screen, p: &Picker, w: usize, h: usize) -> Vec<Line> {
    let ascii = s.paint.ascii;
    let name = Path::new(&s.machine).file_name().map_or_else(|| s.machine.clone(), |n| n.to_string_lossy().to_string());
    let mut lines = vec![Line::spread(Line::of(Ink::Bold, "DISKETTE DRIVE").then(Ink::Dim, "   72MD"), Line::of(Ink::Label, &name), w), Line::default()];
    let keys = match &p.files {
        None => {
            lines.extend(grid(s, p, w));
            if ascii { "arrows choose  Enter load  e eject  Esc close" } else { "←↑↓→ choose  Enter load  e eject  Esc close" }
        }
        Some(f) if f.making.is_some() => {
            lines.extend(list(s, f, w, h));
            if ascii { "left/right format  type a name  Enter make and load  Esc cancel" } else { "←→ format  type a name  Enter make and load  Esc cancel" }
        }
        Some(f) => {
            lines.extend(list(s, f, w, h));
            if ascii { "type a path  Tab complete  up/down choose  Enter load  ^U clear  Esc back" } else { "type a path  Tab complete  ↑↓ choose  Enter load  ^U clear  Esc back" }
        }
    };
    let note = s.note.clone();
    let mut tail = vec![Line::default(), Line::of(Ink::Label, &cut(&note, w, ascii))];
    let room = h.saturating_sub(1);
    while lines.len() + tail.len() > room && !tail.is_empty() {
        tail.remove(0);
    }
    lines.truncate(room.saturating_sub(tail.len()));
    lines.extend(tail);
    lines.push(Line::of(Ink::Bold, keys));
    lines
}

/// The grid of places, then what the chosen one holds.
fn grid(s: &Screen, p: &Picker, w: usize) -> Vec<Line> {
    let ascii = s.paint.ascii;
    let held = held(s);
    let at_position = |pos: u8| held.iter().find(|d| d.position == pos);
    let mark = |chosen: bool| if !chosen { " " } else if ascii { ">" } else { "▸" };
    let mut out = Vec::new();
    for (r, row) in GRID.iter().enumerate() {
        let mut line = Line::default();
        for (c, cell) in row.iter().enumerate() {
            let chosen = p.at == (r, c);
            let ink = if chosen { Ink::Badge } else { Ink::Label };
            match cell {
                None if c == 0 => line = line.then(Ink::Dim, if r == 4 { "  I/O " } else { "      " }),
                None => {}
                Some(l @ (Location::M1 | Location::M2)) => {
                    let n = held.iter().filter(|d| l.holds(d.position)).count();
                    line = line.then(Ink::Dim, mark(chosen)).then(if n == 0 { Ink::Dim } else { ink }, &format!(" {:<4}", l.to_string()));
                }
                Some(l) => {
                    let pos = *l.positions().start();
                    let (label, volume) = match l {
                        Location::Slot(n) => (format!("S{n}"), at_position(pos)),
                        _ => (format!("{:>2}", (pos - 1) % 10 + 1), at_position(pos)),
                    };
                    let shown = volume.map_or("-".to_string(), |d| d.volume.clone().unwrap_or_else(|| "unlab.".to_string()));
                    let text = format!("{label} {:<6}", cut(&shown, 6, ascii));
                    line = line.then(Ink::Dim, mark(chosen)).then(if volume.is_some() || chosen { ink } else { Ink::Dim }, &text).then(Ink::Dim, " ");
                }
            }
        }
        out.push(line);
    }
    out.push(Line::default());
    // the chosen place: its name, then what it holds
    let place = p.place();
    let about = match place {
        Location::M1 | Location::M2 => {
            let n = held.iter().filter(|d| place.holds(d.position)).count();
            format!("magazine {place}: {}", if n == 0 { "empty".to_string() } else { format!("{n} diskette{}", if n == 1 { "" } else { "s" }) })
        }
        _ => match at_position(*place.positions().start()) {
            Some(d) => format!("{}   {}", d.volume.as_deref().unwrap_or("unlabeled"), d.file.as_deref().unwrap_or("")),
            None => "empty".to_string(),
        },
    };
    out.push(Line::of(Ink::Bold, &format!("  {:<6}", place.to_string())).then(Ink::Label, &cut(&about, w.saturating_sub(8), ascii)));
    out
}

/// The file list: what the place takes, the directory, the filter, and as many entries as fit.
fn list(s: &Screen, f: &Files, w: usize, h: usize) -> Vec<Line> {
    let ascii = s.paint.ascii;
    let what = match f.place {
        Location::M1 | Location::M2 => format!("load magazine {}: all the .imd files of a directory, or one alone in slot 1", f.place),
        p => format!("load {p}: one .imd file"),
    };
    let cursor = if ascii { "_" } else { "▏" };
    let path = match &f.making {
        None => Line::of(Ink::Dim, "  path ").then(Ink::Lit, &cut_front(&f.field, w.saturating_sub(8), ascii)).then(Ink::Lit, cursor),
        Some(_) => Line::of(Ink::Dim, "  path ").then(Ink::Label, &cut_front(&f.field, w.saturating_sub(8), ascii)),
    };
    let form = match &f.making {
        None => Line::default(),
        Some(m) => {
            let (l, r) = if ascii { ("<", ">") } else { ("◂", "▸") };
            let format = format!("{l} {} {r} ({})", m.format, format_text(m.format));
            let room = w.saturating_sub(2 + 5 + format.chars().count() + 8 + 1);
            Line::of(Ink::Dim, "  new  ").then(Ink::Lit, &format).then(Ink::Dim, "  name ").then(Ink::Lit, &cut_front(&m.name, room.max(8), ascii)).then(Ink::Lit, cursor)
        }
    };
    let mut out = vec![Line::of(Ink::Bold, &cut(&format!("  {what}"), w, ascii)), path, form];
    // the entries: the frame's lines less the head (2), these 3, the note (2) and the keys
    let shown = f.shown();
    let room = h.saturating_sub(2 + 3 + 2 + 1).max(3);
    let top = f.at.unwrap_or(0).saturating_sub(room - 1).min(shown.len().saturating_sub(room));
    let name_w = w.saturating_sub(4 + 2 + 14).clamp(10, 50);
    for (i, e) in shown.iter().enumerate().skip(top).take(room) {
        let chosen = f.at == Some(i);
        let mark = if !chosen { "  " } else if ascii { "> " } else { "▸ " };
        let ink = if chosen { Ink::Badge } else { Ink::Label };
        let line = match e {
            Entry::New => Line::of(Ink::Dim, "  ").then(Ink::Dim, mark).then(ink, "+ new blank diskette here"),
            Entry::Up => Line::of(Ink::Dim, "  ").then(Ink::Dim, mark).then(ink, ".."),
            Entry::All(n) => Line::of(Ink::Dim, "  ").then(Ink::Dim, mark).then(ink, &format!("all {n} diskette{} here, in name order, into {}", if *n == 1 { "" } else { "s" }, f.place)),
            Entry::Dir(d) => Line::of(Ink::Dim, "  ").then(Ink::Dim, mark).then(ink, &cut(&format!("{d}/"), name_w, ascii)),
            Entry::File { name, what } => {
                let shown = cut(name, name_w, ascii);
                let pad = name_w.saturating_sub(shown.chars().count());
                Line::of(Ink::Dim, "  ").then(Ink::Dim, mark).then(ink, &shown).then(Ink::Dim, &" ".repeat(pad + 2)).then(if what == "not a diskette" { Ink::Dim } else { Ink::Lit }, what)
            }
        };
        out.push(line);
    }
    if shown.is_empty() {
        out.push(Line::of(Ink::Dim, "  (nothing here a diskette drive takes)"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_keys_are_read_from_their_sequences() {
        assert_eq!(parse(b"\x1b[A\x1b[B\x1b[C\x1b[D"), [Key::Up, Key::Down, Key::Right, Key::Left]);
        assert_eq!(parse(b"\x1bOA\x1b[5~\x1b[6~\x1b[H\x1b[F\x1b[3~"), [Key::Up, Key::PageUp, Key::PageDown, Key::Home, Key::End, Key::Delete]);
        assert_eq!(parse(b"\x1b"), [Key::Esc], "Esc alone");
        assert_eq!(parse(b"e\r\x7f\t\x15\x17"), [Key::Char('e'), Key::Enter, Key::Back, Key::Tab, Key::Clear, Key::DropName]);
    }

    #[test]
    fn the_arrows_walk_the_grid_and_skip_what_is_no_place() {
        let mut p = Picker::new();
        assert_eq!(p.place(), Location::InMagazine(1));
        p.step(0, -1);
        assert_eq!(p.place(), Location::M1, "left of slot 1: the whole magazine");
        p.step(0, -1);
        assert_eq!(p.place(), Location::M1, "the grid's edge");
        p.step(1, 0);
        assert_eq!(p.place(), Location::InMagazine(6), "down from M1: the nearest place of the row");
        p.step(1, 0);
        assert_eq!(p.place(), Location::InMagazine(11), "down from M1.6: M2.1");
        p.step(0, -1);
        assert_eq!(p.place(), Location::M2);
        p.at = (3, 5);
        p.step(1, 0);
        assert_eq!(p.place(), Location::Slot(3), "down from M2.10: the nearest I/O slot");
        p.step(0, 1);
        assert_eq!(p.place(), Location::Slot(3), "nothing right of S3");
    }

    /// The path line: it opens on the directory listed; a name typed narrows the list; `/`
    /// lists the directory named; Tab completes; ^W drops the last name, ^U clears it; a whole
    /// path may be typed, `~` or absolute or relative to where the list opened.
    #[test]
    fn the_path_line_is_typed_as_well_as_browsed() {
        let dir = std::env::temp_dir().join(format!("solstice-picker-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mag")).unwrap();
        for f in ["mag/01-SLV2A.imd", "mag/02-SLV2B.imd", "blank.imd"] {
            solstice_media::s38_diskette::blank(&dir.join(f), solstice_formats::imd::Format::TwoD512, "01/01/2026 00:00:00").unwrap();
        }
        let mut f = Files::open(Location::M2, dir.clone());
        assert!(f.field.ends_with('/') && f.resolve(&f.field) == dir.join(""), "{}", f.field);
        assert_eq!(f.at, None, "nothing chosen until a name is typed or an arrow pressed");
        let names = |f: &Files| f.shown().iter().map(|e| e.name().to_string()).collect::<Vec<_>>();
        assert_eq!(names(&f), ["", "..", "", "mag", "blank.imd"], "a new blank, up, all of them (a magazine), the directory, the file");
        // a name typed narrows the list and chooses its first
        for c in "ma".chars() {
            f.field.push(c);
            f.edited();
        }
        assert_eq!((names(&f), f.at), (vec!["mag".to_string()], Some(0)));
        // Tab completes the one directory with its `/`, which lists it
        f.complete();
        assert!(f.field.ends_with("/mag/"), "{}", f.field);
        assert_eq!(f.listed, dir.join("mag/"));
        assert_eq!(names(&f), ["", "..", "", "01-SLV2A.imd", "02-SLV2B.imd"]);
        // Tab stops where the names part
        f.field.push('0');
        f.edited();
        f.complete();
        assert!(f.field.ends_with("/mag/0"), "{}", f.field);
        // ^W drops the last name: the one typed, then the directory
        f.drop_name();
        assert!(f.field.ends_with("/mag/"), "{}", f.field);
        f.drop_name();
        assert_eq!(f.listed, dir.clone());
        // a whole path, absolute, and one relative to where the list opened
        f.field = dir.join("mag/02-SLV2B.imd").display().to_string();
        f.edited();
        assert_eq!(f.resolve(&f.field), dir.join("mag/02-SLV2B.imd"));
        assert_eq!(f.shown().get(f.at.unwrap()).map(|e| e.name().to_string()).as_deref(), Some("02-SLV2B.imd"));
        f.field = "mag/01".to_string();
        f.edited();
        assert_eq!((f.listed.clone(), names(&f)), (dir.join("mag/"), vec!["01-SLV2A.imd".to_string()]));
        // `~` is the home directory, shown so
        assert_eq!(shown_path(Path::new(&expand_home("~/x"))), "~/x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A place that holds a diskette opens its list in the directory of the diskette's file, the
    /// file chosen; a magazine in its diskettes' directory; an empty place where the last load
    /// came from.
    #[test]
    fn a_place_holding_a_diskette_opens_its_list_where_its_file_is() {
        use super::super::{Colour, Paint};
        let dir = std::env::temp_dir().join(format!("solstice-picker-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mag")).unwrap();
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        for f in ["mag/01-SLV2A.imd", "mag/03-SLV2C.imd"] {
            solstice_media::s38_diskette::blank(&dir.join(f), solstice_formats::imd::Format::TwoD512, "01/01/2026 00:00:00").unwrap();
        }
        let machine = dir.join("s38");
        let storage = machine.join("storage");
        solstice_media::s38_diskette::save(&storage, &[solstice_media::s38_diskette::Held { position: 13, path: dir.join("mag/03-SLV2C.imd") }]).unwrap();
        let mut s = Screen::new(&machine.display().to_string(), Paint { colour: Colour::None, pad: false, ascii: false });
        s.diskette_dir = Some(dir.join("elsewhere"));
        // M2.3 holds mag/03-SLV2C.imd: its directory, the file chosen
        let f = list_for(&s, Location::InMagazine(13));
        assert_eq!(f.listed, dir.join("mag"));
        assert_eq!(f.at.and_then(|i| f.shown().get(i).map(|e| e.name().to_string())).as_deref(), Some("03-SLV2C.imd"));
        // magazine 2 whole: where its diskettes are, nothing chosen
        let f = list_for(&s, Location::M2);
        assert_eq!((f.listed.clone(), f.at), (dir.join("mag"), None));
        // an empty place: where the last load came from
        assert_eq!(list_for(&s, Location::Slot(1)).listed, dir.join("elsewhere"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list's first entry makes a blank diskette: its form opens on 2d-1k and a free name,
    /// ←→ change the format, Esc puts it away, Enter makes the file in the directory listed (the
    /// name given `.imd`) and asks for its load; a name already taken is refused.
    #[test]
    fn a_blank_diskette_is_made_from_the_list() {
        use super::super::{render, visible, Colour, Paint};
        let dir = std::env::temp_dir().join(format!("solstice-picker-blank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blank.imd"), b"taken").unwrap();
        let mut s = Screen::new("/nowhere/s38", Paint { colour: Colour::None, pad: false, ascii: false });
        s.picker = Some(Picker { at: (4, 1), files: Some(Files::open(Location::Slot(1), dir.clone())) });
        let form = |s: &Screen| s.picker.as_ref().and_then(|p| p.files.as_ref()).and_then(|f| f.making.clone());
        // Down chooses the first entry; Enter opens the form
        keys(&mut s, b"\x1b[B\r");
        assert_eq!(form(&s), Some(Making { format: Format::TwoD1K, name: "blank-2.imd".to_string() }));
        let f = render(&s, 80, 24);
        assert!(f.iter().all(|l| visible(l).chars().count() <= 80), "{}", f.join("\n"));
        assert!(f.iter().any(|l| l.starts_with("  new  ◂ 2d-1k ▸ (8 x 1024, as SAVSYS writes)  name blank-2.imd")), "{}", f.join("\n"));
        assert!(f.last().unwrap().contains("Enter make and load"));
        // the format turns both ways; Esc puts the form away, the list stays
        keys(&mut s, b"\x1b[C");
        assert_eq!(form(&s).unwrap().format, Format::One, "after 2d-1k, round to 1");
        keys(&mut s, b"\x1b[D\x1b[D");
        assert_eq!(form(&s).unwrap().format, Format::TwoD512);
        keys(&mut s, b"\x1b");
        assert!(form(&s).is_none() && s.picker.as_ref().is_some_and(|p| p.files.is_some()));
        // a name already taken is refused; another is made, `.imd` added, and the list closes
        keys(&mut s, b"\x1b[H\r\x15blank\r");
        assert!(s.note.contains("already exists"), "{}", s.note);
        keys(&mut s, b"\x15save1\r");
        let made = solstice_media::s38_diskette::read(&dir.join("save1.imd")).unwrap();
        assert_eq!((made.raw.len(), made.volume.as_str()), (1_255_168, ""), "2d-1k, never initialized");
        assert!(s.picker.as_ref().is_some_and(|p| p.files.is_none()), "back on the grid");
        assert_eq!(s.diskette_dir.as_deref(), Some(dir.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
