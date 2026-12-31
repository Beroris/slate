//! Markdown, with the marks showing. This decides how each part of a line looks in the
//! editor, and makes the small edits that keep lists, tasks and emphasis quick to write. No OS
//! calls, and positions are in UTF-16 units, as Windows' text controls count them.

/// How a stretch of text is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Look {
    /// 1 to 6 inside a heading, 0 elsewhere.
    pub heading: u8,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub underline: bool,
    /// Fixed-width, on a faint panel.
    pub code: bool,
    pub tone: Tone,
}

/// Which of the theme's colours a stretch takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    #[default]
    Text,
    /// Markdown's own punctuation, such as `**` and `#`, kept quiet.
    Marker,
    /// Quotes and finished tasks.
    Muted,
    /// Links.
    Link,
    /// Bullets, numbers and task boxes.
    Accent,
    /// Code: language keywords.
    Keyword,
    /// Code: strings and characters.
    Str,
    /// Code: comments.
    Comment,
    /// Code: numbers and constants such as `true`.
    Number,
    /// Code: type names, tags, keys and section names.
    Kind,
    /// Code: punctuation that carries structure, such as `{` and `:`.
    Punct,
    /// Logs: errors.
    Error,
    /// Logs: warnings.
    Warning,
}

/// One stretch of a line, from `start` to `end` in UTF-16 units from the line's start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    pub start: u32,
    pub end: u32,
    pub look: Look,
}

/// How one line is drawn. Its runs cover the whole line, in order, with no gaps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Line {
    pub runs: Vec<Run>,
    /// 1 to 6 for a heading line, which gets room above it.
    pub heading: u8,
}

/// Styles every line of `text`, split on `\n`. A text with n line breaks has n + 1 lines.
pub fn highlight(text: &str) -> Vec<Line> {
    let mut fence = None;
    text.split('\n').map(|line| style_line(line.strip_suffix('\r').unwrap_or(line), &mut fence)).collect()
}

/// An open code fence: its character and how many of them opened it.
type Fence = Option<(char, usize)>;

const MARKER: Look = Look { heading: 0, bold: false, italic: false, strike: false, underline: false, code: false, tone: Tone::Marker };

fn with_tone(look: Look, tone: Tone) -> Look {
    Look { tone, ..look }
}

/// Byte-ranged pieces of a line, turned into UTF-16 runs at the end.
struct Pieces<'a> {
    line: &'a str,
    out: Vec<(usize, usize, Look)>,
}

impl<'a> Pieces<'a> {
    fn push(&mut self, start: usize, end: usize, look: Look) {
        if start >= end {
            return;
        }
        if let Some(last) = self.out.last_mut() {
            if last.1 == start && last.2 == look {
                last.1 = end;
                return;
            }
        }
        self.out.push((start, end, look));
    }

    fn finish(self, heading: u8) -> Line {
        let mut units = Vec::with_capacity(self.line.len() + 1);
        let mut count = 0u32;
        for (index, ch) in self.line.char_indices() {
            while units.len() < index {
                units.push(count);
            }
            units.push(count);
            count += ch.len_utf16() as u32;
        }
        while units.len() <= self.line.len() {
            units.push(count);
        }
        let runs = self.out.into_iter().map(|(start, end, look)| Run { start: units[start], end: units[end], look }).collect();
        Line { runs, heading }
    }
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ' || *b == b'\t').count()
}

fn style_line(line: &str, fence: &mut Fence) -> Line {
    let mut pieces = Pieces { line, out: Vec::new() };
    let indent = leading_spaces(line);
    let rest = &line[indent..];
    let code = Look { code: true, ..Look::default() };

    // Code fences, which carry over from line to line.
    let fence_run = |rest: &str| -> Option<(char, usize)> {
        let first = rest.chars().next()?;
        if first != '`' && first != '~' {
            return None;
        }
        let count = rest.chars().take_while(|c| *c == first).count();
        (count >= 3).then_some((first, count))
    };
    if let Some((ch, count)) = *fence {
        if indent <= 3 {
            if let Some((found, length)) = fence_run(rest) {
                if found == ch && length >= count && rest[length..].trim().is_empty() {
                    *fence = None;
                    pieces.push(0, line.len(), Look { code: true, ..MARKER });
                    return pieces.finish(0);
                }
            }
        }
        pieces.push(0, line.len(), code);
        return pieces.finish(0);
    }
    if indent <= 3 {
        if let Some((ch, count)) = fence_run(rest) {
            // A backtick fence's info string can't have backticks in it.
            if ch == '~' || !rest[count..].contains('`') {
                *fence = Some((ch, count));
                pieces.push(0, indent + count, Look { code: true, ..MARKER });
                pieces.push(indent + count, line.len(), Look { code: true, tone: Tone::Muted, ..Look::default() });
                return pieces.finish(0);
            }
        }
    }

    // Headings.
    if indent <= 3 {
        let hashes = rest.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes) && rest[hashes..].chars().next().is_none_or(|c| c == ' ' || c == '\t') {
            let level = hashes as u8;
            let base = Look { heading: level, bold: true, ..Look::default() };
            let marker_end = indent + hashes + leading_spaces(&rest[hashes..]);
            pieces.push(0, marker_end, Look { heading: level, ..MARKER });
            inline(&mut pieces, marker_end, line.len(), base);
            return pieces.finish(level);
        }
    }

    // A rule: three or more of the same mark, and nothing else but spaces.
    let marks: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
    if indent <= 3 && marks.len() >= 3 {
        let first = marks.chars().next().unwrap_or(' ');
        if matches!(first, '-' | '*' | '_') && marks.chars().all(|c| c == first) {
            pieces.push(0, line.len(), MARKER);
            return pieces.finish(0);
        }
    }

    // Quotes, nested or not.
    if rest.starts_with('>') {
        let mut end = indent;
        let bytes = line.as_bytes();
        while end < line.len() && (bytes[end] == b'>' || bytes[end] == b' ') {
            end += 1;
        }
        pieces.push(0, end, with_tone(MARKER, Tone::Accent));
        inline(&mut pieces, end, line.len(), Look { italic: true, tone: Tone::Muted, ..Look::default() });
        return pieces.finish(0);
    }

    // Tables: the pipes are quiet, and the line under the header is all punctuation.
    if rest.starts_with('|') {
        if rest.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t')) {
            pieces.push(0, line.len(), MARKER);
            return pieces.finish(0);
        }
        let mut cell_start = 0;
        for (index, ch) in line.char_indices() {
            if ch == '|' && (index == 0 || line.as_bytes()[index - 1] != b'\\') {
                inline(&mut pieces, cell_start, index, Look::default());
                pieces.push(index, index + 1, MARKER);
                cell_start = index + 1;
            }
        }
        inline(&mut pieces, cell_start, line.len(), Look::default());
        return pieces.finish(0);
    }

    // List items, with an optional task box.
    if let Some(item) = list_item(line) {
        pieces.push(0, indent, Look::default());
        pieces.push(indent, item.marker_end, with_tone(Look { bold: true, ..Look::default() }, Tone::Accent));
        let mut base = Look::default();
        let mut text_start = item.marker_end;
        if let Some(done) = item.task {
            pieces.push(item.marker_end, item.content_start, with_tone(Look { bold: true, ..Look::default() }, Tone::Accent));
            text_start = item.content_start;
            if done {
                base = Look { strike: true, tone: Tone::Muted, ..Look::default() };
            }
        }
        inline(&mut pieces, text_start, line.len(), base);
        return pieces.finish(0);
    }

    inline(&mut pieces, 0, line.len(), Look::default());
    pieces.finish(0)
}

/// Emphasis, code, strikethrough and links inside one line, from byte `from` to byte `to`.
fn inline(pieces: &mut Pieces<'_>, from: usize, to: usize, base: Look) {
    let line = pieces.line;
    let bytes = line.as_bytes();
    let mut i = from;
    let mut plain = from;
    let before = |index: usize| -> Option<char> { line[..index].chars().next_back() };
    while i < to {
        let ch = line[i..].chars().next().unwrap_or(' ');
        let len = ch.len_utf8();
        // A backslash shows the next mark as itself.
        if ch == '\\' && i + 1 < to && bytes[i + 1].is_ascii_punctuation() {
            pieces.push(plain, i, base);
            pieces.push(i, i + 1, MARKER);
            pieces.push(i + 1, i + 2, base);
            i += 2;
            plain = i;
            continue;
        }
        if ch == '`' {
            let ticks = line[i..to].bytes().take_while(|b| *b == b'`').count();
            let fence = &line[i..i + ticks];
            let search_from = i + ticks;
            let mut found = None;
            let mut at = search_from;
            while let Some(offset) = line[at..to].find(fence) {
                let start = at + offset;
                let run = line[start..to].bytes().take_while(|b| *b == b'`').count();
                if run == ticks {
                    found = Some(start);
                    break;
                }
                at = start + run;
            }
            if let Some(close) = found {
                pieces.push(plain, i, base);
                let code = Look { code: true, heading: base.heading, ..Look::default() };
                pieces.push(i, search_from, Look { code: true, heading: base.heading, ..MARKER });
                pieces.push(search_from, close, code);
                pieces.push(close, close + ticks, Look { code: true, heading: base.heading, ..MARKER });
                i = close + ticks;
                plain = i;
                continue;
            }
            i += ticks;
            continue;
        }
        if ch == '*' || ch == '_' || ch == '~' {
            let run = line[i..to].bytes().take_while(|b| *b == ch as u8).count();
            let width = if ch == '~' { 2 } else { run.min(3) };
            let opens = run >= width
                && line[i + run..to].chars().next().is_some_and(|c| !c.is_whitespace())
                && (ch != '_' || before(i).is_none_or(|c| !c.is_alphanumeric()));
            if opens && (ch != '~' || run == 2) {
                let marker = &line[i..i + width];
                if let Some(close) = find_closing(line, i + width, to, marker, ch) {
                    pieces.push(plain, i, base);
                    let mut inner = base;
                    match (ch, width) {
                        ('~', _) => inner.strike = true,
                        (_, 1) => inner.italic = true,
                        (_, 2) => inner.bold = true,
                        _ => {
                            inner.bold = true;
                            inner.italic = true;
                        }
                    }
                    let marker_look = Look { heading: base.heading, ..MARKER };
                    pieces.push(i, i + width, marker_look);
                    inline(pieces, i + width, close, inner);
                    pieces.push(close, close + width, marker_look);
                    i = close + width;
                    plain = i;
                    continue;
                }
            }
            i += run;
            continue;
        }
        if ch == '[' || (ch == '!' && bytes.get(i + 1) == Some(&b'[')) {
            let open = if ch == '!' { i + 1 } else { i };
            if let Some((text_end, url_end)) = link_at(line, open, to) {
                pieces.push(plain, i, base);
                let marker_look = Look { heading: base.heading, ..MARKER };
                let link = Look { underline: true, tone: Tone::Link, ..base };
                pieces.push(i, open + 1, marker_look);
                pieces.push(open + 1, text_end, link);
                pieces.push(text_end, url_end, marker_look);
                i = url_end;
                plain = i;
                continue;
            }
        }
        if ch == '<' {
            if let Some(close) = line[i..to].find('>') {
                let inner = &line[i + 1..i + close];
                if is_url(inner) && !inner.contains(' ') {
                    pieces.push(plain, i, base);
                    let marker_look = Look { heading: base.heading, ..MARKER };
                    pieces.push(i, i + 1, marker_look);
                    pieces.push(i + 1, i + close, Look { underline: true, tone: Tone::Link, ..base });
                    pieces.push(i + close, i + close + 1, marker_look);
                    i += close + 1;
                    plain = i;
                    continue;
                }
            }
        }
        if (ch == 'h' || ch == 'w') && before(i).is_none_or(|c| !c.is_alphanumeric()) {
            if let Some(end) = bare_url(line, i, to) {
                pieces.push(plain, i, base);
                pieces.push(i, end, Look { underline: true, tone: Tone::Link, ..base });
                i = end;
                plain = i;
                continue;
            }
        }
        i += len;
    }
    pieces.push(plain, to, base);
}

/// Where emphasis that opened with `marker` closes, before `to`.
fn find_closing(line: &str, from: usize, to: usize, marker: &str, ch: char) -> Option<usize> {
    let mut at = from;
    while at < to {
        let offset = line[at..to].find(marker)?;
        let start = at + offset;
        let run = line[start..to].bytes().take_while(|b| *b == ch as u8).count();
        let prev = line[..start].chars().next_back();
        let next = line[start + run..].chars().next();
        let closes = start > from
            && prev.is_some_and(|c| !c.is_whitespace())
            && (ch != '_' || next.is_none_or(|c| !c.is_alphanumeric()));
        if closes {
            // In a longer run such as `***`, the closing marker is its last characters.
            return Some(start + run - marker.len());
        }
        at = start + run.max(1);
    }
    None
}

/// `[text](url)` starting at the `[`: where the text ends (the `]`) and where the link ends.
fn link_at(line: &str, open: usize, to: usize) -> Option<(usize, usize)> {
    let mut depth = 0;
    let mut close = None;
    for (offset, ch) in line[open..to].char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if line.as_bytes().get(close + 1) != Some(&b'(') || close == open + 1 {
        return None;
    }
    let mut depth = 0;
    for (offset, ch) in line[close + 1..to].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((close, close + 1 + offset + 1));
                }
            }
            ' ' if depth == 1 && offset == 1 => return None,
            _ => {}
        }
    }
    None
}

fn is_url(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("http://") || text.starts_with("www.") || text.starts_with("mailto:")
}

/// A web address typed as it is, such as `https://example.com/a`, without what usually follows one
/// in a sentence.
fn bare_url(line: &str, from: usize, to: usize) -> Option<usize> {
    let rest = &line[from..to];
    let prefix = ["https://", "http://", "www."].into_iter().find(|p| rest.starts_with(p))?;
    let mut end = rest.find(|c: char| c.is_whitespace() || c == '<').unwrap_or(rest.len());
    while end > prefix.len() && rest[..end].ends_with(['.', ',', ';', ':', '!', '?', '"', '\'', ')', ']', '*', '_']) {
        // A closing bracket that matches one in the address stays.
        if rest[..end].ends_with(')') && rest[..end].matches('(').count() >= rest[..end].matches(')').count() {
            break;
        }
        end -= 1;
    }
    (end > prefix.len() + 1).then_some(from + end)
}

/// A list item's parts, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListItem {
    /// Where the bullet or number ends, with the space after it.
    pub marker_end: usize,
    /// Where the item's own text starts, after any task box.
    pub content_start: usize,
    /// `Some(done)` for a task.
    pub task: Option<bool>,
    /// The number, for a numbered item.
    pub number: Option<u64>,
    /// `.` or `)` for a numbered item, the bullet otherwise.
    pub delimiter: char,
}

/// Reads `- item`, `* item`, `+ item`, `1. item` and `1) item`, with `[ ]` or `[x]` for a task.
pub fn list_item(line: &str) -> Option<ListItem> {
    let indent = leading_spaces(line);
    let rest = &line[indent..];
    let first = rest.chars().next()?;
    let (after_marker, number, delimiter) = if matches!(first, '-' | '*' | '+') {
        (indent + 1, None, first)
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let delimiter = rest[digits..].chars().next()?;
        if delimiter != '.' && delimiter != ')' {
            return None;
        }
        (indent + digits + 1, rest[..digits].parse().ok(), delimiter)
    };
    // The marker needs a space after it, or to end the line.
    let next = line[after_marker..].chars().next();
    if next.is_some_and(|c| c != ' ' && c != '\t') {
        return None;
    }
    let marker_end = (after_marker + leading_spaces(&line[after_marker..]).min(4)).min(line.len());
    let tail = &line[marker_end..];
    let task = if tail.len() >= 3 && tail.as_bytes()[0] == b'[' && tail.as_bytes()[2] == b']' {
        match tail.as_bytes()[1] {
            b' ' => Some(false),
            b'x' | b'X' => Some(true),
            _ => None,
        }
        .filter(|_| tail[3..].chars().next().is_none_or(|c| c == ' ' || c == '\t'))
    } else {
        None
    };
    let content_start = if task.is_some() { (marker_end + 3 + leading_spaces(&tail[3..]).min(1)).min(line.len()) } else { marker_end };
    Some(ListItem { marker_end, content_start, task, number, delimiter })
}

/// What pressing Enter at the end of a line should do, for lists and quotes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Continue {
    /// An ordinary line break.
    Plain,
    /// A line break and then this, such as `- ` or `2. ` or `- [ ] `.
    With(String),
    /// The item is empty, so it's taken away and the list ends.
    EndList,
}

/// What Enter does after `line`, which is the line's text up to the caret.
pub fn continue_line(line: &str) -> Continue {
    let indent = &line[..leading_spaces(line)];
    if let Some(item) = list_item(line) {
        if line[item.content_start..].trim().is_empty() {
            return Continue::EndList;
        }
        let marker = match item.number {
            Some(number) => format!("{}{}", number + 1, item.delimiter),
            None => item.delimiter.to_string(),
        };
        let task = if item.task.is_some() { "[ ] " } else { "" };
        return Continue::With(format!("{indent}{marker} {task}"));
    }
    let rest = &line[indent.len()..];
    if rest.starts_with('>') {
        let mut end = 0;
        while end < rest.len() && matches!(rest.as_bytes()[end], b'>' | b' ') {
            end += 1;
        }
        if rest[end..].trim().is_empty() {
            return Continue::EndList;
        }
        let quote = rest[..end].trim_end();
        return Continue::With(format!("{indent}{quote} "));
    }
    // Inside a fenced code block, or any indented text, the next line keeps the indent.
    if !indent.is_empty() && !rest.is_empty() {
        return Continue::With(indent.to_string());
    }
    Continue::Plain
}

/// Ticks a task, unticks it, or turns the line into one.
pub fn toggle_task(line: &str) -> String {
    if let Some(item) = list_item(line) {
        return match item.task {
            Some(done) => {
                let at = item.marker_end + 1;
                format!("{}{}{}", &line[..at], if done { ' ' } else { 'x' }, &line[at + 1..])
            }
            None => format!("{}[ ] {}", &line[..item.marker_end], &line[item.marker_end..]),
        };
    }
    let indent = leading_spaces(line);
    format!("{}- [ ] {}", &line[..indent], &line[indent..])
}

/// Makes the line a heading of this level, or plain again if it already is one.
pub fn toggle_heading(line: &str, level: u8) -> String {
    let indent = leading_spaces(line);
    let rest = &line[indent..];
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    let is_heading = (1..=6).contains(&hashes) && rest[hashes..].chars().next().is_none_or(|c| c == ' ');
    let text = if is_heading { rest[hashes..].trim_start() } else { rest };
    if is_heading && hashes == level as usize {
        return format!("{}{}", &line[..indent], text);
    }
    format!("{}{} {}", &line[..indent], "#".repeat(level.clamp(1, 6) as usize), text)
}

/// A line as it reads, without Markdown's marks: `## **Plans**` is "Plans", `- [ ] milk` is
/// "milk", and `[docs](https://…)` is "docs".
pub fn plain_line(line: &str) -> String {
    let styled = style_line(line, &mut None);
    let units: Vec<u16> = line.encode_utf16().collect();
    styled
        .runs
        .iter()
        .filter(|run| !matches!(run.look.tone, Tone::Marker | Tone::Accent))
        .map(|run| String::from_utf16_lossy(&units[run.start as usize..run.end as usize]))
        .collect::<String>()
        .trim()
        .to_string()
}

/// The spaces one level of list nesting adds.
pub const INDENT: &str = "  ";

/// An edit in characters: replace `range` with `text`, then select `select`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: (usize, usize),
    pub text: String,
    pub select: (usize, usize),
}

/// Puts `marker` round `text[start..end]`, or takes it away if it's already there. With nothing
/// selected the caret goes between the two markers.
pub fn toggle_wrap(text: &[char], start: usize, end: usize, marker: &str) -> Edit {
    let m: Vec<char> = marker.chars().collect();
    let n = m.len();
    let selected: String = text[start..end].iter().collect();
    // Typed inside a pair just made: the shortcut again steps out past the closing marker.
    if start == end && end + n <= text.len() && text[end..end + n] == m[..] && !(start >= n && text[start - n..start] == m[..]) {
        return Edit { range: (end, end), text: String::new(), select: (end + n, end + n) };
    }
    // Already wrapped, just outside the selection.
    if start >= n && end + n <= text.len() && text[start - n..start] == m[..] && text[end..end + n] == m[..] {
        return Edit { range: (start - n, end + n), text: selected, select: (start - n, end - n) };
    }
    // Wrapped, inside the selection.
    if end - start >= n * 2 && text[start..start + n] == m[..] && text[end - n..end] == m[..] {
        let inner: String = text[start + n..end - n].iter().collect();
        return Edit { range: (start, end), text: inner, select: (start, end - n * 2) };
    }
    // Spaces at the edges of a selection stay outside the markers, as Markdown needs.
    let lead = text[start..end].iter().take_while(|c| c.is_whitespace()).count();
    let trail = if lead == end - start { 0 } else { text[start..end].iter().rev().take_while(|c| c.is_whitespace()).count() };
    let core: String = text[start + lead..end - trail].iter().collect();
    let wrapped = format!("{}{marker}{core}{marker}{}", &selected[..lead_bytes(&selected, lead)], &selected[selected.len() - trail_bytes(&selected, trail)..]);
    let inner_start = start + lead + n;
    Edit { range: (start, end), text: wrapped, select: (inner_start, inner_start + (end - start - lead - trail)) }
}

fn lead_bytes(text: &str, chars: usize) -> usize {
    text.chars().take(chars).map(char::len_utf8).sum()
}

fn trail_bytes(text: &str, chars: usize) -> usize {
    text.chars().rev().take(chars).map(char::len_utf8).sum()
}

/// Makes a link of the selection: `[text](|)` for text, or `[|](address)` for a web address.
pub fn make_link(text: &[char], start: usize, end: usize) -> Edit {
    let selected: String = text[start..end].iter().collect();
    let trimmed = selected.trim();
    if is_url(trimmed) {
        let replacement = format!("[]({trimmed})");
        return Edit { range: (start, end), text: replacement, select: (start + 1, start + 1) };
    }
    let count = selected.chars().count();
    let caret = start + 1 + count + 2;
    Edit { range: (start, end), text: format!("[{selected}]()"), select: (caret, caret) }
}

/// The web address at `index` in this line, if there's a link there.
pub fn link_at_position(line: &str, index: usize) -> Option<String> {
    let index = index.min(line.len());
    // `[text](url)`
    let mut search = 0;
    while let Some(offset) = line[search..].find('[') {
        let open = search + offset;
        if let Some((text_end, url_end)) = link_at(line, open, line.len()) {
            if (open..url_end).contains(&index) {
                return Some(line[text_end + 2..url_end - 1].trim().to_string());
            }
            search = url_end;
        } else {
            search = open + 1;
        }
    }
    // A bare address.
    let before = line[..index].char_indices().rfind(|(_, c)| c.is_whitespace() || matches!(c, '<' | '('));
    let start = before.map_or(0, |(at, c)| at + c.len_utf8());
    let end = bare_url(line, start, line.len())?;
    (index <= end).then(|| line[start..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_with(line: &str, look: impl Fn(&Look) -> bool) -> String {
        let styled = &highlight(line)[0];
        let units: Vec<u16> = line.encode_utf16().collect();
        styled
            .runs
            .iter()
            .filter(|r| look(&r.look))
            .map(|r| String::from_utf16_lossy(&units[r.start as usize..r.end as usize]))
            .collect()
    }

    fn covers(line: &str) {
        let styled = &highlight(line)[0];
        let mut at = 0;
        for run in &styled.runs {
            assert_eq!(run.start, at, "gap in {line:?}");
            assert!(run.end > run.start);
            at = run.end;
        }
        assert_eq!(at as usize, line.encode_utf16().count(), "{line:?} not covered");
    }

    #[test]
    fn runs_cover_every_line_without_gaps() {
        for line in [
            "",
            "plain",
            "# Heading",
            "**bold** and *it* and `code`",
            "- [x] done **really**",
            "> quoted *text*",
            "| a | b |",
            "emoji 🎉 then **bold 🎉**",
            "[link](https://example.com) after",
            "unclosed **bold",
            "***",
            "1. first",
            "see https://example.com/a_b.",
        ] {
            covers(line);
        }
    }

    #[test]
    fn headings_are_bold_and_sized() {
        let line = &highlight("## Plans for *today*")[0];
        assert_eq!(line.heading, 2);
        assert_eq!(text_with("## Plans for *today*", |l| l.tone == Tone::Marker), "## **");
        assert_eq!(text_with("## Plans for *today*", |l| l.italic), "today");
        assert!(line.runs.iter().all(|r| r.look.heading == 2));
        assert_eq!(highlight("#hashtag")[0].heading, 0);
    }

    #[test]
    fn emphasis_code_and_strike() {
        let line = "a **bold** b *it* c ***both*** d ~~gone~~ e `x*y*`";
        assert_eq!(text_with(line, |l| l.bold && !l.italic && l.tone == Tone::Text), "bold");
        assert_eq!(text_with(line, |l| l.italic && !l.bold), "it");
        assert_eq!(text_with(line, |l| l.italic && l.bold && l.tone == Tone::Text), "both");
        assert_eq!(text_with(line, |l| l.strike), "gone");
        assert_eq!(text_with(line, |l| l.code && l.tone == Tone::Text), "x*y*");
    }

    #[test]
    fn underscores_inside_words_stay_text() {
        assert_eq!(text_with("snake_case_name and _it_", |l| l.italic), "it");
        assert_eq!(text_with("2 * 3 * 4", |l| l.italic), "");
    }

    #[test]
    fn links_and_addresses() {
        assert_eq!(text_with("see [the docs](https://a.b/c) now", |l| l.tone == Tone::Link), "the docs");
        assert_eq!(text_with("see [the docs](https://a.b/c) now", |l| l.tone == Tone::Marker), "[](https://a.b/c)");
        assert_eq!(text_with("go to https://example.com/x.", |l| l.tone == Tone::Link), "https://example.com/x");
        assert_eq!(text_with("(https://en.wikipedia.org/wiki/A_(b))", |l| l.tone == Tone::Link), "https://en.wikipedia.org/wiki/A_(b)");
        assert_eq!(link_at_position("see [docs](https://a.b) ok", 6).as_deref(), Some("https://a.b"));
        assert_eq!(link_at_position("go https://x.io/y now", 8).as_deref(), Some("https://x.io/y"));
        assert_eq!(link_at_position("nothing here", 3), None);
        // Spaces that take more than one byte: a no-break space and a full-width one.
        for space in ['\u{A0}', '\u{3000}'] {
            let line = format!("see{space}https://a.b now");
            assert_eq!(link_at_position(&line, line.len() - 6).as_deref(), Some("https://a.b"));
            assert_eq!(link_at_position(&format!("a{space}b"), 1 + space.len_utf8()), None);
        }
    }

    #[test]
    fn code_fences_carry_across_lines() {
        let lines = highlight("before\n```rust\nlet x = **not bold**;\n```\nafter **bold**");
        assert!(lines[2].runs.iter().all(|r| r.look.code && !r.look.bold));
        assert!(lines[3].runs.iter().all(|r| r.look.code));
        assert!(lines[4].runs.iter().any(|r| r.look.bold));
        assert!(!lines[0].runs.iter().any(|r| r.look.code));
    }

    #[test]
    fn tasks_and_lists() {
        assert_eq!(text_with("- [x] buy milk", |l| l.strike), "buy milk");
        assert_eq!(text_with("- [ ] buy milk", |l| l.tone == Tone::Accent), "- [ ] ");
        assert_eq!(text_with("12. twelve", |l| l.tone == Tone::Accent), "12. ");
        assert_eq!(text_with("-not a list", |l| l.tone == Tone::Accent), "");
        let item = list_item("  - [x] done").unwrap();
        assert_eq!(item.task, Some(true));
        assert_eq!(&"  - [x] done"[item.content_start..], "done");
    }

    #[test]
    fn enter_continues_lists() {
        assert_eq!(continue_line("- milk"), Continue::With("- ".into()));
        assert_eq!(continue_line("  * eggs"), Continue::With("  * ".into()));
        assert_eq!(continue_line("3. three"), Continue::With("4. ".into()));
        assert_eq!(continue_line("9) nine"), Continue::With("10) ".into()));
        assert_eq!(continue_line("- [x] done"), Continue::With("- [ ] ".into()));
        assert_eq!(continue_line("- "), Continue::EndList);
        assert_eq!(continue_line("- [ ] "), Continue::EndList);
        assert_eq!(continue_line("> said"), Continue::With("> ".into()));
        assert_eq!(continue_line(">> said"), Continue::With(">> ".into()));
        assert_eq!(continue_line("    code"), Continue::With("    ".into()));
        assert_eq!(continue_line("plain"), Continue::Plain);
    }

    #[test]
    fn tasks_toggle() {
        assert_eq!(toggle_task("- [ ] a"), "- [x] a");
        assert_eq!(toggle_task("- [x] a"), "- [ ] a");
        assert_eq!(toggle_task("- a"), "- [ ] a");
        assert_eq!(toggle_task("  a"), "  - [ ] a");
        assert_eq!(toggle_task("1. a"), "1. [ ] a");
    }

    #[test]
    fn plain_lines_lose_their_marks() {
        assert_eq!(plain_line("## **Plans** for `today`"), "Plans for today");
        assert_eq!(plain_line("- [ ] buy milk"), "buy milk");
        assert_eq!(plain_line("> quoted"), "quoted");
        assert_eq!(plain_line("see [docs](https://a.b)"), "see docs");
        assert_eq!(plain_line("---"), "");
        assert_eq!(plain_line("2 * 3 = 6"), "2 * 3 = 6");
    }

    #[test]
    fn headings_toggle() {
        assert_eq!(toggle_heading("Title", 1), "# Title");
        assert_eq!(toggle_heading("# Title", 1), "Title");
        assert_eq!(toggle_heading("# Title", 2), "## Title");
    }

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn wrapping_and_unwrapping() {
        let text = chars("make this bold");
        let edit = toggle_wrap(&text, 5, 9, "**");
        assert_eq!(edit, Edit { range: (5, 9), text: "**this**".into(), select: (7, 11) });
        let text = chars("make **this** bold");
        assert_eq!(toggle_wrap(&text, 7, 11, "**"), Edit { range: (5, 13), text: "this".into(), select: (5, 9) });
        assert_eq!(toggle_wrap(&text, 5, 13, "**"), Edit { range: (5, 13), text: "this".into(), select: (5, 9) });
        let text = chars("ab");
        assert_eq!(toggle_wrap(&text, 1, 1, "*"), Edit { range: (1, 1), text: "**".into(), select: (2, 2) });
        let text = chars("a word b");
        assert_eq!(toggle_wrap(&text, 1, 7, "*").text, " *word* ");
        let text = chars("**bold**");
        assert_eq!(toggle_wrap(&text, 6, 6, "**"), Edit { range: (6, 6), text: String::new(), select: (8, 8) });
        // Right between a fresh pair, it takes the pair away again.
        let text = chars("****");
        assert_eq!(toggle_wrap(&text, 2, 2, "**"), Edit { range: (0, 4), text: String::new(), select: (0, 0) });
    }

    #[test]
    fn links_are_made_from_text_or_addresses() {
        let text = chars("see docs");
        assert_eq!(make_link(&text, 4, 8), Edit { range: (4, 8), text: "[docs]()".into(), select: (11, 11) });
        let text = chars("https://a.b");
        assert_eq!(make_link(&text, 0, 11), Edit { range: (0, 11), text: "[](https://a.b)".into(), select: (1, 1) });
    }
}
