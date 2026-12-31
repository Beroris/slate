//! Vim for the note editor: Normal, Insert, Visual and Visual Line modes, counts, motions,
//! operators, text objects, registers, `.` repeat, macros, search and a few `:` commands.
//!
//! No OS calls. Each key changes a copy of the text and the caret, and asks the editor window for
//! what only it can do, such as undo or scrolling. While typing in Insert mode the window inserts
//! the text itself, so input methods and the window's own conveniences keep working; the keys are
//! still passed here, so that `.` and macros can repeat them.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Visual,
    VisualLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    /// Ctrl with a letter, lowercase.
    Ctrl(char),
    Esc,
    Enter,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// Where `zz`, `zt` and `zb` put the caret's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Top,
    Middle,
    Bottom,
}

/// What the editor window has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Undo(usize),
    Redo(usize),
    Save,
    Close,
    /// Put this on the system clipboard.
    Copy(String),
    /// Move this many lines as they're shown, wrapped, for `gj` and `gk`.
    ScreenLines(i32),
    /// Scroll this many lines without moving the caret.
    Scroll(i32),
    ScrollCaret(Place),
}

/// The text being edited and where the caret is, in characters. `\n` ends each line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    pub text: Vec<char>,
    pub caret: usize,
}

impl Buffer {
    pub fn new(text: &str, caret: usize) -> Buffer {
        let text: Vec<char> = text.chars().collect();
        let caret = caret.min(text.len());
        Buffer { text, caret }
    }

    pub fn string(&self) -> String {
        self.text.iter().collect()
    }
}

/// What the window knows that this doesn't.
pub struct Env<'a> {
    /// The system clipboard's text, read only when it's pasted.
    pub clipboard: &'a dyn Fn() -> Option<String>,
    /// How many lines fit in the window.
    pub page_lines: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The window should handle this key itself, as ordinary typing.
    pub pass: bool,
    pub requests: Vec<Request>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Register {
    text: String,
    linewise: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Search {
    pattern: Vec<char>,
    forward: bool,
    whole_word: bool,
}

/// The spaces `>` adds and `<` takes away.
const SHIFT: &str = crate::markdown::INDENT;
/// How deep macros may call each other.
const MAX_DEPTH: usize = 20;

pub struct Vim {
    mode: Mode,
    pending: Vec<Key>,
    /// The other end of a Visual selection. The caret is the end that moves.
    anchor: usize,
    /// The column `j` and `k` aim for. `usize::MAX` after `$`.
    want: Option<usize>,
    registers: HashMap<char, Register>,
    last_find: Option<(char, char)>,
    search: Option<Search>,
    /// `:`, `/` or `?`, and what's been typed after it.
    prompt: Option<(char, String)>,
    /// The Visual selection a prompt was opened from, for `:'<,'>`.
    prompt_lines: Option<(usize, usize)>,
    message: Option<String>,
    /// The keys of the change being made, while it's still going on in Insert mode.
    change: Vec<Key>,
    in_change: bool,
    last_change: Vec<Key>,
    /// More than 0 while `.` or a macro plays keys back. Insert mode then types them itself.
    replaying: usize,
    repeating_change: bool,
    recording: Option<(char, Vec<Key>)>,
    macros: HashMap<char, Vec<Key>>,
    last_macro: Option<char>,
}

impl Default for Vim {
    fn default() -> Self {
        Vim::new(Mode::Normal)
    }
}

// --- Lines and words ----------------------------------------------------------------------

fn line_start(t: &[char], p: usize) -> usize {
    let p = p.min(t.len());
    t[..p].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
}

fn line_end(t: &[char], p: usize) -> usize {
    let p = p.min(t.len());
    t[p..].iter().position(|c| *c == '\n').map_or(t.len(), |i| p + i)
}

fn line_index(t: &[char], p: usize) -> usize {
    t[..p.min(t.len())].iter().filter(|c| **c == '\n').count()
}

fn line_count(t: &[char]) -> usize {
    line_index(t, t.len()) + 1
}

fn start_of_line(t: &[char], n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let mut seen = 0;
    for (i, c) in t.iter().enumerate() {
        if *c == '\n' {
            seen += 1;
            if seen == n {
                return i + 1;
            }
        }
    }
    line_start(t, t.len())
}

fn first_non_blank(t: &[char], p: usize) -> usize {
    let start = line_start(t, p);
    let end = line_end(t, start);
    (start..end).find(|i| t[*i] != ' ' && t[*i] != '\t').unwrap_or(end)
}

fn is_empty_line(t: &[char], n: usize) -> bool {
    let start = start_of_line(t, n);
    line_end(t, start) == start
}

/// The caret where Normal mode allows it: on a character, not after a line's last one.
fn clamp_normal(t: &[char], p: usize) -> usize {
    let p = p.min(t.len());
    let (start, end) = (line_start(t, p), line_end(t, p));
    if p >= end && end > start { end - 1 } else { p }
}

/// The position `col` characters into the line that starts at `start`.
fn at_column(t: &[char], start: usize, col: usize, normal: bool) -> usize {
    let end = line_end(t, start);
    let last = if normal && end > start { end - 1 } else { end };
    start.saturating_add(col).min(last)
}

fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// An empty line counts as a word, as it does in Vim.
fn starts_empty_line(t: &[char], i: usize) -> bool {
    i < t.len() && t[i] == '\n' && (i == 0 || t[i - 1] == '\n')
}

fn word_forward(t: &[char], p: usize, big: bool) -> usize {
    let n = t.len();
    if p >= n {
        return n;
    }
    let mut i = p;
    let c = class(t[i], big);
    if c != 0 {
        while i < n && class(t[i], big) == c {
            i += 1;
        }
    }
    while i < n && class(t[i], big) == 0 {
        if t[i] == '\n' && i + 1 < n && t[i + 1] == '\n' {
            return i + 1;
        }
        i += 1;
    }
    i
}

fn word_end(t: &[char], p: usize, big: bool) -> usize {
    let n = t.len();
    if n == 0 {
        return 0;
    }
    let mut i = p + 1;
    while i < n && class(t[i], big) == 0 {
        i += 1;
    }
    if i >= n {
        return n - 1;
    }
    let c = class(t[i], big);
    while i + 1 < n && class(t[i + 1], big) == c {
        i += 1;
    }
    i
}

fn word_back(t: &[char], p: usize, big: bool) -> usize {
    let mut i = p.min(t.len());
    loop {
        if i == 0 {
            return 0;
        }
        i -= 1;
        if class(t[i], big) != 0 {
            break;
        }
        if starts_empty_line(t, i) {
            return i;
        }
    }
    let c = class(t[i], big);
    while i > 0 && class(t[i - 1], big) == c {
        i -= 1;
    }
    i
}

fn word_end_back(t: &[char], p: usize, big: bool) -> usize {
    let n = t.len();
    let mut i = p.min(n);
    if i < n {
        let c = class(t[i], big);
        if c != 0 {
            while i > 0 && class(t[i - 1], big) == c {
                i -= 1;
            }
        }
    }
    loop {
        if i == 0 {
            return 0;
        }
        i -= 1;
        if class(t[i], big) != 0 || starts_empty_line(t, i) {
            return i;
        }
    }
}

fn matching_bracket(t: &[char], p: usize) -> Option<usize> {
    let pairs = [('(', ')'), ('[', ']'), ('{', '}')];
    let end = line_end(t, p);
    let at = (p..end).find(|i| pairs.iter().any(|(o, c)| t[*i] == *o || t[*i] == *c))?;
    let ch = t[at];
    let (open, close, forward) = pairs
        .iter()
        .find_map(|(o, c)| if ch == *o { Some((*o, *c, true)) } else if ch == *c { Some((*o, *c, false)) } else { None })?;
    let mut depth = 0i32;
    if forward {
        for (i, c) in t.iter().enumerate().skip(at) {
            if *c == open {
                depth += 1;
            } else if *c == close {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    } else {
        for i in (0..=at).rev() {
            if t[i] == close {
                depth += 1;
            } else if t[i] == open {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

fn find_in_line(t: &[char], p: usize, kind: char, ch: char, count: usize, again: bool) -> Option<usize> {
    let (start, end) = (line_start(t, p), line_end(t, p));
    let mut at = p;
    for step in 0..count {
        match kind {
            'f' | 't' => {
                let skip = if kind == 't' && step == 0 && again { 2 } else { 1 };
                let from = at + skip;
                let found = (from.min(end)..end).find(|i| t[*i] == ch)?;
                at = found;
            }
            _ => {
                let skip = if kind == 'T' && step == 0 && again { 2 } else { 1 };
                if at < start + skip {
                    return None;
                }
                let found = (start..=at - skip).rev().find(|i| t[*i] == ch)?;
                at = found;
            }
        }
    }
    Some(match kind {
        't' => at - 1,
        'T' => at + 1,
        _ => at,
    })
}

fn chars_equal(a: char, b: char, ignore_case: bool) -> bool {
    a == b || (ignore_case && a.to_lowercase().eq(b.to_lowercase()))
}

/// Lowercase patterns match either case, as with Vim's `smartcase`.
fn ignores_case(pattern: &[char]) -> bool {
    !pattern.iter().any(|c| c.is_uppercase())
}

fn matches_at(t: &[char], i: usize, pattern: &[char], whole_word: bool, ignore_case: bool) -> bool {
    let m = pattern.len();
    if m == 0 || i + m > t.len() {
        return false;
    }
    if !(0..m).all(|k| chars_equal(t[i + k], pattern[k], ignore_case)) {
        return false;
    }
    !whole_word || ((i == 0 || !is_word_char(t[i - 1])) && (i + m == t.len() || !is_word_char(t[i + m])))
}

/// The next match from `from`, and whether the search went round the end of the note.
fn find_match(t: &[char], from: usize, search: &Search, forward: bool) -> Option<(usize, bool)> {
    let n = t.len();
    let m = search.pattern.len();
    if m == 0 || m > n {
        return None;
    }
    let ignore = ignores_case(&search.pattern);
    let last = n - m;
    let hit = |i: usize| matches_at(t, i, &search.pattern, search.whole_word, ignore);
    if forward {
        let after = (from + 1..=last).find(|i| hit(*i));
        after.map(|i| (i, false)).or_else(|| (0..=last.min(from)).find(|i| hit(*i)).map(|i| (i, true)))
    } else {
        let before = (0..from.min(last + 1)).rev().find(|i| hit(*i));
        before.map(|i| (i, false)).or_else(|| (from.min(last)..=last).rev().find(|i| hit(*i)).map(|i| (i, true)))
    }
}

/// A stretch of text an operator works on. Charwise, `to` is just past the end. Linewise, `from`
/// and `to` are anywhere in the first and last lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    from: usize,
    to: usize,
    linewise: bool,
}

/// A linewise span's lines, as what to take out of the text and what to yank.
fn line_range(t: &[char], span: Span) -> (usize, usize, String) {
    let first = line_start(t, span.from.min(span.to));
    let last_end = line_end(t, span.from.max(span.to));
    let mut yank: String = t[first..last_end].iter().collect();
    yank.push('\n');
    if last_end < t.len() {
        (first, last_end + 1, yank)
    } else if first > 0 {
        // The last line has no line break after it, so the one before it goes.
        (first - 1, last_end, yank)
    } else {
        (first, last_end, yank)
    }
}

// --- Commands -----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordForward(bool),
    WordBack(bool),
    WordEnd(bool),
    WordEndBack(bool),
    LineStart,
    FirstNonBlank,
    LineEnd,
    FirstLine,
    LastLine,
    NextLine,
    PreviousLine,
    CurrentLine,
    ParagraphForward,
    ParagraphBack,
    Bracket,
    Find(char, char),
    RepeatFind(bool),
    SearchNext(bool),
    SearchWord(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    Lower,
    Upper,
    ToggleCase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Motion(Motion, Option<usize>),
    Object(char, bool),
    Lines(Option<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Move(Motion),
    Operate(Operator, Target),
    /// In Visual mode, on the selection. `true` makes it linewise.
    OperateSelection(Operator, bool),
    SelectObject(char, bool),
    Simple(Key),
    /// `g` followed by this.
    G(char),
    /// `z` followed by this.
    Z(char),
    /// `Z` followed by this.
    BigZ(char),
    Replace(char),
    /// Visual mode's `o`: the caret goes to the selection's other end.
    Swap,
    Record(char),
    Play(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Command {
    register: Option<char>,
    count: Option<usize>,
    action: Action,
}

enum Parse {
    Need,
    Bad,
    Done(Command),
}

fn read_count(keys: &[Key], mut i: usize) -> (Option<usize>, usize) {
    let mut count: Option<usize> = None;
    while let Some(Key::Char(c)) = keys.get(i) {
        let Some(digit) = c.to_digit(10) else { break };
        if digit == 0 && count.is_none() {
            break;
        }
        count = Some(count.unwrap_or(0).saturating_mul(10).saturating_add(digit as usize).min(99_999));
        i += 1;
    }
    (count, i)
}

fn valid_register(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '"' | '+' | '*' | '_')
}

/// Reads a motion starting at `keys[i]`.
fn parse_motion(keys: &[Key], i: usize) -> Result<Motion, Parse> {
    let Some(key) = keys.get(i) else { return Err(Parse::Need) };
    let next = keys.get(i + 1);
    let motion = match key {
        Key::Left | Key::Backspace | Key::Char('h') | Key::Ctrl('h') => Motion::Left,
        Key::Right | Key::Char('l') | Key::Char(' ') => Motion::Right,
        Key::Down | Key::Char('j') | Key::Ctrl('n') | Key::Ctrl('j') => Motion::Down,
        Key::Up | Key::Char('k') | Key::Ctrl('p') => Motion::Up,
        Key::Char('w') => Motion::WordForward(false),
        Key::Char('W') => Motion::WordForward(true),
        Key::Char('b') => Motion::WordBack(false),
        Key::Char('B') => Motion::WordBack(true),
        Key::Char('e') => Motion::WordEnd(false),
        Key::Char('E') => Motion::WordEnd(true),
        Key::Char('0') | Key::Home => Motion::LineStart,
        Key::Char('^') => Motion::FirstNonBlank,
        Key::Char('$') | Key::End => Motion::LineEnd,
        Key::Char('G') => Motion::LastLine,
        Key::Char('+') | Key::Enter => Motion::NextLine,
        Key::Char('-') => Motion::PreviousLine,
        Key::Char('_') => Motion::CurrentLine,
        Key::Char('}') => Motion::ParagraphForward,
        Key::Char('{') => Motion::ParagraphBack,
        Key::Char('%') => Motion::Bracket,
        Key::Char(';') => Motion::RepeatFind(false),
        Key::Char(',') => Motion::RepeatFind(true),
        Key::Char('n') => Motion::SearchNext(false),
        Key::Char('N') => Motion::SearchNext(true),
        Key::Char('*') => Motion::SearchWord(true),
        Key::Char('#') => Motion::SearchWord(false),
        Key::Char(kind @ ('f' | 'F' | 't' | 'T')) => match next {
            None => return Err(Parse::Need),
            Some(Key::Char(c)) => Motion::Find(*kind, *c),
            Some(_) => return Err(Parse::Bad),
        },
        Key::Char('g') => match next {
            None => return Err(Parse::Need),
            Some(Key::Char('g')) => Motion::FirstLine,
            Some(Key::Char('e')) => Motion::WordEndBack(false),
            Some(Key::Char('E')) => Motion::WordEndBack(true),
            Some(Key::Char('_')) => Motion::LineEnd,
            Some(_) => return Err(Parse::Bad),
        },
        _ => return Err(Parse::Bad),
    };
    Ok(motion)
}

fn operator_key(keys: &[Key], i: usize) -> Result<Option<(Operator, usize)>, Parse> {
    let op = match keys.get(i) {
        Some(Key::Char('d')) => Operator::Delete,
        Some(Key::Char('c')) => Operator::Change,
        Some(Key::Char('y')) => Operator::Yank,
        Some(Key::Char('>')) => Operator::Indent,
        Some(Key::Char('<')) => Operator::Outdent,
        Some(Key::Char('g')) => match keys.get(i + 1) {
            None => return Err(Parse::Need),
            Some(Key::Char('u')) => return Ok(Some((Operator::Lower, 2))),
            Some(Key::Char('U')) => return Ok(Some((Operator::Upper, 2))),
            Some(Key::Char('~')) => return Ok(Some((Operator::ToggleCase, 2))),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some((op, 1)))
}

fn parse(keys: &[Key], visual: bool, recording: bool) -> Parse {
    let mut i = 0;
    let mut register = None;
    if keys.first() == Some(&Key::Char('"')) {
        match keys.get(1) {
            None => return Parse::Need,
            Some(Key::Char(c)) if valid_register(*c) => register = Some(*c),
            _ => return Parse::Bad,
        }
        i = 2;
    }
    let (count, after_count) = read_count(keys, i);
    i = after_count;
    let Some(key) = keys.get(i).copied() else { return Parse::Need };
    let done = |action| Parse::Done(Command { register, count, action });
    let next = keys.get(i + 1).copied();
    let need_char = |make: fn(char) -> Action| match next {
        None => Parse::Need,
        Some(Key::Char(c)) => Parse::Done(Command { register, count, action: make(c) }),
        Some(Key::Enter) => Parse::Done(Command { register, count, action: make('\n') }),
        Some(_) => Parse::Bad,
    };

    if visual {
        let selection = |op, linewise| Parse::Done(Command { register, count, action: Action::OperateSelection(op, linewise) });
        match key {
            Key::Char('d' | 'x') | Key::Delete => return selection(Operator::Delete, false),
            Key::Char('X' | 'D') => return selection(Operator::Delete, true),
            Key::Char('c' | 's') => return selection(Operator::Change, false),
            Key::Char('C' | 'S' | 'R') => return selection(Operator::Change, true),
            Key::Char('y') => return selection(Operator::Yank, false),
            Key::Char('Y') => return selection(Operator::Yank, true),
            Key::Char('>') => return selection(Operator::Indent, true),
            Key::Char('<') => return selection(Operator::Outdent, true),
            Key::Char('~') => return selection(Operator::ToggleCase, false),
            Key::Char('u') => return selection(Operator::Lower, false),
            Key::Char('U') => return selection(Operator::Upper, false),
            Key::Char(c @ ('i' | 'a')) => {
                return match next {
                    None => Parse::Need,
                    Some(Key::Char(object)) => done(Action::SelectObject(object, c == 'a')),
                    Some(_) => Parse::Bad,
                };
            }
            Key::Char('g') => match next {
                None => return Parse::Need,
                Some(Key::Char('u')) => return selection(Operator::Lower, false),
                Some(Key::Char('U')) => return selection(Operator::Upper, false),
                Some(Key::Char('~')) => return selection(Operator::ToggleCase, false),
                Some(Key::Char('J')) => return done(Action::G('J')),
                Some(Key::Char(c @ ('j' | 'k'))) => return done(Action::G(c)),
                _ => {}
            },
            Key::Char('r') => return need_char(Action::Replace),
            Key::Char('z') => return need_char(Action::Z),
            Key::Char('o' | 'O') => return done(Action::Swap),
            _ => {}
        }
    } else {
        match operator_key(keys, i) {
            Err(parse) => return parse,
            Ok(Some((op, width))) => {
                let (count2, j) = read_count(keys, i + width);
                let Some(target_key) = keys.get(j).copied() else { return Parse::Need };
                // The operator again works on whole lines: `dd`, `cc`, `>>`, `guu`, `gUgU`.
                let last_key = keys[i + width - 1];
                if target_key == last_key {
                    return done(Action::Operate(op, Target::Lines(count2)));
                }
                if width == 2 && target_key == Key::Char('g') && keys.get(j + 1) == Some(&last_key) {
                    return done(Action::Operate(op, Target::Lines(count2)));
                }
                if let Key::Char(c @ ('i' | 'a')) = target_key {
                    return match keys.get(j + 1) {
                        None => Parse::Need,
                        Some(Key::Char(object)) => done(Action::Operate(op, Target::Object(*object, c == 'a'))),
                        Some(_) => Parse::Bad,
                    };
                }
                return match parse_motion(keys, j) {
                    Ok(motion) => done(Action::Operate(op, Target::Motion(motion, count2))),
                    Err(parse) => parse,
                };
            }
            Ok(None) => {}
        }
        match key {
            Key::Char('r') => return need_char(Action::Replace),
            // While recording, `q` alone stops.
            Key::Char('q') if recording => return done(Action::Record('q')),
            Key::Char('q') => return need_char(Action::Record),
            Key::Char('@') => return need_char(Action::Play),
            Key::Char('z') => return need_char(Action::Z),
            Key::Char('Z') => return need_char(Action::BigZ),
            Key::Char('g') => match next {
                None => return Parse::Need,
                Some(Key::Char(c @ ('J' | 'j' | 'k' | 'v' | 'i' | 'I'))) => return done(Action::G(c)),
                _ => {}
            },
            _ => {}
        }
    }
    match parse_motion(keys, i) {
        Ok(motion) => return done(Action::Move(motion)),
        Err(Parse::Need) => return Parse::Need,
        Err(_) => {}
    }
    match key {
        Key::Char(
            'x' | 'X' | 's' | 'S' | 'C' | 'D' | 'Y' | 'p' | 'P' | 'J' | '~' | 'u' | '.' | 'i' | 'a' | 'I' | 'A' | 'o' | 'O' | 'v'
            | 'V' | ':' | '/' | '?',
        )
        | Key::Ctrl('r' | 'a' | 'x' | 'd' | 'u' | 'f' | 'b' | 'e' | 'y' | 'v' | 's' | 'w')
        | Key::Delete
        | Key::Tab => done(Action::Simple(key)),
        _ => Parse::Bad,
    }
}

// --- The editor ---------------------------------------------------------------------------

impl Vim {
    pub fn new(mode: Mode) -> Vim {
        Vim {
            mode,
            pending: Vec::new(),
            anchor: 0,
            want: None,
            registers: HashMap::new(),
            last_find: None,
            search: None,
            prompt: None,
            prompt_lines: None,
            message: None,
            change: Vec::new(),
            in_change: false,
            last_change: Vec::new(),
            replaying: 0,
            repeating_change: false,
            recording: None,
            macros: HashMap::new(),
            last_macro: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// What the status bar shows for the mode.
    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "VISUAL LINE",
        }
    }

    /// A command being typed after `:`, `/` or `?`, with that character first.
    pub fn prompt(&self) -> Option<String> {
        self.prompt.as_ref().map(|(c, text)| format!("{c}{text}"))
    }

    /// Keys typed of a command that isn't finished, such as `2d`.
    pub fn pending(&self) -> String {
        self.pending
            .iter()
            .map(|key| match key {
                Key::Char(c) => c.to_string(),
                Key::Ctrl(c) => format!("^{}", c.to_ascii_uppercase()),
                _ => String::new(),
            })
            .collect()
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The register a macro is being recorded into.
    pub fn recording(&self) -> Option<char> {
        self.recording.as_ref().map(|(r, _)| *r)
    }

    /// The selection to show in Visual mode, in characters, from start to just past the end.
    pub fn selection(&self, buffer: &Buffer) -> Option<(usize, usize)> {
        let t = &buffer.text;
        match self.mode {
            Mode::Visual => {
                let (a, b) = (self.anchor.min(buffer.caret), self.anchor.max(buffer.caret));
                Some((a, (b + 1).min(t.len())))
            }
            Mode::VisualLine => {
                let a = line_start(t, self.anchor.min(buffer.caret));
                let end = line_end(t, self.anchor.max(buffer.caret));
                Some((a, (end + 1).min(t.len())))
            }
            _ => None,
        }
    }

    /// The pointer chose a stretch of text, from `anchor` to the caret.
    pub fn select(&mut self, anchor: usize) {
        self.pending.clear();
        self.prompt = None;
        self.mode = Mode::Visual;
        self.anchor = anchor;
    }

    /// The pointer put the caret somewhere. Visual mode ends; Insert mode stays.
    pub fn clicked(&mut self) {
        self.pending.clear();
        self.want = None;
        if matches!(self.mode, Mode::Visual | Mode::VisualLine) {
            self.mode = Mode::Normal;
        }
    }

    pub fn key(&mut self, buffer: &mut Buffer, key: Key, env: &Env) -> Outcome {
        if self.replaying == 0 {
            if let Some((_, keys)) = &mut self.recording {
                keys.push(key);
            }
        }
        self.message = None;
        let mut out = Outcome::default();
        if self.prompt.is_some() {
            self.prompt_key(buffer, key, &mut out);
        } else if self.mode == Mode::Insert {
            self.insert_key(buffer, key, &mut out);
        } else {
            self.normal_key(buffer, key, env, &mut out);
        }
        if matches!(self.mode, Mode::Normal | Mode::Visual | Mode::VisualLine) && self.prompt.is_none() {
            buffer.caret = clamp_normal(&buffer.text, buffer.caret);
        }
        out
    }

    fn insert_key(&mut self, buffer: &mut Buffer, key: Key, out: &mut Outcome) {
        if self.in_change && !self.repeating_change {
            self.change.push(key);
        }
        let t = &mut buffer.text;
        let caret = buffer.caret.min(t.len());
        match key {
            Key::Esc | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.mode = Mode::Normal;
                if caret > line_start(t, caret) {
                    buffer.caret = caret - 1;
                }
                self.want = None;
                if self.in_change && !self.repeating_change {
                    self.last_change = std::mem::take(&mut self.change);
                }
                self.in_change = false;
            }
            Key::Ctrl('w') => {
                let start = line_start(t, caret);
                let mut from = caret;
                while from > start && t[from - 1].is_whitespace() {
                    from -= 1;
                }
                if from > start {
                    let c = class(t[from - 1], false);
                    while from > start && class(t[from - 1], false) == c {
                        from -= 1;
                    }
                }
                let from = if from == caret && caret > 0 { caret - 1 } else { from };
                t.drain(from..caret);
                buffer.caret = from;
            }
            Key::Ctrl('u') => {
                let start = line_start(t, caret);
                t.drain(start..caret);
                buffer.caret = start;
            }
            Key::Ctrl('s') => out.requests.push(Request::Save),
            _ if self.replaying == 0 => out.pass = true,
            Key::Char(c) => {
                t.insert(caret, c);
                buffer.caret = caret + 1;
            }
            Key::Enter => {
                t.insert(caret, '\n');
                buffer.caret = caret + 1;
            }
            Key::Tab => {
                t.insert(caret, '\t');
                buffer.caret = caret + 1;
            }
            Key::Backspace => {
                if caret > 0 {
                    t.remove(caret - 1);
                    buffer.caret = caret - 1;
                }
            }
            Key::Delete => {
                if caret < t.len() {
                    t.remove(caret);
                }
            }
            Key::Left => buffer.caret = caret.saturating_sub(1).max(line_start(t, caret)),
            Key::Right => buffer.caret = (caret + 1).min(line_end(t, caret)),
            Key::Home => buffer.caret = line_start(t, caret),
            Key::End => buffer.caret = line_end(t, caret),
            Key::Up | Key::Down => {
                let line = line_index(t, caret);
                let col = caret - line_start(t, caret);
                let target = if key == Key::Up { line.saturating_sub(1) } else { (line + 1).min(line_count(t) - 1) };
                buffer.caret = at_column(t, start_of_line(t, target), col, false);
            }
            Key::Ctrl(_) => {}
        }
    }

    fn normal_key(&mut self, buffer: &mut Buffer, key: Key, env: &Env, out: &mut Outcome) {
        if matches!(key, Key::Esc | Key::Ctrl('[') | Key::Ctrl('c')) {
            if !self.pending.is_empty() {
                self.pending.clear();
            } else if self.mode != Mode::Normal {
                self.mode = Mode::Normal;
            }
            return;
        }
        let visual = self.mode != Mode::Normal;
        self.pending.push(key);
        let command = match parse(&self.pending, visual, self.recording.is_some()) {
            Parse::Need => return,
            Parse::Bad => {
                self.pending.clear();
                return;
            }
            Parse::Done(command) => command,
        };
        let keys = std::mem::take(&mut self.pending);
        let before = buffer.text.clone();
        let changes = self.run(buffer, command, env, out);
        let changed = changes || buffer.text != before;
        let repeatable = !matches!(command.action, Action::Simple(Key::Char('.' | 'u') | Key::Ctrl('r')) | Action::Play(_) | Action::Record(_));
        if !visual && !self.repeating_change && repeatable && (changed || self.mode == Mode::Insert) {
            if self.mode == Mode::Insert {
                self.change = keys;
                self.in_change = true;
            } else if changed {
                self.last_change = keys;
            }
        } else if self.mode == Mode::Insert && !self.repeating_change {
            // Insert mode from Visual mode: not repeatable, but a change all the same.
            self.change.clear();
            self.in_change = false;
        }
    }

    fn set_register(&mut self, register: Option<char>, text: String, linewise: bool, yank: bool, out: &mut Outcome) {
        let name = register.unwrap_or('"');
        if name == '_' {
            return;
        }
        let value = Register { text: text.clone(), linewise };
        if name == '+' || name == '*' {
            out.requests.push(Request::Copy(text));
        } else if name.is_ascii_uppercase() {
            let entry = self.registers.entry(name.to_ascii_lowercase()).or_default();
            if linewise && !entry.text.ends_with('\n') && !entry.text.is_empty() {
                entry.text.push('\n');
            }
            entry.text.push_str(&value.text);
            entry.linewise |= linewise;
        } else if name != '"' {
            self.registers.insert(name, value.clone());
        }
        if yank {
            self.registers.insert('0', value.clone());
        }
        self.registers.insert('"', value);
    }

    fn get_register(&self, register: Option<char>, env: &Env) -> Option<Register> {
        let name = register.unwrap_or('"').to_ascii_lowercase();
        let from_clipboard = || {
            let text = (env.clipboard)()?.replace("\r\n", "\n");
            let linewise = text.ends_with('\n');
            Some(Register { text, linewise })
        };
        if name == '+' || name == '*' {
            return from_clipboard();
        }
        match self.registers.get(&name) {
            Some(register) if !register.text.is_empty() => Some(register.clone()),
            // Nothing yanked yet: `p` pastes what was copied elsewhere.
            _ if name == '"' => from_clipboard(),
            _ => None,
        }
    }

    /// Where a motion goes from the caret, and whether it's linewise and inclusive.
    fn motion(&mut self, buffer: &Buffer, motion: Motion, count: Option<usize>, operator: bool) -> Option<(usize, bool, bool)> {
        let t = &buffer.text;
        let caret = buffer.caret.min(t.len());
        let n = count.unwrap_or(1).max(1);
        let start = line_start(t, caret);
        let col = caret - start;
        let line = line_index(t, caret);
        let lines = line_count(t);
        let vertical = |want: Option<usize>, target: usize| at_column(t, start_of_line(t, target), want.unwrap_or(col), true);
        let result = match motion {
            Motion::Left => {
                if caret == start {
                    return None;
                }
                (caret.saturating_sub(n).max(start), false, false)
            }
            Motion::Right => {
                let end = line_end(t, caret);
                let limit = if operator || self.mode != Mode::Normal { end } else { end.saturating_sub(1).max(start) };
                if caret >= limit && !operator {
                    return Some((caret, false, false));
                }
                ((caret + n).min(limit), false, false)
            }
            Motion::Down | Motion::Up => {
                let target = if motion == Motion::Down { (line + n).min(lines - 1) } else { line.saturating_sub(n) };
                if target == line && operator {
                    return None;
                }
                let want = if self.want == Some(usize::MAX) { Some(usize::MAX) } else { Some(self.want.unwrap_or(col)) };
                self.want = want;
                return Some((vertical(want, target), true, false));
            }
            Motion::WordForward(big) => {
                let mut p = caret;
                let mut previous = caret;
                for _ in 0..n {
                    previous = p;
                    p = word_forward(t, p, big);
                }
                // `dw` on a line's last word stops at the end of that line.
                if operator && line_index(t, p) > line_index(t, previous) {
                    let end = line_end(t, previous);
                    if end > previous || n > 1 {
                        p = end.max(caret);
                    }
                }
                (p, false, false)
            }
            Motion::WordBack(big) => ((0..n).fold(caret, |p, _| word_back(t, p, big)), false, false),
            Motion::WordEnd(big) => ((0..n).fold(caret, |p, _| word_end(t, p, big)), false, true),
            Motion::WordEndBack(big) => ((0..n).fold(caret, |p, _| word_end_back(t, p, big)), false, true),
            Motion::LineStart => (start, false, false),
            Motion::FirstNonBlank => (first_non_blank(t, caret), false, false),
            Motion::LineEnd => {
                self.want = Some(usize::MAX);
                let target = start_of_line(t, (line + n - 1).min(lines - 1));
                let end = line_end(t, target);
                if end == target {
                    return Some((end, false, false));
                }
                return Some((end - 1, false, true));
            }
            Motion::FirstLine | Motion::LastLine => {
                let target = match count {
                    Some(number) => number.saturating_sub(1).min(lines - 1),
                    None if motion == Motion::FirstLine => 0,
                    None => lines - 1,
                };
                (first_non_blank(t, start_of_line(t, target)), true, false)
            }
            Motion::NextLine | Motion::PreviousLine | Motion::CurrentLine => {
                let target = match motion {
                    Motion::NextLine => line + n,
                    Motion::PreviousLine => {
                        if line < n {
                            return None;
                        }
                        line - n
                    }
                    _ => line + n - 1,
                };
                if target >= lines {
                    return None;
                }
                (first_non_blank(t, start_of_line(t, target)), true, false)
            }
            Motion::ParagraphForward => {
                let mut l = line;
                for _ in 0..n {
                    while l < lines && is_empty_line(t, l) {
                        l += 1;
                    }
                    while l < lines && !is_empty_line(t, l) {
                        l += 1;
                    }
                    if l >= lines {
                        break;
                    }
                }
                if l >= lines { (t.len(), false, false) } else { (start_of_line(t, l), false, false) }
            }
            Motion::ParagraphBack => {
                let mut l = line;
                for _ in 0..n {
                    while l > 0 && is_empty_line(t, l) {
                        l -= 1;
                    }
                    while l > 0 && !is_empty_line(t, l) {
                        l -= 1;
                    }
                }
                (start_of_line(t, l), false, false)
            }
            Motion::Bracket => (matching_bracket(t, caret)?, false, true),
            Motion::Find(kind, ch) => {
                self.last_find = Some((kind, ch));
                (find_in_line(t, caret, kind, ch, n, false)?, false, matches!(kind, 'f' | 't'))
            }
            Motion::RepeatFind(reverse) => {
                let (kind, ch) = self.last_find?;
                let kind = if reverse {
                    match kind {
                        'f' => 'F',
                        'F' => 'f',
                        't' => 'T',
                        _ => 't',
                    }
                } else {
                    kind
                };
                (find_in_line(t, caret, kind, ch, n, true)?, false, matches!(kind, 'f' | 't'))
            }
            Motion::SearchNext(reverse) => {
                let Some(search) = self.search.clone() else {
                    self.message = Some("No previous search".into());
                    return None;
                };
                let forward = search.forward != reverse;
                let mut p = caret;
                for _ in 0..n {
                    p = self.search_from(t, p, &search, forward)?;
                }
                (p, false, false)
            }
            Motion::SearchWord(forward) => {
                let (from, to) = self.word_at(t, caret)?;
                let search = Search { pattern: t[from..to].to_vec(), forward, whole_word: true };
                self.search = Some(search.clone());
                let mut p = from;
                for _ in 0..n {
                    p = self.search_from(t, p, &search, forward)?;
                }
                (p, false, false)
            }
        };
        if !matches!(motion, Motion::Down | Motion::Up | Motion::LineEnd) {
            self.want = None;
        }
        Some(result)
    }

    fn search_from(&mut self, t: &[char], from: usize, search: &Search, forward: bool) -> Option<usize> {
        match find_match(t, from, search, forward) {
            Some((at, wrapped)) => {
                if wrapped {
                    self.message = Some(if forward { "Search hit the end, continuing at the top" } else { "Search hit the top, continuing at the end" }.into());
                }
                Some(at)
            }
            None => {
                let pattern: String = search.pattern.iter().collect();
                self.message = Some(format!("Pattern not found: {pattern}"));
                None
            }
        }
    }

    /// The word under or after the caret, for `*` and `#`.
    fn word_at(&self, t: &[char], caret: usize) -> Option<(usize, usize)> {
        let end = line_end(t, caret);
        let at = (caret..end).find(|i| is_word_char(t[*i]))?;
        let mut from = at;
        while from > line_start(t, caret) && is_word_char(t[from - 1]) {
            from -= 1;
        }
        let mut to = at;
        while to < end && is_word_char(t[to]) {
            to += 1;
        }
        Some((from, to))
    }

    /// `iw`, `a(`, `i"` and the rest.
    fn object(&self, t: &[char], caret: usize, object: char, around: bool, count: usize) -> Option<Span> {
        let n = t.len();
        let caret = caret.min(n);
        let (start, end) = (line_start(t, caret), line_end(t, caret));
        match object {
            'w' | 'W' => {
                let big = object == 'W';
                if caret >= end {
                    return None;
                }
                let c = class(t[caret], big);
                let mut from = caret;
                while from > start && class(t[from - 1], big) == c {
                    from -= 1;
                }
                let mut to = caret + 1;
                while to < end && class(t[to], big) == c {
                    to += 1;
                }
                for _ in 1..count {
                    if to >= end {
                        break;
                    }
                    let c = class(t[to], big);
                    while to < end && class(t[to], big) == c {
                        to += 1;
                    }
                }
                if around {
                    if c != 0 {
                        let mut more = to;
                        while more < end && class(t[more], big) == 0 {
                            more += 1;
                        }
                        if more > to {
                            to = more;
                        } else {
                            while from > start && class(t[from - 1], big) == 0 {
                                from -= 1;
                            }
                        }
                    } else if to < end {
                        let c = class(t[to], big);
                        while to < end && class(t[to], big) == c {
                            to += 1;
                        }
                    }
                }
                Some(Span { from, to, linewise: false })
            }
            '"' | '\'' | '`' => {
                let quotes: Vec<usize> = (start..end).filter(|i| t[*i] == object && (*i == start || t[*i - 1] != '\\')).collect();
                let pair = quotes
                    .chunks_exact(2)
                    .find(|pair| pair[0] <= caret && caret <= pair[1])
                    .or_else(|| quotes.chunks_exact(2).find(|pair| pair[0] > caret))?;
                let (open, close) = (pair[0], pair[1]);
                if around {
                    let mut to = close + 1;
                    while to < end && (t[to] == ' ' || t[to] == '\t') {
                        to += 1;
                    }
                    Some(Span { from: open, to, linewise: false })
                } else {
                    Some(Span { from: open + 1, to: close, linewise: false })
                }
            }
            '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B' | '<' | '>' => {
                let (open, close) = match object {
                    '(' | ')' | 'b' => ('(', ')'),
                    '[' | ']' => ('[', ']'),
                    '<' | '>' => ('<', '>'),
                    _ => ('{', '}'),
                };
                let mut from = caret;
                let mut found = None;
                for _ in 0..count.max(1) {
                    let mut depth = 0;
                    let mut i = from;
                    let mut hit = None;
                    // On a closing bracket, it's the one that counts.
                    if i < n && t[i] == close && found.is_none() {
                        depth = 1;
                        if i == 0 {
                            return None;
                        }
                        i -= 1;
                    } else if i < n && t[i] == open && found.is_none() {
                        hit = Some(i);
                    }
                    if hit.is_none() {
                        loop {
                            if i < n && t[i] == close && Some(i) != found {
                                depth += 1;
                            } else if i < n && t[i] == open {
                                if depth == 0 {
                                    hit = Some(i);
                                    break;
                                }
                                depth -= 1;
                            }
                            if i == 0 {
                                break;
                            }
                            i -= 1;
                        }
                    }
                    let o = hit?;
                    found = Some(o);
                    from = o.saturating_sub(1);
                    if o == 0 {
                        break;
                    }
                }
                let o = found?;
                let mut depth = 0;
                let c = (o..n).find(|i| {
                    if t[*i] == open {
                        depth += 1;
                    } else if t[*i] == close {
                        depth -= 1;
                        return depth == 0;
                    }
                    false
                })?;
                if around { Some(Span { from: o, to: c + 1, linewise: false }) } else { Some(Span { from: o + 1, to: c, linewise: false }) }
            }
            'p' | 'P' => {
                let lines = line_count(t);
                let line = line_index(t, caret);
                let blank = is_empty_line(t, line);
                let mut first = line;
                while first > 0 && is_empty_line(t, first - 1) == blank {
                    first -= 1;
                }
                let mut last = line;
                while last + 1 < lines && is_empty_line(t, last + 1) == blank {
                    last += 1;
                }
                if around {
                    let before = last;
                    while last + 1 < lines && is_empty_line(t, last + 1) != blank {
                        last += 1;
                    }
                    if last == before {
                        while first > 0 && is_empty_line(t, first - 1) != blank {
                            first -= 1;
                        }
                    }
                }
                Some(Span { from: start_of_line(t, first), to: start_of_line(t, last), linewise: true })
            }
            _ => None,
        }
    }

    /// Carries out an operator. Returns true if the text changed.
    fn operate(&mut self, buffer: &mut Buffer, op: Operator, span: Span, register: Option<char>, out: &mut Outcome) -> bool {
        let t = &mut buffer.text;
        let n = t.len();
        let span = Span { from: span.from.min(n), to: span.to.min(n), ..span };
        match op {
            Operator::Yank => {
                if span.linewise {
                    let (_, _, text) = line_range(t, span);
                    self.set_register(register, text, true, true, out);
                    let first = line_start(t, span.from.min(span.to));
                    if first < line_start(t, buffer.caret) {
                        buffer.caret = at_column(t, first, buffer.caret - line_start(t, buffer.caret), true);
                    }
                } else {
                    let text: String = t[span.from..span.to].iter().collect();
                    self.set_register(register, text, false, true, out);
                    buffer.caret = span.from.min(buffer.caret);
                }
                false
            }
            Operator::Delete => {
                if span.linewise {
                    let (from, to, text) = line_range(t, span);
                    self.set_register(register, text, true, false, out);
                    t.drain(from..to);
                    let at = from.min(t.len());
                    let at = if from > 0 && to == n && from < n { line_start(t, at) } else { at };
                    buffer.caret = first_non_blank(t, at);
                } else {
                    if span.from >= span.to {
                        return false;
                    }
                    let text: String = t[span.from..span.to].iter().collect();
                    self.set_register(register, text, false, false, out);
                    t.drain(span.from..span.to);
                    buffer.caret = span.from;
                }
                true
            }
            Operator::Change => {
                if span.linewise {
                    let first = line_start(t, span.from.min(span.to));
                    let last_end = line_end(t, span.from.max(span.to));
                    let (_, _, text) = line_range(t, span);
                    self.set_register(register, text, true, false, out);
                    let indent: Vec<char> = t[first..first_non_blank(t, first)].to_vec();
                    t.splice(first..last_end, indent.iter().copied());
                    buffer.caret = first + indent.len();
                } else {
                    let text: String = t[span.from..span.to].iter().collect();
                    self.set_register(register, text, false, false, out);
                    t.drain(span.from..span.to);
                    buffer.caret = span.from;
                }
                self.mode = Mode::Insert;
                true
            }
            Operator::Indent | Operator::Outdent => {
                let first = line_index(t, span.from.min(span.to));
                let last = line_index(t, if span.linewise { span.from.max(span.to) } else { span.to.max(span.from + 1) - 1 });
                for line in first..=last {
                    let start = start_of_line(t, line);
                    let end = line_end(t, start);
                    if op == Operator::Indent {
                        if end > start {
                            for (k, c) in SHIFT.chars().enumerate() {
                                t.insert(start + k, c);
                            }
                        }
                    } else if start < end && t[start] == '\t' {
                        t.remove(start);
                    } else {
                        let spaces = t[start..end].iter().take(SHIFT.len()).take_while(|c| **c == ' ').count();
                        t.drain(start..start + spaces);
                    }
                }
                buffer.caret = first_non_blank(t, start_of_line(t, first));
                true
            }
            Operator::Lower | Operator::Upper | Operator::ToggleCase => {
                let (from, to) = if span.linewise {
                    (line_start(t, span.from.min(span.to)), line_end(t, span.from.max(span.to)))
                } else {
                    (span.from, span.to)
                };
                for c in t[from..to].iter_mut() {
                    let changed = match op {
                        Operator::Lower => c.to_lowercase().next(),
                        Operator::Upper => c.to_uppercase().next(),
                        _ if c.is_uppercase() => c.to_lowercase().next(),
                        _ => c.to_uppercase().next(),
                    };
                    // Only one-for-one changes, so positions stay put.
                    if let Some(single) = changed {
                        if single.len_utf16() == c.len_utf16() {
                            *c = single;
                        }
                    }
                }
                buffer.caret = from;
                true
            }
        }
    }

    fn span_for(&mut self, buffer: &Buffer, target: Target, op: Operator, count: Option<usize>) -> Option<Span> {
        let t = &buffer.text;
        let caret = buffer.caret.min(t.len());
        let multiply = |inner: Option<usize>| match (count, inner) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1) * b.unwrap_or(1)),
        };
        match target {
            Target::Lines(inner) => {
                let lines = multiply(inner).unwrap_or(1);
                let last = (line_index(t, caret) + lines - 1).min(line_count(t) - 1);
                Some(Span { from: caret, to: start_of_line(t, last), linewise: true })
            }
            Target::Object(object, around) => self.object(t, caret, object, around, multiply(None).unwrap_or(1)),
            Target::Motion(motion, inner) => {
                let count = multiply(inner);
                // `cw` and `ce` on a word change to the end of it, keeping the space after it.
                if op == Operator::Change && caret < t.len() && !t[caret].is_whitespace() {
                    if let Motion::WordForward(big) | Motion::WordEnd(big) = motion {
                        let c = class(t[caret], big);
                        let mut end = caret;
                        while end + 1 < t.len() && class(t[end + 1], big) == c {
                            end += 1;
                        }
                        for _ in 1..count.unwrap_or(1) {
                            end = word_end(t, end, big);
                        }
                        return Some(Span { from: caret, to: (end + 1).min(t.len()), linewise: false });
                    }
                }
                let (pos, linewise, inclusive) = self.motion(buffer, motion, count, true)?;
                if linewise {
                    return Some(Span { from: caret, to: pos, linewise: true });
                }
                let (a, b) = (caret.min(pos), caret.max(pos));
                let b = if inclusive { (b + 1).min(t.len()) } else { b };
                Some(Span { from: a, to: b, linewise: false })
            }
        }
    }

    fn run(&mut self, buffer: &mut Buffer, command: Command, env: &Env, out: &mut Outcome) -> bool {
        let count = command.count;
        let n = count.unwrap_or(1).max(1);
        let register = command.register;
        if !matches!(command.action, Action::Move(_)) {
            self.want = None;
        }
        match command.action {
            Action::Move(motion) => {
                if let Some((pos, _, _)) = self.motion(buffer, motion, count, false) {
                    buffer.caret = pos;
                }
                false
            }
            Action::Operate(op, target) => {
                let Some(span) = self.span_for(buffer, target, op, count) else { return false };
                self.operate(buffer, op, span, register, out)
            }
            Action::OperateSelection(op, linewise) => {
                let Some((from, to)) = self.selection(buffer) else { return false };
                let linewise = linewise || self.mode == Mode::VisualLine;
                let span = if linewise { Span { from, to: to.saturating_sub(1).max(from), linewise: true } } else { Span { from, to, linewise: false } };
                self.mode = Mode::Normal;
                let changed = self.operate(buffer, op, span, register, out);
                if op == Operator::Yank || !linewise && matches!(op, Operator::Lower | Operator::Upper | Operator::ToggleCase) {
                    buffer.caret = from;
                }
                changed
            }
            Action::SelectObject(object, around) => {
                let Some(span) = self.object(&buffer.text, buffer.caret, object, around, n) else { return false };
                if span.linewise {
                    self.mode = Mode::VisualLine;
                    self.anchor = span.from;
                    buffer.caret = span.to;
                } else if span.to > span.from {
                    self.anchor = span.from;
                    buffer.caret = span.to - 1;
                }
                false
            }
            Action::Replace(ch) => self.replace_chars(buffer, ch, n),
            Action::Swap => {
                std::mem::swap(&mut self.anchor, &mut buffer.caret);
                false
            }
            Action::Record(name) => {
                if let Some((register, mut keys)) = self.recording.take() {
                    // The `q` that stopped it isn't part of it.
                    keys.pop();
                    self.macros.insert(register, keys);
                } else if name.is_ascii_alphanumeric() || name == '"' {
                    self.recording = Some((name.to_ascii_lowercase(), Vec::new()));
                }
                false
            }
            Action::Play(name) => {
                let name = if name == '@' { match self.last_macro { Some(name) => name, None => return false } } else { name.to_ascii_lowercase() };
                let Some(keys) = self.macros.get(&name).cloned() else { return false };
                self.last_macro = Some(name);
                if self.replaying >= MAX_DEPTH {
                    return false;
                }
                self.replaying += 1;
                for _ in 0..n {
                    for key in &keys {
                        let outcome = self.key(buffer, *key, env);
                        out.requests.extend(outcome.requests);
                    }
                }
                self.replaying -= 1;
                false
            }
            Action::Z(c) => {
                match c {
                    'z' | '.' => out.requests.push(Request::ScrollCaret(Place::Middle)),
                    't' | '\n' => out.requests.push(Request::ScrollCaret(Place::Top)),
                    'b' | '-' => out.requests.push(Request::ScrollCaret(Place::Bottom)),
                    _ => {}
                }
                false
            }
            Action::BigZ(c) => {
                match c {
                    'Z' => out.requests.extend([Request::Save, Request::Close]),
                    'Q' => out.requests.push(Request::Close),
                    _ => {}
                }
                false
            }
            Action::G(c) => match c {
                'J' => self.join(buffer, n, false),
                'j' => {
                    out.requests.push(Request::ScreenLines(n as i32));
                    false
                }
                'k' => {
                    out.requests.push(Request::ScreenLines(-(n as i32)));
                    false
                }
                'I' => {
                    buffer.caret = line_start(&buffer.text, buffer.caret);
                    self.mode = Mode::Insert;
                    false
                }
                'i' => {
                    self.mode = Mode::Insert;
                    false
                }
                _ => false,
            },
            Action::Simple(key) => self.simple(buffer, key, count, register, env, out),
        }
    }

    fn replace_chars(&mut self, buffer: &mut Buffer, ch: char, n: usize) -> bool {
        if let Some((from, to)) = self.selection(buffer) {
            let t = &mut buffer.text;
            for c in t[from..to].iter_mut() {
                if *c != '\n' {
                    *c = ch;
                }
            }
            self.mode = Mode::Normal;
            buffer.caret = from;
            return true;
        }
        let caret = buffer.caret;
        let t = &mut buffer.text;
        let end = line_end(t, caret);
        if caret + n > end {
            return false;
        }
        if ch == '\n' {
            t.splice(caret..caret + n, ['\n']);
            buffer.caret = caret + 1;
        } else {
            for c in t[caret..caret + n].iter_mut() {
                *c = ch;
            }
            buffer.caret = caret + n - 1;
        }
        true
    }

    fn join(&mut self, buffer: &mut Buffer, n: usize, spaces: bool) -> bool {
        let mut joins = n.saturating_sub(1).max(1);
        let mut from = buffer.caret;
        if let Some((start, end)) = self.selection(buffer) {
            from = start;
            let lines = line_index(&buffer.text, end.saturating_sub(1)) - line_index(&buffer.text, start);
            joins = lines.max(1);
            self.mode = Mode::Normal;
        }
        let t = &mut buffer.text;
        let mut changed = false;
        for _ in 0..joins {
            let end = line_end(t, from);
            if end >= t.len() {
                break;
            }
            let mut next = end + 1;
            if spaces {
                while next < t.len() && (t[next] == ' ' || t[next] == '\t') {
                    next += 1;
                }
            }
            let ends_blank = end == line_start(t, end) || t[end - 1] == ' ' || t[end - 1] == '\t';
            let joint = if spaces && !ends_blank && next < t.len() && t[next] != '\n' && t[next] != ')' { " " } else { "" };
            t.splice(end..next, joint.chars());
            buffer.caret = end;
            from = end;
            changed = true;
        }
        changed
    }

    fn put(&mut self, buffer: &mut Buffer, register: Option<char>, after: bool, n: usize, env: &Env) -> bool {
        let Some(value) = self.get_register(register, env) else { return false };
        if value.text.is_empty() {
            return false;
        }
        let t = &mut buffer.text;
        let caret = buffer.caret.min(t.len());
        if value.linewise {
            let mut lines = value.text.repeat(n);
            if !lines.ends_with('\n') {
                lines.push('\n');
            }
            let at = if after { line_end(t, caret) } else { line_start(t, caret) };
            if after {
                // After the line's own break, or with a new one if it's the last line.
                if at < t.len() {
                    t.splice(at + 1..at + 1, lines.chars());
                    buffer.caret = first_non_blank(t, at + 1);
                } else {
                    let body = lines.strip_suffix('\n').unwrap_or(&lines);
                    let insert: Vec<char> = std::iter::once('\n').chain(body.chars()).collect();
                    t.splice(at..at, insert);
                    buffer.caret = first_non_blank(t, at + 1);
                }
            } else {
                t.splice(at..at, lines.chars());
                buffer.caret = first_non_blank(t, at);
            }
        } else {
            let text: Vec<char> = value.text.repeat(n).chars().collect();
            let at = if after && caret < line_end(t, caret) { caret + 1 } else { caret };
            let length = text.len();
            let multiline = text.contains(&'\n');
            t.splice(at..at, text);
            buffer.caret = if multiline { at } else { at + length - 1 };
        }
        true
    }

    fn add_to_number(&mut self, buffer: &mut Buffer, delta: i64) -> bool {
        let t = &mut buffer.text;
        let caret = buffer.caret;
        let end = line_end(t, caret);
        let Some(mut at) = (caret..end).find(|i| t[*i].is_ascii_digit()) else { return false };
        while at > line_start(t, caret) && t[at - 1].is_ascii_digit() {
            at -= 1;
        }
        let negative = at > line_start(t, caret) && t[at - 1] == '-';
        let from = if negative { at - 1 } else { at };
        let mut to = at;
        while to < end && t[to].is_ascii_digit() {
            to += 1;
        }
        let digits: String = t[at..to].iter().collect();
        let Ok(value) = digits.parse::<i64>() else { return false };
        let value = if negative { -value } else { value };
        let new = value.saturating_add(delta).to_string();
        let length = new.chars().count();
        t.splice(from..to, new.chars());
        buffer.caret = from + length - 1;
        true
    }

    fn simple(&mut self, buffer: &mut Buffer, key: Key, count: Option<usize>, register: Option<char>, env: &Env, out: &mut Outcome) -> bool {
        let n = count.unwrap_or(1).max(1);
        let caret = buffer.caret.min(buffer.text.len());
        let half = (env.page_lines / 2).max(1);
        let page = env.page_lines.saturating_sub(2).max(1);
        let line_motion = |vim: &mut Vim, buffer: &mut Buffer, lines: usize, down: bool| {
            let motion = if down { Motion::Down } else { Motion::Up };
            if let Some((pos, _, _)) = vim.motion(buffer, motion, Some(lines), false) {
                buffer.caret = pos;
            }
        };
        let operate = |vim: &mut Vim, buffer: &mut Buffer, op: Operator, target: Target, out: &mut Outcome| -> bool {
            let Some(span) = vim.span_for(buffer, target, op, count) else { return false };
            vim.operate(buffer, op, span, register, out)
        };
        match key {
            Key::Char('x') | Key::Delete => {
                if line_end(&buffer.text, caret) == line_start(&buffer.text, caret) {
                    return false;
                }
                operate(self, buffer, Operator::Delete, Target::Motion(Motion::Right, None), out)
            }
            Key::Char('X') => operate(self, buffer, Operator::Delete, Target::Motion(Motion::Left, None), out),
            Key::Char('s') => {
                let changed = if line_end(&buffer.text, caret) > caret {
                    operate(self, buffer, Operator::Change, Target::Motion(Motion::Right, None), out)
                } else {
                    false
                };
                self.mode = Mode::Insert;
                changed
            }
            Key::Char('S') => operate(self, buffer, Operator::Change, Target::Lines(None), out),
            Key::Char('C') => {
                let span = Span { from: caret, to: line_end(&buffer.text, caret), linewise: false };
                let span = if n > 1 { self.span_for(buffer, Target::Motion(Motion::LineEnd, None), Operator::Change, count).unwrap_or(span) } else { span };
                self.operate(buffer, Operator::Change, span, register, out)
            }
            Key::Char('D') => {
                let span = Span { from: caret, to: line_end(&buffer.text, caret), linewise: false };
                let span = if n > 1 { self.span_for(buffer, Target::Motion(Motion::LineEnd, None), Operator::Delete, count).unwrap_or(span) } else { span };
                self.operate(buffer, Operator::Delete, span, register, out)
            }
            Key::Char('Y') => operate(self, buffer, Operator::Yank, Target::Lines(None), out),
            Key::Char('p') => {
                if let Some((from, to)) = self.selection(buffer) {
                    return self.replace_selection(buffer, from, to, register, env, out);
                }
                self.put(buffer, register, true, n, env)
            }
            Key::Char('P') | Key::Ctrl('v') => {
                if let Some((from, to)) = self.selection(buffer) {
                    return self.replace_selection(buffer, from, to, register, env, out);
                }
                let register = if key == Key::Ctrl('v') { Some('+') } else { register };
                self.put(buffer, register, false, n, env)
            }
            Key::Char('J') => self.join(buffer, n.max(2), true),
            Key::Char('~') => {
                let end = line_end(&buffer.text, caret);
                if caret >= end {
                    return false;
                }
                let to = (caret + n).min(end);
                let changed = self.operate(buffer, Operator::ToggleCase, Span { from: caret, to, linewise: false }, None, out);
                buffer.caret = to.min(end.saturating_sub(1).max(caret));
                changed
            }
            Key::Char('u') => {
                out.requests.push(Request::Undo(n));
                false
            }
            Key::Ctrl('r') => {
                out.requests.push(Request::Redo(n));
                false
            }
            Key::Char('.') => {
                let keys = self.last_change.clone();
                if keys.is_empty() || self.replaying >= MAX_DEPTH {
                    return false;
                }
                self.replaying += 1;
                self.repeating_change = true;
                for _ in 0..n {
                    for key in &keys {
                        let outcome = self.key(buffer, *key, env);
                        out.requests.extend(outcome.requests);
                    }
                }
                if self.mode == Mode::Insert {
                    self.key(buffer, Key::Esc, env);
                }
                self.repeating_change = false;
                self.replaying -= 1;
                false
            }
            Key::Char('i') => {
                self.mode = Mode::Insert;
                false
            }
            Key::Char('a') => {
                if caret < line_end(&buffer.text, caret) {
                    buffer.caret = caret + 1;
                }
                self.mode = Mode::Insert;
                false
            }
            Key::Char('I') => {
                buffer.caret = first_non_blank(&buffer.text, caret);
                self.mode = Mode::Insert;
                false
            }
            Key::Char('A') => {
                buffer.caret = line_end(&buffer.text, caret);
                self.mode = Mode::Insert;
                false
            }
            Key::Char('o') | Key::Char('O') => {
                let t = &mut buffer.text;
                let indent: Vec<char> = t[line_start(t, caret)..first_non_blank(t, caret)].to_vec();
                if key == Key::Char('o') {
                    let at = line_end(t, caret);
                    let insert: Vec<char> = std::iter::once('\n').chain(indent.iter().copied()).collect();
                    let length = insert.len();
                    t.splice(at..at, insert);
                    buffer.caret = at + length;
                } else {
                    let at = line_start(t, caret);
                    let insert: Vec<char> = indent.iter().copied().chain(std::iter::once('\n')).collect();
                    t.splice(at..at, insert);
                    buffer.caret = at + indent.len();
                }
                self.mode = Mode::Insert;
                true
            }
            Key::Char('v') | Key::Char('V') => {
                let wanted = if key == Key::Char('v') { Mode::Visual } else { Mode::VisualLine };
                if self.mode == wanted {
                    self.mode = Mode::Normal;
                } else {
                    if self.mode == Mode::Normal {
                        self.anchor = caret;
                    }
                    self.mode = wanted;
                }
                false
            }
            Key::Char(c @ (':' | '/' | '?')) => {
                let mut text = String::new();
                self.prompt_lines = None;
                if c == ':' {
                    if let Some((from, to)) = self.selection(buffer) {
                        self.prompt_lines = Some((line_index(&buffer.text, from), line_index(&buffer.text, to.saturating_sub(1).max(from))));
                        text.push_str("'<,'>");
                    } else if let Some(count) = count {
                        text.push_str(&format!(".,.+{}", count - 1));
                    }
                }
                self.prompt = Some((c, text));
                false
            }
            Key::Ctrl('a') => self.add_to_number(buffer, n as i64),
            Key::Ctrl('x') => self.add_to_number(buffer, -(n as i64)),
            Key::Ctrl('d') | Key::Ctrl('u') => {
                let lines = count.unwrap_or(half);
                let down = key == Key::Ctrl('d');
                line_motion(self, buffer, lines, down);
                buffer.caret = first_non_blank(&buffer.text, buffer.caret);
                out.requests.push(Request::Scroll(if down { lines as i32 } else { -(lines as i32) }));
                false
            }
            Key::Ctrl('f') | Key::Ctrl('b') => {
                let down = key == Key::Ctrl('f');
                line_motion(self, buffer, page * n, down);
                buffer.caret = first_non_blank(&buffer.text, buffer.caret);
                out.requests.push(Request::Scroll(if down { (page * n) as i32 } else { -((page * n) as i32) }));
                false
            }
            Key::Ctrl('e') => {
                out.requests.push(Request::Scroll(n as i32));
                false
            }
            Key::Ctrl('y') => {
                out.requests.push(Request::Scroll(-(n as i32)));
                false
            }
            Key::Ctrl('s') => {
                out.requests.push(Request::Save);
                false
            }
            Key::Ctrl('w') => {
                out.requests.push(Request::Close);
                false
            }
            _ => false,
        }
    }

    fn replace_selection(&mut self, buffer: &mut Buffer, from: usize, to: usize, register: Option<char>, env: &Env, out: &mut Outcome) -> bool {
        let Some(value) = self.get_register(register, env) else { return false };
        let linewise = self.mode == Mode::VisualLine;
        self.mode = Mode::Normal;
        let t = &mut buffer.text;
        let (from, to) = if linewise { (from, if to == t.len() && t.last() != Some(&'\n') { to } else { to.saturating_sub(1).max(from) }) } else { (from, to) };
        let replaced: String = t[from..to].iter().collect();
        let mut text = value.text.clone();
        if linewise && text.ends_with('\n') {
            text.pop();
        } else if !linewise && value.linewise {
            text = format!("\n{}", text);
        }
        let length = text.chars().count();
        t.splice(from..to, text.chars());
        buffer.caret = if linewise || value.linewise { first_non_blank(t, from) } else { (from + length).saturating_sub(1) };
        // What was there takes the register's place, as in Vim.
        self.set_register(None, replaced, linewise, false, out);
        true
    }

    // --- `:`, `/` and `?` -----------------------------------------------------------------

    fn prompt_key(&mut self, buffer: &mut Buffer, key: Key, out: &mut Outcome) {
        let Some((kind, text)) = self.prompt.as_mut() else { return };
        let kind = *kind;
        match key {
            Key::Esc | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.prompt = None;
            }
            Key::Backspace => {
                if text.pop().is_none() {
                    self.prompt = None;
                }
            }
            Key::Ctrl('u') => text.clear(),
            Key::Ctrl('w') => {
                let trimmed = text.trim_end().len();
                let cut = text[..trimmed].char_indices().rfind(|(_, c)| !is_word_char(*c)).map_or(0, |(i, c)| i + c.len_utf8());
                text.truncate(cut);
            }
            Key::Char(c) => text.push(c),
            Key::Tab => text.push('\t'),
            Key::Enter => {
                let text = std::mem::take(text);
                self.prompt = None;
                if kind == ':' {
                    self.mode = Mode::Normal;
                    self.ex(buffer, &text, out);
                } else {
                    let pattern: Vec<char> = if text.is_empty() {
                        match &self.search {
                            Some(search) => search.pattern.clone(),
                            None => return,
                        }
                    } else {
                        text.chars().collect()
                    };
                    let search = Search { pattern, forward: kind == '/', whole_word: false };
                    self.search = Some(search.clone());
                    if let Some(at) = self.search_from(&buffer.text, buffer.caret, &search, search.forward) {
                        buffer.caret = at;
                    }
                }
            }
            _ => {}
        }
    }

    /// Reads a `:` range such as `%`, `'<,'>`, `3`, `.,$` or `.,.+2`, as lines counted from 0.
    fn parse_range<'a>(&self, buffer: &Buffer, text: &'a str) -> (Option<(usize, usize)>, &'a str) {
        let t = &buffer.text;
        let last = line_count(t) - 1;
        let current = line_index(t, buffer.caret);
        if let Some(rest) = text.strip_prefix('%') {
            return (Some((0, last)), rest);
        }
        if let Some(rest) = text.strip_prefix("'<,'>") {
            return (self.prompt_lines.or(Some((current, current))), rest);
        }
        let address = |s: &'a str| -> Option<(usize, &'a str)> {
            let (base, mut rest) = if let Some(rest) = s.strip_prefix('.') {
                (current, rest)
            } else if let Some(rest) = s.strip_prefix('$') {
                (last, rest)
            } else {
                let digits = s.bytes().take_while(u8::is_ascii_digit).count();
                if digits > 0 {
                    (s[..digits].parse::<usize>().ok()?.saturating_sub(1), &s[digits..])
                } else if s.starts_with(['+', '-']) {
                    (current, s)
                } else {
                    return None;
                }
            };
            let mut line = base as i64;
            while let Some(sign) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
                let after = &rest[1..];
                let digits = after.bytes().take_while(u8::is_ascii_digit).count();
                let amount = if digits == 0 { 1 } else { after[..digits].parse::<i64>().unwrap_or(0) };
                line += if sign == '+' { amount } else { -amount };
                rest = &after[digits..];
            }
            Some((line.clamp(0, last as i64) as usize, rest))
        };
        let Some((first, rest)) = address(text) else { return (None, text) };
        if let Some(after) = rest.strip_prefix(',') {
            if let Some((second, rest)) = address(after) {
                return (Some((first.min(second), first.max(second))), rest);
            }
        }
        (Some((first, first)), rest)
    }

    fn ex(&mut self, buffer: &mut Buffer, text: &str, out: &mut Outcome) {
        let text = text.trim();
        let (range, rest) = self.parse_range(buffer, text);
        let rest = rest.trim_start();
        let name_length = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let (name, args) = rest.split_at(name_length);
        let bang = args.starts_with('!');
        let args = args.trim_start_matches('!').trim();
        let t_lines = line_count(&buffer.text);
        let current = line_index(&buffer.text, buffer.caret);
        if name.is_empty() && (rest.starts_with('>') || rest.starts_with('<')) {
            let (first, last) = range.unwrap_or((current, current));
            let t = &buffer.text;
            let span = Span { from: start_of_line(t, first), to: start_of_line(t, last), linewise: true };
            let op = if rest.starts_with('>') { Operator::Indent } else { Operator::Outdent };
            for _ in 0..rest.chars().take_while(|c| *c == '>' || *c == '<').count() {
                self.operate(buffer, op, span, None, out);
            }
            return;
        }
        match name {
            "" if range.is_some() && args.is_empty() => {
                let (_, line) = range.unwrap_or((current, current));
                buffer.caret = first_non_blank(&buffer.text, start_of_line(&buffer.text, line.min(t_lines - 1)));
            }
            "" if args.is_empty() => {}
            "w" | "write" | "wa" | "wall" | "up" | "update" => out.requests.push(Request::Save),
            "q" | "quit" | "qa" | "qall" | "quita" | "quitall" | "clo" | "close" => out.requests.push(Request::Close),
            "wq" | "x" | "xit" | "exi" | "exit" | "wqa" | "wqall" | "xa" | "xall" => out.requests.extend([Request::Save, Request::Close]),
            "noh" | "nohlsearch" => {}
            "s" | "substitute" => {
                let (first, last) = range.unwrap_or((current, current));
                self.substitute(buffer, first, last, args);
            }
            "d" | "delete" | "y" | "yank" => {
                let (first, last) = range.unwrap_or((current, current));
                let t = &buffer.text;
                let span = Span { from: start_of_line(t, first), to: start_of_line(t, last), linewise: true };
                let op = if name.starts_with('d') { Operator::Delete } else { Operator::Yank };
                let register = args.chars().next().filter(|c| valid_register(*c));
                self.operate(buffer, op, span, register, out);
            }
            "sor" | "sort" => {
                let (first, last) = range.unwrap_or((0, t_lines - 1));
                self.sort(buffer, first, last, bang, args.contains('u'), args.contains('i'));
            }
            "j" | "join" => {
                let (first, last) = range.unwrap_or((current, current + 1));
                buffer.caret = start_of_line(&buffer.text, first);
                self.join(buffer, last - first + 1, true);
            }
            _ => self.message = Some(format!("Not an editor command: {text}")),
        }
    }

    /// `:s/this/that/g`, with plain text rather than patterns.
    fn substitute(&mut self, buffer: &mut Buffer, first: usize, last: usize, args: &str) {
        let mut chars = args.chars();
        let Some(delimiter) = chars.next() else {
            self.message = Some("Use :s/this/that/".into());
            return;
        };
        let parts: Vec<String> = {
            let mut parts = vec![String::new()];
            let mut escaped = false;
            for c in chars {
                if escaped {
                    if c != delimiter {
                        parts.last_mut().unwrap().push('\\');
                    }
                    parts.last_mut().unwrap().push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == delimiter && parts.len() < 3 {
                    parts.push(String::new());
                } else {
                    parts.last_mut().unwrap().push(c);
                }
            }
            parts
        };
        let pattern: Vec<char> = if parts[0].is_empty() {
            match &self.search {
                Some(search) => search.pattern.clone(),
                None => return,
            }
        } else {
            parts[0].chars().collect()
        };
        let replacement: Vec<char> = parts.get(1).map(|s| s.replace("\\n", "\n")).unwrap_or_default().chars().collect();
        let flags = parts.get(2).cloned().unwrap_or_default();
        let all = flags.contains('g');
        let ignore = flags.contains('i') || (!flags.contains('I') && ignores_case(&pattern));
        self.search = Some(Search { pattern: pattern.clone(), forward: true, whole_word: false });
        let mut total = 0;
        let mut lines_changed = 0;
        let mut last_changed = None;
        for line in first..=last {
            let t = &mut buffer.text;
            let start = start_of_line(t, line);
            let mut end = line_end(t, start);
            let mut i = start;
            let mut changed = false;
            while i + pattern.len() <= end {
                if matches_at(t, i, &pattern, false, ignore) {
                    let matched: Vec<char> = t[i..i + pattern.len()].to_vec();
                    let with: Vec<char> = replacement
                        .iter()
                        .flat_map(|c| if *c == '&' { matched.clone() } else { vec![*c] })
                        .collect();
                    let added = with.len();
                    t.splice(i..i + pattern.len(), with);
                    end = end + added - pattern.len();
                    i += added.max(1);
                    total += 1;
                    changed = true;
                    if !all {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if changed {
                lines_changed += 1;
                last_changed = Some(start);
            }
        }
        match last_changed {
            Some(start) => {
                buffer.caret = first_non_blank(&buffer.text, start);
                if total > 1 {
                    self.message = Some(format!("{total} substitutions on {lines_changed} line{}", if lines_changed == 1 { "" } else { "s" }));
                }
            }
            None => {
                let pattern: String = pattern.iter().collect();
                self.message = Some(format!("Pattern not found: {pattern}"));
            }
        }
    }

    fn sort(&mut self, buffer: &mut Buffer, first: usize, last: usize, reverse: bool, unique: bool, ignore_case: bool) {
        let t = &mut buffer.text;
        let from = start_of_line(t, first);
        let to = line_end(t, start_of_line(t, last));
        let text: String = t[from..to].iter().collect();
        let mut lines: Vec<&str> = text.split('\n').collect();
        if ignore_case {
            lines.sort_by_key(|line| line.to_lowercase());
        } else {
            lines.sort();
        }
        if unique {
            lines.dedup_by(|a, b| if ignore_case { a.to_lowercase() == b.to_lowercase() } else { a == b });
        }
        if reverse {
            lines.reverse();
        }
        let sorted = lines.join("\n");
        t.splice(from..to, sorted.chars());
        buffer.caret = from;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env<'static> {
        Env { clipboard: &|| Some("clip".to_string()), page_lines: 20 }
    }

    /// Text with `|` marking the caret.
    fn buffer(marked: &str) -> Buffer {
        let caret = marked.chars().position(|c| c == '|').expect("caret");
        Buffer::new(&marked.replacen('|', "", 1), caret)
    }

    fn marked(buffer: &Buffer) -> String {
        let mut text = buffer.text.clone();
        text.insert(buffer.caret, '|');
        text.into_iter().collect()
    }

    fn keys(text: &str) -> Vec<Key> {
        let mut out = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '<' {
                let name: String = chars.by_ref().take_while(|c| *c != '>').collect();
                out.push(match name.as_str() {
                    "Esc" => Key::Esc,
                    "CR" => Key::Enter,
                    "BS" => Key::Backspace,
                    "Del" => Key::Delete,
                    name if name.starts_with("C-") => Key::Ctrl(name.chars().nth(2).unwrap()),
                    other => panic!("unknown key {other}"),
                });
            } else {
                out.push(Key::Char(c));
            }
        }
        out
    }

    /// Plays keys as the window would: in Insert mode, text it would type itself is typed here.
    fn play(vim: &mut Vim, buffer: &mut Buffer, input: &str) -> Vec<Request> {
        let mut requests = Vec::new();
        for key in keys(input) {
            let outcome = vim.key(buffer, key, &env());
            if outcome.pass {
                let mut typist = Vim::new(Mode::Insert);
                typist.replaying = 1;
                typist.key(buffer, key, &env());
            }
            requests.extend(outcome.requests);
        }
        requests
    }

    fn check(start: &str, input: &str, expected: &str) {
        let mut vim = Vim::new(Mode::Normal);
        let mut b = buffer(start);
        play(&mut vim, &mut b, input);
        assert_eq!(marked(&b), expected, "{start:?} after {input:?}");
    }

    #[test]
    fn moving_around() {
        check("|hello world", "w", "hello |world");
        check("|hello world", "e", "hell|o world");
        check("hello |world", "b", "|hello world");
        check("|foo.bar baz", "w", "foo|.bar baz");
        check("|foo.bar baz", "W", "foo.bar |baz");
        check("hello |world", "0", "|hello world");
        check("|  indented", "^", "  |indented");
        check("|hello", "$", "hell|o");
        check("|one\ntwo\nthree", "G", "one\ntwo\n|three");
        check("one\ntwo\nth|ree", "gg", "|one\ntwo\nthree");
        check("|one\ntwo\nthree", "2G", "one\n|two\nthree");
        check("|one\ntwo\nthree", "jj", "one\ntwo\n|three");
        check("long li|ne\nab\nlong line", "jj", "long line\nab\nlong li|ne");
        check("|a (b c) d", "f(%", "a (b c|) d");
        check("|a,b,c", "f,;", "a,b|,c");
        check("|a,b,c", "t,;", "a,|b,c");
        check("|one\n\ntwo\nthree\n\nfour", "}}", "one\n\ntwo\nthree\n|\nfour");
        check("|abc\n\ndef", "w", "abc\n|\ndef");
        check("x |ab", "ge", "|x ab");
        check("|a\nb\nc\nd", "3j", "a\nb\nc\n|d");
    }

    #[test]
    fn deleting_and_changing() {
        check("|hello world", "dw", "|world");
        check("hello |world", "dw", "hello| ");
        check("|one two three", "d2w", "|three");
        check("|one two three", "2dw", "|three");
        check("|one\ntwo\nthree", "dd", "|two\nthree");
        check("one\ntwo\n|three", "dd", "one\n|two");
        check("|one\ntwo\nthree", "2dd", "|three");
        check("|one\ntwo\nthree", "dj", "|three");
        check("on|e two", "D", "o|n");
        check("|hello", "x", "|ello");
        check("|hello", "3x", "|lo");
        check("hel|lo", "X", "he|lo");
        check("|hello world", "cwbye<Esc>", "by|e world");
        check("|hello world", "ciwbye<Esc>", "by|e world");
        check("say \"hi |there\" ok", "ci\"yo<Esc>", "say \"y|o\" ok");
        check("say \"hi |there\" ok", "da\"", "say |ok");
        check("f(a, |b)", "ci(x<Esc>", "f(|x)");
        check("f(a, |b)", "da(", "|f");
        check("{ a { |b } c }", "di{", "{ a {|} c }");
        check("{ a { |b } c }", "2di{", "{|}");
        check("  |one\ntwo", "ccnew<Esc>", "  ne|w\ntwo");
        check("|one two", "Cx<Esc>", "|x");
        check("|ab", "sX<Esc>", "|Xb");
        check("|hello world", "daw", "|world");
        check("a\n|b\nc\n\nd", "dap", "|d");
        check("|one two", "dtt", "|two");
        check("|one two", "dft", "|wo");
        check("|a\n", "dd", "|");
    }

    #[test]
    fn yanking_and_putting() {
        check("|one\ntwo", "yyp", "one\n|one\ntwo");
        check("|one\ntwo", "yyjp", "one\ntwo\n|one");
        check("one\n|two", "yyP", "one\n|two\ntwo");
        check("|ab", "ylp", "a|ab");
        check("|ab cd", "yw$p", "ab cdab| ");
        check("|one\ntwo", "ddp", "two\n|one");
        check("|ab", "xp", "b|a");
        check("|one", "\"ayy\"byyj\"ap", "one\n|one");
        check("|x", "p", "xcli|p");
        // Over the empty line at the end, which has nothing to replace.
        check("a\n|", "Vp", "a\n|clip");
        check("|x", "\"+P", "cli|px");
        check("|one two", "yiwwviwp", "one on|e");
        check("|a b", "\"Ayw\"Ayw\"ap", "aa a|  b");
    }

    #[test]
    fn insert_commands() {
        check("|b", "ia<Esc>", "|ab");
        check("|a", "ab<Esc>", "a|b");
        check("  |x", "I><Esc>", "  |>x");
        check("|x", "Ay<Esc>", "x|y");
        check("  |a\nb", "onew<Esc>", "  a\n  ne|w\nb");
        check("a\n|b", "Onew<Esc>", "a\nne|w\nb");
        check("|ab", "ix<BS>y<Esc>", "|yab");
        check("one two|", "a<C-w><Esc>", "one| ");
        // In a prompt too, whatever the characters before it: a full-width space is three bytes.
        check("|a\u{3000}b c", "/a\u{3000}zz<C-w>b<CR>", "|a\u{3000}b c");
    }

    #[test]
    fn repeating() {
        check("|a b c d", "dw..", "|d");
        check("|a\nb\nc\nd", "dd2.", "|d");
        check("|x\ny", "A;<Esc>j.", "x;\ny|;");
        check("|ab ab ab", "cwxy<Esc>ww.", "xy ab x|y");
        check("|1 1 1", "r2ll.", "2 |2 1");
        check("|a", ">>.", "    |a");
    }

    #[test]
    fn counts_and_numbers() {
        check("|value 9", "<C-a>", "value 1|0");
        check("|x 5", "3<C-x>", "x |2");
        check("|-3", "5<C-a>", "|2");
        check("|abc", "~~", "AB|c");
        check("|hello", "gUiw", "|HELLO");
        check("|Hi There", "g~~", "|hI tHERE");
        check("|a\nb\nc", "3J", "a b| c");
        check("|a\n  b", "J", "a| b");
        check("|a\n  b", "gJ", "a|  b");
    }

    #[test]
    fn visual_mode() {
        check("|hello world", "vey", "|hello world");
        check("|hello world", "ved", "| world");
        check("|hello world", "vlld", "|lo world");
        check("|hello world", "veU", "|HELLO world");
        check("|one\ntwo\nthree", "Vjd", "|three");
        check("|one\ntwo\nthree", "Vj>", "  |one\n  two\nthree");
        check("|one two", "veoly", "o|ne two");
        check("|one two", "viwcX<Esc>", "|X two");
        check("|one\ntwo", "VyjVp", "one\n|one");
        check("|abc", "vlrx", "|xxc");
    }

    #[test]
    fn searching() {
        check("|one two one two", "/two<CR>", "one |two one two");
        check("|one two one two", "/two<CR>n", "one two one |two");
        check("|one two one two", "/two<CR>nn", "one |two one two");
        check("one two one |two", "?one<CR>", "one two |one two");
        check("|cat Cat cat", "/cat<CR>", "cat |Cat cat");
        check("|cat Cat cat", "/Cat<CR>n", "cat |Cat cat");
        check("|foo foobar foo", "*", "foo foobar |foo");
        check("|a b a", "d/b<CR>", "|a b a");
        check("|a b a", "/b<CR>dn", "a |b a");
    }

    #[test]
    fn ex_commands() {
        let mut vim = Vim::new(Mode::Normal);
        let mut b = buffer("|x");
        assert_eq!(play(&mut vim, &mut b, ":w<CR>"), vec![Request::Save]);
        assert_eq!(play(&mut vim, &mut b, ":wq<CR>"), vec![Request::Save, Request::Close]);
        assert_eq!(play(&mut vim, &mut b, ":q<CR>"), vec![Request::Close]);
        assert_eq!(play(&mut vim, &mut b, "ZZ"), vec![Request::Save, Request::Close]);
        play(&mut vim, &mut b, ":nope<CR>");
        assert_eq!(vim.message(), Some("Not an editor command: nope"));
        check("|a\nb\nc", ":3<CR>", "a\nb\n|c");
        check("|cat cat\ncat", ":s/cat/dog/<CR>", "|dog cat\ncat");
        check("|cat cat\ncat", ":%s/cat/dog/g<CR>", "dog dog\n|dog");
        check("|a.b", ":s/./-&-/<CR>", "|a-.-b");
        check("|c\na\nb", ":sort<CR>", "|a\nb\nc");
        check("|c\na\nb\na", ":%sort u<CR>", "|a\nb\nc");
        check("|one\ntwo\nthree", "Vj:s/o/0/g<CR>", "0ne\n|tw0\nthree");
        check("|a\nb\nc", ":2,3d<CR>", "|a");
        let mut vim = Vim::new(Mode::Normal);
        let mut b = buffer("|x");
        play(&mut vim, &mut b, ":ab");
        assert_eq!(vim.prompt().as_deref(), Some(":ab"));
        play(&mut vim, &mut b, "<BS><BS><BS>");
        assert_eq!(vim.prompt(), None);
    }

    #[test]
    fn macros() {
        check("|1\n2\n3", "qaA.<Esc>jq2@a", "1.\n2.\n3|.");
        check("|a a a a", "qqrbwq@q@@", "b b b |a");
    }

    #[test]
    fn requests_for_the_window() {
        let mut vim = Vim::new(Mode::Normal);
        let mut b = buffer("|x");
        assert_eq!(play(&mut vim, &mut b, "u"), vec![Request::Undo(1)]);
        assert_eq!(play(&mut vim, &mut b, "3<C-r>"), vec![Request::Redo(3)]);
        assert_eq!(play(&mut vim, &mut b, "zz"), vec![Request::ScrollCaret(Place::Middle)]);
        assert_eq!(play(&mut vim, &mut b, "gj"), vec![Request::ScreenLines(1)]);
        assert_eq!(play(&mut vim, &mut b, "\"+yy"), vec![Request::Copy("x\n".into())]);
    }

    #[test]
    fn modes_and_status() {
        let mut vim = Vim::new(Mode::Normal);
        let mut b = buffer("|hello");
        play(&mut vim, &mut b, "2d");
        assert_eq!(vim.pending(), "2d");
        play(&mut vim, &mut b, "<Esc>");
        assert_eq!(vim.pending(), "");
        assert_eq!(vim.mode(), Mode::Normal);
        play(&mut vim, &mut b, "v");
        assert_eq!(vim.mode_name(), "VISUAL");
        assert_eq!(vim.selection(&b), Some((0, 1)));
        play(&mut vim, &mut b, "<Esc>i");
        assert_eq!(vim.mode(), Mode::Insert);
        play(&mut vim, &mut b, "<Esc>qa");
        assert_eq!(vim.recording(), Some('a'));
        play(&mut vim, &mut b, "q");
        assert_eq!(vim.recording(), None);
    }

    #[test]
    fn normal_mode_keeps_the_caret_on_a_character() {
        check("ab|", "<Esc>", "a|b");
        check("|ab\n\ncd", "j", "ab\n|\ncd");
        check("|abc", "$a!<Esc>", "abc|!");
    }

    #[test]
    fn insert_mode_passes_typing_to_the_window() {
        let mut vim = Vim::new(Mode::Insert);
        let mut b = buffer("|");
        assert!(vim.key(&mut b, Key::Char('a'), &env()).pass);
        assert!(vim.key(&mut b, Key::Enter, &env()).pass);
        assert!(!vim.key(&mut b, Key::Esc, &env()).pass);
        assert_eq!(vim.mode(), Mode::Normal);
    }
}
