//! Notes as they look while being written. Markdown is read into lines of plain text with real
//! formatting, and written back again, so a note keeps being saved as Markdown while nobody has to
//! look at the marks. Typing a mark, such as the second `*` of `*word*`, turns into formatting.
//!
//! Positions here are in characters, within one line.

/// The bullet a `- ` list item shows.
pub const BULLET: char = '•';
/// A task still to do, and one done.
pub const TASK: char = '☐';
pub const DONE: char = '☑';
/// The spaces one level of list nesting adds.
pub const INDENT: &str = "  ";

/// Formatting within a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
}

/// One kind of formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flag {
    Bold,
    Italic,
    Strike,
    Code,
}

impl Flag {
    const ALL: [Flag; 4] = [Flag::Bold, Flag::Italic, Flag::Strike, Flag::Code];
}

impl Style {
    pub fn has(self, flag: Flag) -> bool {
        match flag {
            Flag::Bold => self.bold,
            Flag::Italic => self.italic,
            Flag::Strike => self.strike,
            Flag::Code => self.code,
        }
    }

    pub fn with(mut self, flag: Flag, on: bool) -> Style {
        match flag {
            Flag::Bold => self.bold = on,
            Flag::Italic => self.italic = on,
            Flag::Strike => self.strike = on,
            Flag::Code => self.code = on,
        }
        self
    }

    pub fn is_plain(self) -> bool {
        self == Style::default()
    }
}

/// What a whole line is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Block {
    #[default]
    Text,
    /// Levels 1 to 6.
    Heading(u8),
    Quote,
    /// A line of a code block.
    Code,
}

/// Formatting over characters `start..end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

/// A line as it shows: its text, without marks, and how it's formatted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichLine {
    pub block: Block,
    pub text: String,
    /// Only stretches that aren't plain, in order and not overlapping.
    pub spans: Vec<Span>,
}

impl RichLine {
    pub fn plain(block: Block, text: &str) -> RichLine {
        RichLine { block, text: text.to_string(), spans: Vec::new() }
    }

    pub fn from_styles(block: Block, chars: &[char], styles: &[Style]) -> RichLine {
        RichLine { block, text: chars.iter().collect(), spans: spans_of(styles) }
    }

    /// The style of every character.
    pub fn styles(&self) -> Vec<Style> {
        let mut styles = vec![Style::default(); self.text.chars().count()];
        for span in &self.spans {
            for style in styles.iter_mut().take(span.end).skip(span.start) {
                *style = span.style;
            }
        }
        styles
    }

    /// Replaces characters `from..to` with `with`, which takes the style of the character before.
    pub fn replace(&mut self, from: usize, to: usize, with: &str) {
        let mut chars: Vec<char> = self.text.chars().collect();
        let mut styles = self.styles();
        let to = to.min(chars.len());
        let from = from.min(to);
        let style = if from > 0 { styles[from - 1] } else { Style::default() };
        let added: Vec<char> = with.chars().collect();
        styles.splice(from..to, std::iter::repeat_n(style, added.len()));
        chars.splice(from..to, added);
        *self = RichLine::from_styles(self.block, &chars, &styles);
    }
}

fn spans_of(styles: &[Style]) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for (index, style) in styles.iter().enumerate() {
        if style.is_plain() {
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.end == index && last.style == *style => last.end = index + 1,
            _ => spans.push(Span { start: index, end: index + 1, style: *style }),
        }
    }
    spans
}

// --- Lists --------------------------------------------------------------------------------

/// A list item's start: its indent, and where its own text begins, in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub indent: usize,
    pub content: usize,
    pub kind: ItemKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Bullet,
    Task { done: bool },
    /// `1.` or `1)`.
    Number { number: u64, delimiter: char },
}

/// Reads `• item`, `☐ item`, `☑ item` and `1. item`, as they show.
pub fn item(line: &str) -> Option<Item> {
    let chars: Vec<char> = line.chars().collect();
    let indent = chars.iter().take_while(|c| **c == ' ').count();
    let rest = &chars[indent..];
    let spaced = |at: usize| rest.get(at).is_none_or(|c| *c == ' ');
    let kind = match rest.first()? {
        &BULLET => ItemKind::Bullet,
        &TASK => ItemKind::Task { done: false },
        &DONE => ItemKind::Task { done: true },
        _ => {
            let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
            let delimiter = *rest.get(digits)?;
            if digits == 0 || digits > 9 || !(delimiter == '.' || delimiter == ')') || !spaced(digits + 1) {
                return None;
            }
            let number = rest[..digits].iter().collect::<String>().parse().ok()?;
            let content = (indent + digits + 2).min(chars.len());
            return Some(Item { indent, content, kind: ItemKind::Number { number, delimiter } });
        }
    };
    spaced(1).then(|| Item { indent, content: (indent + 2).min(chars.len()), kind })
}

/// What Enter does at the end of `before`, the line up to the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Continue {
    Plain,
    /// A line break, then this.
    With(String),
    /// The item is empty, so the list ends here.
    EndList,
}

pub fn continue_line(before: &str) -> Continue {
    if let Some(item) = item(before) {
        if before.chars().skip(item.content).all(char::is_whitespace) {
            return Continue::EndList;
        }
        let indent = " ".repeat(item.indent);
        return Continue::With(match item.kind {
            ItemKind::Bullet => format!("{indent}{BULLET} "),
            ItemKind::Task { .. } => format!("{indent}{TASK} "),
            ItemKind::Number { number, delimiter } => format!("{indent}{}{delimiter} ", number + 1),
        });
    }
    let indent = before.chars().take_while(|c| *c == ' ').count();
    if indent > 0 && before.chars().count() > indent {
        return Continue::With(" ".repeat(indent));
    }
    Continue::Plain
}

/// Ticks a task, unticks it, or makes the line one. In characters: replace `0..remove` with `insert`.
pub fn toggle_task(line: &str) -> (usize, usize, String) {
    match item(line) {
        Some(Item { indent, kind: ItemKind::Task { done }, .. }) => (indent, indent + 1, (if done { TASK } else { DONE }).to_string()),
        Some(Item { indent, content, .. }) => (indent, content, format!("{TASK} ")),
        None => {
            let indent = line.chars().take_while(|c| *c == ' ').count();
            (indent, indent, format!("{TASK} "))
        }
    }
}

// --- Typing turns into formatting -----------------------------------------------------------

/// A change to a line's start, made by typing a space after `#`, `>`, `-` or `[ ]`: the first
/// `remove` characters become `insert`, and the line becomes `block`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineStart {
    pub remove: usize,
    pub insert: String,
    pub block: Block,
}

/// After typing a space: `before` is the line up to the caret, with the space.
pub fn typed_space(before: &str, block: Block) -> Option<LineStart> {
    if block != Block::Text {
        return None;
    }
    let count = before.chars().count();
    let hashes = before.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && hashes + 1 == count {
        return Some(LineStart { remove: count, insert: String::new(), block: Block::Heading(hashes as u8) });
    }
    if before == "> " {
        return Some(LineStart { remove: count, insert: String::new(), block: Block::Quote });
    }
    let indent = before.chars().take_while(|c| *c == ' ').count();
    let rest: String = before.chars().skip(indent).collect();
    let spaces = " ".repeat(indent);
    let bullet = format!("{BULLET} ");
    let marker = match rest.as_str() {
        "- " | "* " | "+ " => BULLET,
        _ => {
            let task = rest.strip_prefix("- ").or_else(|| rest.strip_prefix(&bullet)).unwrap_or(&rest);
            match task {
                "[] " | "[ ] " => TASK,
                "[x] " | "[X] " => DONE,
                _ => return None,
            }
        }
    };
    Some(LineStart { remove: count, insert: format!("{spaces}{marker} "), block: Block::Text })
}

/// Formatting made by typing its closing mark: `open` and `close` are the marks' positions and
/// lengths, and what was between them gets `flag`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Typed {
    pub open: (usize, usize),
    pub close: (usize, usize),
    pub flag: Flag,
}

/// After typing the character before `caret`. `code` says which characters are already code, which
/// marks never reach into.
pub fn typed_mark(chars: &[char], code: &[bool], caret: usize) -> Option<Typed> {
    if caret == 0 || caret > chars.len() {
        return None;
    }
    let at = |i: usize| chars.get(i).copied();
    let is_code = |i: usize| code.get(i).copied().unwrap_or(false);
    let space = |i: usize| at(i).is_none_or(char::is_whitespace);
    let mark = chars[caret - 1];
    if is_code(caret - 1) {
        return None;
    }
    match mark {
        '`' => {
            if caret >= 2 && at(caret - 2) == Some('`') {
                return None;
            }
            let open = (0..caret - 1).rev().take_while(|i| !is_code(*i)).find(|i| chars[*i] == '`')?;
            let inner = &chars[open + 1..caret - 1];
            if inner.is_empty() || inner.iter().all(|c| c.is_whitespace()) || (open > 0 && chars[open - 1] == '`') {
                return None;
            }
            Some(Typed { open: (open, 1), close: (caret - 1, 1), flag: Flag::Code })
        }
        '*' | '_' | '~' => {
            let double = caret >= 2 && at(caret - 2) == Some(mark);
            if double && caret >= 3 && at(caret - 3) == Some(mark) {
                return None;
            }
            if mark == '~' && !double {
                return None;
            }
            let width = if double { 2 } else { 1 };
            let close = caret - width;
            // The text inside can't start or end with a space.
            if close == 0 || space(close - 1) {
                return None;
            }
            let flag = match (mark, double) {
                ('~', _) => Flag::Strike,
                (_, true) => Flag::Bold,
                _ => Flag::Italic,
            };
            let mut open = close;
            while open >= width {
                open -= 1;
                let start = open + 1 - width;
                if is_code(open) {
                    return None;
                }
                let run = (start..=open).all(|i| chars[i] == mark);
                if !run || at(start.wrapping_sub(1)).is_some_and(|c| c == mark) && start > 0 || at(open + 1) == Some(mark) {
                    continue;
                }
                let inner_start = open + 1;
                if inner_start >= close || space(inner_start) {
                    continue;
                }
                // `2*3*4` and `snake_case` are not emphasis: the opening mark starts a word.
                let before_open = if start == 0 { None } else { at(start - 1) };
                if before_open.is_some_and(char::is_alphanumeric) {
                    continue;
                }
                return Some(Typed { open: (start, width), close: (close, width), flag });
            }
            None
        }
        _ => None,
    }
}

// --- Reading Markdown -----------------------------------------------------------------------

/// Reads a note's Markdown into lines as they show.
pub fn from_markdown(markdown: &str) -> Vec<RichLine> {
    let mut lines = Vec::new();
    // The open fence, and how many lines its block has so far.
    let mut fence: Option<(char, usize, usize)> = None;
    for raw in markdown.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = raw.trim_start();
        if let Some((mark, width, count)) = fence {
            let closing = trimmed.trim_end();
            if closing.chars().count() >= width && closing.chars().all(|c| c == mark) {
                if count == 0 {
                    lines.push(RichLine::plain(Block::Code, ""));
                }
                fence = None;
            } else {
                lines.push(RichLine::plain(Block::Code, raw));
                fence = Some((mark, width, count + 1));
            }
            continue;
        }
        if let Some(mark) = ['`', '~'].into_iter().find(|m| trimmed.starts_with(&m.to_string().repeat(3))) {
            let width = trimmed.chars().take_while(|c| *c == mark).count();
            // An info string can't have a backtick in it, or it's inline code.
            if mark == '~' || !trimmed[width..].contains('`') {
                fence = Some((mark, width, 0));
                continue;
            }
        }
        let hashes = raw.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && raw[hashes..].chars().next().is_none_or(|c| c == ' ') {
            let content = raw[hashes..].trim();
            lines.push(inline_line(Block::Heading(hashes as u8), "", content));
            continue;
        }
        if let Some(rest) = raw.strip_prefix('>') {
            lines.push(inline_line(Block::Quote, "", rest.strip_prefix(' ').unwrap_or(rest)));
            continue;
        }
        let (prefix, content) = list_prefix(raw);
        lines.push(inline_line(Block::Text, &prefix, content));
    }
    if let Some((_, _, 0)) = fence {
        lines.push(RichLine::plain(Block::Code, ""));
    }
    lines
}

/// A Markdown list item's start as it shows, and the rest of the line.
fn list_prefix(raw: &str) -> (String, &str) {
    let indent = raw.chars().take_while(|c| *c == ' ').count();
    let rest = &raw[indent..];
    let spaces = &raw[..indent];
    for bullet in ["- ", "* ", "+ "] {
        if let Some(after) = rest.strip_prefix(bullet) {
            for (task, mark) in [("[ ] ", TASK), ("[x] ", DONE), ("[X] ", DONE)] {
                if let Some(content) = after.strip_prefix(task) {
                    return (format!("{spaces}{mark} "), content);
                }
            }
            if let Some(task) = ["[ ]", "[x]", "[X]"].into_iter().find(|t| after == *t) {
                return (format!("{spaces}{} ", if task == "[ ]" { TASK } else { DONE }), "");
            }
            return (format!("{spaces}{BULLET} "), after);
        }
    }
    if ["-", "*", "+"].contains(&rest) {
        return (format!("{spaces}{BULLET} "), "");
    }
    (String::new(), raw)
}

fn inline_line(block: Block, prefix: &str, content: &str) -> RichLine {
    let source: Vec<char> = content.chars().collect();
    let mut chars: Vec<char> = prefix.chars().collect();
    let mut styles = vec![Style::default(); chars.len()];
    parse_inline(&source, Style::default(), &mut chars, &mut styles);
    RichLine::from_styles(block, &chars, &styles)
}

/// Where a web address starting at `i` ends. It has to start a word.
fn url_end(s: &[char], i: usize) -> Option<usize> {
    if i > 0 && s[i - 1].is_alphanumeric() {
        return None;
    }
    let rest: String = s[i..s.len().min(i + 8)].iter().collect();
    let prefix = ["https://", "http://", "www."].into_iter().find(|p| rest.starts_with(p))?;
    let mut end = s[i..].iter().position(|c| c.is_whitespace() || *c == '<').map_or(s.len(), |p| i + p);
    while end > i + prefix.len() && matches!(s[end - 1], '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | ')' | ']' | '*' | '_' | '~' | '`') {
        if s[end - 1] == ')' {
            let opened = s[i..end].iter().filter(|c| **c == '(').count();
            let closed = s[i..end].iter().filter(|c| **c == ')').count();
            if opened >= closed {
                break;
            }
        }
        end -= 1;
    }
    (end > i + prefix.len() + 1).then_some(end)
}

/// Web addresses in a line as it shows, as character ranges.
pub fn links(line: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match url_end(&chars, i) {
            Some(end) => {
                found.push((i, end));
                i = end;
            }
            None => i += 1,
        }
    }
    found
}

/// A run of backticks at `i`: its length, and where a matching run closes it.
fn code_span(s: &[char], i: usize) -> (usize, Option<usize>) {
    let ticks = s[i..].iter().take_while(|c| **c == '`').count();
    let mut at = i + ticks;
    while at < s.len() {
        if s[at] == '`' {
            let run = s[at..].iter().take_while(|c| **c == '`').count();
            if run == ticks {
                return (ticks, Some(at));
            }
            at += run;
        } else {
            at += 1;
        }
    }
    (ticks, None)
}

/// Whether a run of `mark` at `i`, `width` long, can open emphasis.
fn can_open(s: &[char], i: usize, width: usize, mark: char) -> bool {
    let next_ok = s.get(i + width).is_some_and(|c| !c.is_whitespace());
    let before_ok = mark != '_' || i == 0 || !s[i - 1].is_alphanumeric();
    next_ok && before_ok
}

/// Where emphasis opened with `width` of `mark` closes, searching from `from`. A run of marks that
/// closes uses its last ones, so `***both***` closes bold round italic.
fn find_close(s: &[char], from: usize, mark: char, width: usize) -> Option<usize> {
    let mut j = from;
    while j < s.len() {
        let c = s[j];
        if c == '\\' && j + 1 < s.len() && s[j + 1].is_ascii_punctuation() {
            j += 2;
            continue;
        }
        if c == '`' {
            let (ticks, close) = code_span(s, j);
            j = close.map_or(j + ticks, |close| close + ticks);
            continue;
        }
        if let Some(end) = url_end(s, j) {
            j = end;
            continue;
        }
        if c == mark {
            let run = s[j..].iter().take_while(|c| **c == mark).count();
            // A pair inside single emphasis is bold, and a single one inside bold is italic.
            let fits = run == width || run >= 3 || (mark == '~' && run >= 2);
            let after_ok = mark != '_' || s.get(j + run).is_none_or(|c| !c.is_alphanumeric());
            if fits && j > from && !s[j - 1].is_whitespace() && after_ok {
                return Some(j + run - width);
            }
            j += run;
            continue;
        }
        j += 1;
    }
    None
}

fn parse_inline(s: &[char], base: Style, out: &mut Vec<char>, styles: &mut Vec<Style>) {
    let push = |c: char, style: Style, out: &mut Vec<char>, styles: &mut Vec<Style>| {
        out.push(c);
        styles.push(style);
    };
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c == '\\' && i + 1 < s.len() && s[i + 1].is_ascii_punctuation() {
            push(s[i + 1], base, out, styles);
            i += 2;
            continue;
        }
        if let Some(end) = url_end(s, i) {
            for &c in &s[i..end] {
                push(c, base, out, styles);
            }
            i = end;
            continue;
        }
        if c == '`' {
            let (ticks, close) = code_span(s, i);
            match close {
                Some(close) => {
                    let mut inner = &s[i + ticks..close];
                    // One space each side lets code start or end with a backtick.
                    if inner.len() >= 2 && inner[0] == ' ' && inner[inner.len() - 1] == ' ' && inner.iter().any(|c| *c != ' ') {
                        inner = &inner[1..inner.len() - 1];
                    }
                    for &c in inner {
                        push(c, base.with(Flag::Code, true), out, styles);
                    }
                    i = close + ticks;
                }
                None => {
                    for _ in 0..ticks {
                        push('`', base, out, styles);
                    }
                    i += ticks;
                }
            }
            continue;
        }
        if c == '*' || c == '_' || (c == '~' && s.get(i + 1) == Some(&'~')) {
            let run = s[i..].iter().take_while(|x| **x == c).count();
            let tries: &[(usize, Flag)] = if c == '~' { &[(2, Flag::Strike)] } else { &[(2, Flag::Bold), (1, Flag::Italic)] };
            let mut done = false;
            for &(width, flag) in tries {
                if run >= width && can_open(s, i, width, c) {
                    if let Some(close) = find_close(s, i + width, c, width) {
                        parse_inline(&s[i + width..close], base.with(flag, true), out, styles);
                        i = close + width;
                        done = true;
                        break;
                    }
                }
            }
            if !done {
                push(c, base, out, styles);
                i += 1;
            }
            continue;
        }
        push(c, base, out, styles);
        i += 1;
    }
}

// --- Writing Markdown -----------------------------------------------------------------------

/// Writes lines back as Markdown, which [`from_markdown`] reads into the same lines.
pub fn to_markdown(lines: &[RichLine]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = &lines[index];
        match line.block {
            Block::Code => {
                let end = lines[index..].iter().position(|l| l.block != Block::Code).map_or(lines.len(), |p| index + p);
                let block = &lines[index..end];
                let longest = block.iter().map(|l| longest_run(&l.text, '`')).max().unwrap_or(0);
                let fence = "`".repeat(longest.max(2) + 1);
                out.push(fence.clone());
                out.extend(block.iter().map(|l| l.text.clone()));
                out.push(fence);
                index = end;
                continue;
            }
            Block::Heading(level) => {
                let content = inline_markdown(line, 0, |style| Style { bold: false, ..style });
                out.push(format!("{} {content}", "#".repeat(level.clamp(1, 6) as usize)).trim_end().to_string());
            }
            Block::Quote => {
                let content = inline_markdown(line, 0, |style| style);
                out.push(if content.is_empty() { ">".to_string() } else { format!("> {content}") });
            }
            Block::Text => out.push(text_markdown(line)),
        }
        index += 1;
    }
    out.join("\n")
}

fn longest_run(text: &str, mark: char) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == mark { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

fn text_markdown(line: &RichLine) -> String {
    let chars: Vec<char> = line.text.chars().collect();
    if let Some(item) = item(&line.text) {
        let indent = " ".repeat(item.indent);
        let marker = match item.kind {
            ItemKind::Bullet => "- ".to_string(),
            ItemKind::Task { done } => format!("- [{}] ", if done { 'x' } else { ' ' }),
            ItemKind::Number { .. } => chars[item.indent..item.content].iter().collect(),
        };
        // A done task is struck through by being done, not by its text.
        let task = matches!(item.kind, ItemKind::Task { .. });
        let content = inline_markdown(line, item.content, |style| if task { Style { strike: false, ..style } } else { style });
        return format!("{indent}{marker}{content}");
    }
    let content = inline_markdown(line, 0, |style| style);
    // A line that would read as a list, heading or quote keeps its first mark as text.
    let indent = content.chars().take_while(|c| *c == ' ').count();
    let rest: String = content.chars().skip(indent).collect();
    let hashes = rest.chars().take_while(|c| *c == '#').count();
    let block_like = ((1..=6).contains(&hashes) && rest.chars().nth(hashes).is_none_or(|c| c == ' '))
        || rest.starts_with('>')
        || ["- ", "+ "].iter().any(|p| rest.starts_with(p))
        || rest == "-"
        || rest == "+";
    if block_like {
        let spaces: String = content.chars().take(indent).collect();
        return format!("{spaces}\\{rest}");
    }
    content
}

/// The line's text from `from`, with marks for its formatting. `adjust` drops formatting the line
/// shows anyway, such as a heading's bold.
fn inline_markdown(line: &RichLine, from: usize, adjust: impl Fn(Style) -> Style) -> String {
    let chars: Vec<char> = line.text.chars().skip(from).collect();
    let all = line.styles();
    let mut styles: Vec<Style> = all.iter().skip(from).map(|s| adjust(*s)).collect();
    // Markdown can't start or end emphasis with a space, so spaces at a span's edges are left out.
    for flag in Flag::ALL {
        let mut i = 0;
        while i < chars.len() {
            if !styles[i].has(flag) {
                i += 1;
                continue;
            }
            let end = (i..chars.len()).find(|j| !styles[*j].has(flag)).unwrap_or(chars.len());
            let mut a = i;
            while a < end && chars[a].is_whitespace() {
                styles[a] = styles[a].with(flag, false);
                a += 1;
            }
            let mut b = end;
            while b > a && chars[b - 1].is_whitespace() {
                styles[b - 1] = styles[b - 1].with(flag, false);
                b -= 1;
            }
            i = end;
        }
    }
    let urls: Vec<(usize, usize)> = links(&chars.iter().collect::<String>());
    let in_url = |i: usize| urls.iter().any(|(a, b)| (*a..*b).contains(&i));

    // Opens and closes, as tokens between characters.
    enum Token {
        Char(usize),
        Open(Flag),
        Close(Flag),
    }
    let mut tokens = Vec::new();
    let mut stack: Vec<Flag> = Vec::new();
    for i in 0..=chars.len() {
        let want = if i < chars.len() { styles[i] } else { Style::default() };
        // Close down to what continues.
        let mut keep = stack.iter().take_while(|f| want.has(**f)).count();
        // Code can't hold other formatting, so it closes whenever anything else changes.
        let others_change = Flag::ALL.iter().any(|f| *f != Flag::Code && want.has(*f) != stack.contains(f));
        if others_change {
            if let Some(code) = stack.iter().position(|f| *f == Flag::Code) {
                keep = keep.min(code);
            }
        }
        while stack.len() > keep {
            let flag = stack.pop().unwrap_or(Flag::Bold);
            tokens.push(Token::Close(flag));
        }
        if i == chars.len() {
            break;
        }
        // Open what starts here, the longest-lasting outermost, and code innermost.
        let mut opening: Vec<(usize, Flag)> = Flag::ALL
            .iter()
            .filter(|f| want.has(**f) && !stack.contains(f))
            .map(|f| {
                let length = (i..chars.len()).take_while(|j| styles[*j].has(*f)).count();
                (if *f == Flag::Code { 0 } else { length }, *f)
            })
            .collect();
        opening.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, flag) in opening {
            tokens.push(Token::Open(flag));
            stack.push(flag);
        }
        tokens.push(Token::Char(i));
    }

    // Italic is `*`, or `_` where a `*` would run into bold's `**`.
    let star_next_to = |k: usize| -> bool {
        let near = |t: Option<&Token>| matches!(t, Some(Token::Open(Flag::Bold) | Token::Close(Flag::Bold)));
        near(k.checked_sub(1).and_then(|p| tokens.get(p))) || near(tokens.get(k + 1))
    };
    let mut open_at: Vec<usize> = Vec::new();
    let mut marks = vec![""; tokens.len()];
    for (k, token) in tokens.iter().enumerate() {
        match token {
            Token::Open(Flag::Italic) => open_at.push(k),
            Token::Close(Flag::Italic) => {
                if let Some(start) = open_at.pop() {
                    let char_before = (0..start).rev().find_map(|p| if let Token::Char(c) = tokens[p] { Some(c) } else { None });
                    let char_after = (k + 1..tokens.len()).find_map(|p| if let Token::Char(c) = tokens[p] { Some(c) } else { None });
                    let word_edge = char_before.is_none_or(|c| !chars[c].is_alphanumeric() || (start > 0 && !matches!(tokens[start - 1], Token::Char(_))))
                        && char_after.is_none_or(|c| !chars[c].is_alphanumeric() || !matches!(tokens[k + 1], Token::Char(_)));
                    let mark = if (star_next_to(start) || star_next_to(k)) && word_edge { "_" } else { "*" };
                    marks[start] = mark;
                    marks[k] = mark;
                }
            }
            _ => {}
        }
    }

    // Code's backticks: one more than the longest run inside.
    let mut out = String::new();
    let mut k = 0;
    while k < tokens.len() {
        match &tokens[k] {
            Token::Open(Flag::Code) => {
                let close = (k + 1..tokens.len()).find(|p| matches!(tokens[*p], Token::Close(Flag::Code))).unwrap_or(tokens.len());
                let inner: String = tokens[k + 1..close].iter().filter_map(|t| if let Token::Char(c) = t { Some(chars[*c]) } else { None }).collect();
                let ticks = "`".repeat(longest_run(&inner, '`') + 1);
                let pad = if inner.starts_with('`') || inner.ends_with('`') || (inner.starts_with(' ') && inner.ends_with(' ') && inner.trim() != "") { " " } else { "" };
                out.push_str(&format!("{ticks}{pad}{inner}{pad}{ticks}"));
                k = close + 1;
                continue;
            }
            Token::Open(flag) | Token::Close(flag) => out.push_str(match flag {
                Flag::Bold => "**",
                Flag::Italic => marks[k],
                Flag::Strike => "~~",
                Flag::Code => "`",
            }),
            Token::Char(i) => {
                let i = *i;
                let c = chars[i];
                let boundary_after = !matches!(tokens.get(k + 1), Some(Token::Char(_)) | None);
                let boundary_before = k > 0 && !matches!(tokens[k - 1], Token::Char(_));
                let prev = i.checked_sub(1).map(|p| chars[p]);
                let next = chars.get(i + 1).copied();
                let escape = !in_url(i)
                    && match c {
                        '*' | '`' => true,
                        '_' => boundary_before || boundary_after || !(prev.is_some_and(char::is_alphanumeric) && next.is_some_and(char::is_alphanumeric)),
                        '~' => boundary_before || boundary_after || prev == Some('~') || next == Some('~'),
                        '\\' => boundary_after || next.is_some_and(|n| n.is_ascii_punctuation()),
                        _ => false,
                    };
                if escape {
                    out.push('\\');
                }
                out.push(c);
            }
        }
        k += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(line: &RichLine, style: Style) -> String {
        let chars: Vec<char> = line.text.chars().collect();
        line.styles().iter().zip(chars).filter(|(s, _)| **s == style).map(|(_, c)| c).collect()
    }

    const B: Style = Style { bold: true, italic: false, strike: false, code: false };
    const I: Style = Style { bold: false, italic: true, strike: false, code: false };
    const BI: Style = Style { bold: true, italic: true, strike: false, code: false };
    const C: Style = Style { bold: false, italic: false, strike: false, code: true };
    const S: Style = Style { bold: false, italic: false, strike: true, code: false };

    #[test]
    fn reads_blocks_and_lists() {
        let lines = from_markdown("# Plans\n> quoted\n- one\n  - [ ] two\n- [x] three\n1. first\n```\nlet x = *y*;\n```\nend");
        let shown: Vec<(&Block, &str)> = lines.iter().map(|l| (&l.block, l.text.as_str())).collect();
        assert_eq!(
            shown,
            vec![
                (&Block::Heading(1), "Plans"),
                (&Block::Quote, "quoted"),
                (&Block::Text, "• one"),
                (&Block::Text, "  ☐ two"),
                (&Block::Text, "☑ three"),
                (&Block::Text, "1. first"),
                (&Block::Code, "let x = *y*;"),
                (&Block::Text, "end"),
            ]
        );
    }

    #[test]
    fn reads_inline_formatting() {
        let line = &from_markdown("a **bold** and *it* or _it2_ ~~gone~~ `co*de`")[0];
        assert_eq!(line.text, "a bold and it or it2 gone co*de");
        assert_eq!(styled(line, B), "bold");
        assert_eq!(styled(line, I), "itit2");
        assert_eq!(styled(line, S), "gone");
        assert_eq!(styled(line, C), "co*de");
        let line = &from_markdown("***both*** **a *b* c** *x **y** z*")[0];
        assert_eq!(line.text, "both a b c x y z");
        assert_eq!(styled(line, BI), "bothby");
    }

    #[test]
    fn leaves_what_isnt_formatting() {
        for text in ["snake_case_name", "a * b * c", "C:\\Users\\me", "https://example.com/a_b_c", "**not closed", "[docs](https://x.com/a_b)"] {
            let line = &from_markdown(text)[0];
            assert_eq!(line.text, text, "{text}");
            assert!(line.spans.is_empty(), "{text}");
        }
        assert_eq!(from_markdown("\\*stars\\*")[0].text, "*stars*");
    }

    #[test]
    fn round_trips() {
        for markdown in [
            "# Weekend plans\n\nA few things before **Saturday**, and a *quiet* Sunday.",
            "## Shopping\n- [x] Coffee beans\n- [ ] Oat milk\n  - nested\n- [ ] Something for the `barbecue`",
            "> Book the table.\n>\n> Early.",
            "1. Call\n2. Check the ~~bus~~ train times on https://example.com/times",
            "```\nleave = 10:30\n\n  indented\n```\nafter",
            "***both*** and **bold *inner* bold** and *it **b** it*",
            "Literal \\*stars\\* and \\`ticks\\` and a\\_b\\_ and \\# not heading",
            "\\- not a list\n\\> not a quote\n\\# nope",
            "C:\\Users\\me and https://x.com/a_b",
            "code with `` a`b `` tick",
            "",
            "trailing\n",
        ] {
            let lines = from_markdown(markdown);
            let written = to_markdown(&lines);
            assert_eq!(from_markdown(&written), lines, "{markdown}\n=> {written}");
        }
    }

    #[test]
    fn writes_plain_markdown() {
        let mut line = RichLine::plain(Block::Text, "a bold word");
        line.spans.push(Span { start: 2, end: 7, style: B });
        assert_eq!(to_markdown(&[line]), "a **bold** word");
        let mut line = RichLine::plain(Block::Text, "• milk");
        line.spans.push(Span { start: 2, end: 6, style: I });
        assert_eq!(to_markdown(&[line]), "- *milk*");
        assert_eq!(to_markdown(&[RichLine::plain(Block::Text, "☑ eggs"), RichLine::plain(Block::Text, "- dash")]), "- [x] eggs\n\\- dash");
        assert_eq!(to_markdown(&[RichLine::plain(Block::Heading(2), "Plans")]), "## Plans");
        assert_eq!(to_markdown(&[RichLine::plain(Block::Code, "a ``` b")]), "````\na ``` b\n````");
        let mut heading = RichLine::plain(Block::Heading(1), "Bold anyway");
        heading.spans.push(Span { start: 0, end: 11, style: B });
        assert_eq!(to_markdown(&[heading]), "# Bold anyway");
    }

    #[test]
    fn spaces_at_span_edges_stay_outside() {
        let mut line = RichLine::plain(Block::Text, "a  b  c");
        line.spans.push(Span { start: 1, end: 6, style: B });
        let written = to_markdown(std::slice::from_ref(&line));
        assert_eq!(written, "a  **b**  c");
    }

    #[test]
    fn typed_marks_become_formatting() {
        let check = |text: &str| {
            let chars: Vec<char> = text.chars().collect();
            typed_mark(&chars, &vec![false; chars.len()], chars.len())
        };
        assert_eq!(check("a *word*"), Some(Typed { open: (2, 1), close: (7, 1), flag: Flag::Italic }));
        assert_eq!(check("**bold**"), Some(Typed { open: (0, 2), close: (6, 2), flag: Flag::Bold }));
        assert_eq!(check("**bold*"), None, "waits for the second star");
        assert_eq!(check("~~gone~~"), Some(Typed { open: (0, 2), close: (6, 2), flag: Flag::Strike }));
        assert_eq!(check("~gone~"), None);
        assert_eq!(check("run `code`"), Some(Typed { open: (4, 1), close: (9, 1), flag: Flag::Code }));
        assert_eq!(check("_it_"), Some(Typed { open: (0, 1), close: (3, 1), flag: Flag::Italic }));
        assert_eq!(check("2*3*"), None);
        assert_eq!(check("snake_case_"), None);
        assert_eq!(check("a * b *"), None);
        assert_eq!(check("* b*"), None);
        assert_eq!(check("``"), None);
        assert_eq!(check("x **"), None);
        // A mark inside code is code.
        let chars: Vec<char> = "`a*b` c*".chars().collect();
        let mut code = vec![false; chars.len()];
        code[1..4].iter_mut().for_each(|c| *c = true);
        assert_eq!(typed_mark(&chars, &code, chars.len()), None);
    }

    #[test]
    fn typed_line_starts() {
        assert_eq!(typed_space("# ", Block::Text), Some(LineStart { remove: 2, insert: String::new(), block: Block::Heading(1) }));
        assert_eq!(typed_space("### ", Block::Text).map(|s| s.block), Some(Block::Heading(3)));
        assert_eq!(typed_space("####### ", Block::Text), None);
        assert_eq!(typed_space("> ", Block::Text).map(|s| s.block), Some(Block::Quote));
        assert_eq!(typed_space("- ", Block::Text).map(|s| s.insert), Some("• ".to_string()));
        assert_eq!(typed_space("  * ", Block::Text).map(|s| s.insert), Some("  • ".to_string()));
        assert_eq!(typed_space("[] ", Block::Text).map(|s| s.insert), Some("☐ ".to_string()));
        assert_eq!(typed_space("• [ ] ", Block::Text).map(|s| s.insert), Some("☐ ".to_string()));
        assert_eq!(typed_space("[x] ", Block::Text).map(|s| s.insert), Some("☑ ".to_string()));
        assert_eq!(typed_space("a # ", Block::Text), None);
        assert_eq!(typed_space("# ", Block::Quote), None);
    }

    #[test]
    fn lists_carry_on() {
        assert_eq!(continue_line("• milk"), Continue::With("• ".into()));
        assert_eq!(continue_line("  ☑ eggs"), Continue::With("  ☐ ".into()));
        assert_eq!(continue_line("9. nine"), Continue::With("10. ".into()));
        assert_eq!(continue_line("3) three"), Continue::With("4) ".into()));
        assert_eq!(continue_line("• "), Continue::EndList);
        assert_eq!(continue_line("1. "), Continue::EndList);
        assert_eq!(continue_line("  indented"), Continue::With("  ".into()));
        assert_eq!(continue_line("plain"), Continue::Plain);
        assert_eq!(continue_line("1.5 litres"), Continue::Plain);
        assert_eq!(toggle_task("☐ a"), (0, 1, "☑".into()));
        assert_eq!(toggle_task("  ☑ a"), (2, 3, "☐".into()));
        assert_eq!(toggle_task("• a"), (0, 2, "☐ ".into()));
        assert_eq!(toggle_task("a"), (0, 0, "☐ ".into()));
    }

    #[test]
    fn replacing_keeps_formatting() {
        let mut line = from_markdown("a **bold** c").remove(0);
        line.replace(0, 0, "  ");
        assert_eq!(line.text, "  a bold c");
        assert_eq!(styled(&line, B), "bold");
        line.replace(5, 6, "O");
        assert_eq!(styled(&line, B), "bOld");
    }
}
