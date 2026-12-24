//! Syntax colours for files. A small scanner per family of languages, not a full parser: it finds
//! comments, strings, numbers, keywords and the names that give a file its shape (keys, tags,
//! sections), which is what makes a file easy to read. Positions are UTF-16 units, like
//! `markdown::highlight`, and every line's runs cover it with no gaps.

use crate::markdown::{self as md, Line, Look, Run, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Plain,
    Markdown,
    Rust,
    C,
    CSharp,
    Java,
    Go,
    JavaScript,
    Python,
    Shell,
    PowerShell,
    Batch,
    Json,
    Yaml,
    Toml,
    Ini,
    Xml,
    Css,
    Sql,
    Lua,
    Csv,
    Log,
}

impl Language {
    /// The language a file's name suggests.
    pub fn for_name(name: &str) -> Language {
        let lower = name.to_ascii_lowercase();
        let file = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
        match file {
            "makefile" | "dockerfile" | ".bashrc" | ".zshrc" | ".profile" => return Language::Shell,
            ".gitignore" | ".gitattributes" | ".editorconfig" | ".npmrc" => return Language::Ini,
            "cargo.lock" => return Language::Toml,
            _ => {}
        }
        let extension = file.rsplit_once('.').map_or("", |(_, e)| e);
        match extension {
            "md" | "markdown" | "mdown" | "mkd" => Language::Markdown,
            "rs" => Language::Rust,
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm" | "swift" | "kt" | "kts" | "dart" | "scala" | "zig" => Language::C,
            "cs" => Language::CSharp,
            "java" | "groovy" | "gradle" => Language::Java,
            "go" => Language::Go,
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "vue" | "svelte" => Language::JavaScript,
            "py" | "pyw" | "pyi" | "rb" | "r" | "nim" => Language::Python,
            "sh" | "bash" | "zsh" | "fish" | "env" => Language::Shell,
            "ps1" | "psm1" | "psd1" => Language::PowerShell,
            "bat" | "cmd" => Language::Batch,
            "json" | "jsonc" | "json5" | "geojson" | "webmanifest" | "ipynb" => Language::Json,
            "yaml" | "yml" => Language::Yaml,
            "toml" => Language::Toml,
            "ini" | "cfg" | "conf" | "properties" | "inf" | "reg" | "desktop" => Language::Ini,
            "xml" | "html" | "htm" | "xhtml" | "svg" | "xaml" | "csproj" | "vcxproj" | "props" | "targets" | "plist" | "resx" | "config" | "iss" | "manifest" => {
                if extension == "iss" { Language::Ini } else { Language::Xml }
            }
            "css" | "scss" | "less" => Language::Css,
            "sql" => Language::Sql,
            "lua" => Language::Lua,
            "csv" | "tsv" => Language::Csv,
            "log" | "out" => Language::Log,
            _ => Language::Plain,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Language::Plain => "Plain text",
            Language::Markdown => "Markdown",
            Language::Rust => "Rust",
            Language::C => "C-like",
            Language::CSharp => "C#",
            Language::Java => "Java",
            Language::Go => "Go",
            Language::JavaScript => "JavaScript",
            Language::Python => "Python",
            Language::Shell => "Shell",
            Language::PowerShell => "PowerShell",
            Language::Batch => "Batch",
            Language::Json => "JSON",
            Language::Yaml => "YAML",
            Language::Toml => "TOML",
            Language::Ini => "INI",
            Language::Xml => "XML",
            Language::Css => "CSS",
            Language::Sql => "SQL",
            Language::Lua => "Lua",
            Language::Csv => "CSV",
            Language::Log => "Log",
        }
    }

    /// Every language, for a menu.
    pub const ALL: [Language; 22] = [
        Language::Plain,
        Language::Markdown,
        Language::Batch,
        Language::C,
        Language::CSharp,
        Language::Css,
        Language::Csv,
        Language::Go,
        Language::Ini,
        Language::Java,
        Language::JavaScript,
        Language::Json,
        Language::Log,
        Language::Lua,
        Language::PowerShell,
        Language::Python,
        Language::Rust,
        Language::Shell,
        Language::Sql,
        Language::Toml,
        Language::Xml,
        Language::Yaml,
    ];

    /// What a line comment starts with, for a toggle-comment shortcut.
    pub fn line_comment(self) -> Option<&'static str> {
        match self {
            Language::Rust | Language::C | Language::CSharp | Language::Java | Language::Go | Language::JavaScript => Some("//"),
            Language::Python | Language::Shell | Language::PowerShell | Language::Yaml | Language::Toml => Some("#"),
            Language::Ini => Some(";"),
            Language::Sql | Language::Lua => Some("--"),
            Language::Batch => Some("REM "),
            _ => None,
        }
    }
}

/// How a language family is scanned.
struct Spec {
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    /// Python's `"""` and `'''`.
    triple_quotes: bool,
    keywords: &'static [&'static str],
    constants: &'static [&'static str],
    /// Words starting with a capital are type names.
    capital_types: bool,
    case_insensitive: bool,
    /// `$name` is a variable, shown like a type name.
    dollar_variables: bool,
    /// `@name` (decorators, attributes) is shown like a keyword.
    at_names: bool,
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "unsafe", "use", "where", "while", "yield", "macro_rules", "union",
];
const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "catch", "class", "const", "constexpr", "continue", "default", "delete", "do", "else", "enum", "explicit", "export", "extern", "final", "for", "friend",
    "fun", "func", "goto", "if", "import", "inline", "interface", "let", "namespace", "new", "operator", "override", "package", "private", "protected", "public", "register", "return",
    "sizeof", "static", "struct", "switch", "template", "this", "throw", "try", "typedef", "typename", "union", "using", "val", "var", "virtual", "void", "volatile", "while", "int",
    "char", "float", "double", "long", "short", "unsigned", "signed", "bool", "auto", "include", "define", "ifdef", "ifndef", "endif", "pragma", "self", "guard", "protocol",
    "extension", "init", "deinit", "when", "object", "data", "sealed", "open", "is", "in", "as", "fn", "pub", "defer", "comptime",
];
const CSHARP_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "base", "bool", "break", "byte", "case", "catch", "char", "checked", "class", "const", "continue", "decimal", "default", "delegate", "do", "double",
    "else", "enum", "event", "explicit", "extern", "finally", "fixed", "float", "for", "foreach", "get", "goto", "if", "implicit", "in", "init", "int", "interface", "internal", "is",
    "lock", "long", "namespace", "new", "object", "operator", "out", "override", "params", "partial", "private", "protected", "public", "readonly", "record", "ref", "return",
    "sbyte", "sealed", "set", "short", "sizeof", "static", "string", "struct", "switch", "this", "throw", "try", "typeof", "uint", "ulong", "unchecked", "unsafe", "ushort", "using",
    "var", "virtual", "void", "volatile", "when", "where", "while", "yield",
];
const JAVA_KEYWORDS: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const", "continue", "default", "def", "do", "double", "else", "enum", "extends", "final",
    "finally", "float", "for", "if", "implements", "import", "instanceof", "int", "interface", "long", "native", "new", "package", "private", "protected", "public", "record",
    "return", "sealed", "short", "static", "super", "switch", "synchronized", "this", "throw", "throws", "transient", "try", "var", "void", "volatile", "while", "yield",
];
const GO_KEYWORDS: &[&str] = &[
    "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range",
    "return", "select", "struct", "switch", "type", "var",
];
const JS_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "declare", "default", "delete", "do", "else", "enum", "export", "extends",
    "finally", "for", "from", "function", "get", "if", "implements", "import", "in", "instanceof", "interface", "keyof", "let", "namespace", "new", "of", "private", "protected",
    "public", "readonly", "return", "satisfies", "set", "static", "super", "switch", "this", "throw", "try", "type", "typeof", "var", "void", "while", "with", "yield",
];
const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "begin", "break", "case", "class", "continue", "def", "del", "do", "elif", "else", "end", "ensure", "except", "finally", "for", "from",
    "global", "if", "import", "in", "is", "lambda", "match", "module", "nonlocal", "not", "or", "pass", "raise", "require", "rescue", "return", "self", "then", "try", "unless",
    "until", "when", "while", "with", "yield",
];
const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "while", "until", "do", "done", "in", "function", "select", "return", "exit", "export", "local", "readonly", "source",
    "alias", "echo", "cd", "set", "unset", "shift", "trap", "eval", "exec",
];
const POWERSHELL_KEYWORDS: &[&str] = &[
    "begin", "break", "catch", "class", "continue", "data", "do", "dynamicparam", "else", "elseif", "end", "enum", "exit", "filter", "finally", "for", "foreach", "function", "if",
    "in", "param", "process", "return", "switch", "throw", "trap", "try", "until", "using", "while", "-eq", "-ne", "-gt", "-lt", "-ge", "-le", "-like", "-notlike", "-match",
    "-notmatch", "-and", "-or", "-not", "-contains", "-in", "-replace",
];
const BATCH_KEYWORDS: &[&str] = &[
    "echo", "set", "if", "else", "goto", "call", "exit", "for", "in", "do", "not", "exist", "errorlevel", "setlocal", "endlocal", "shift", "pushd", "popd", "start", "defined",
    "enabledelayedexpansion", "off", "on", "equ", "neq", "lss", "leq", "gtr", "geq",
];
const SQL_KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "insert", "into", "values", "update", "set", "delete", "create", "table", "index", "view", "drop", "alter", "add", "column", "primary",
    "key", "foreign", "references", "join", "left", "right", "inner", "outer", "full", "cross", "on", "as", "group", "by", "order", "having", "limit", "offset", "distinct", "union",
    "all", "case", "when", "then", "else", "end", "is", "in", "like", "between", "exists", "begin", "commit", "rollback", "transaction", "trigger", "with", "default", "unique",
    "check", "constraint", "asc", "desc", "integer", "text", "varchar", "int", "real", "blob", "boolean", "date", "pragma", "virtual", "using", "if", "returning",
];
const LUA_KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in", "local", "not", "or", "repeat", "return", "then", "until", "while",
];
const COMMON_CONSTANTS: &[&str] = &["true", "false", "null", "nil", "None", "True", "False", "undefined", "NaN", "Infinity", "nullptr", "NULL", "iota", "Some", "Ok", "Err"];

fn spec(language: Language) -> Spec {
    let base = Spec {
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\''],
        triple_quotes: false,
        keywords: &[],
        constants: COMMON_CONSTANTS,
        capital_types: true,
        case_insensitive: false,
        dollar_variables: false,
        at_names: false,
    };
    match language {
        Language::Rust => Spec { keywords: RUST_KEYWORDS, at_names: false, ..base },
        Language::C => Spec { keywords: C_KEYWORDS, at_names: true, ..base },
        Language::CSharp => Spec { keywords: CSHARP_KEYWORDS, ..base },
        Language::Java => Spec { keywords: JAVA_KEYWORDS, at_names: true, ..base },
        Language::Go => Spec { keywords: GO_KEYWORDS, quotes: &['"', '\'', '`'], ..base },
        Language::JavaScript => Spec { keywords: JS_KEYWORDS, quotes: &['"', '\'', '`'], at_names: true, ..base },
        Language::Python => Spec {
            line_comments: &["#"],
            block_comment: None,
            triple_quotes: true,
            keywords: PYTHON_KEYWORDS,
            at_names: true,
            ..base
        },
        Language::Shell => Spec { line_comments: &["#"], block_comment: None, keywords: SHELL_KEYWORDS, capital_types: false, dollar_variables: true, ..base },
        Language::PowerShell => Spec {
            line_comments: &["#"],
            block_comment: Some(("<#", "#>")),
            keywords: POWERSHELL_KEYWORDS,
            case_insensitive: true,
            dollar_variables: true,
            constants: &["$true", "$false", "$null"],
            ..base
        },
        Language::Batch => Spec {
            line_comments: &["rem ", "::", "REM "],
            block_comment: None,
            quotes: &['"'],
            keywords: BATCH_KEYWORDS,
            case_insensitive: true,
            capital_types: false,
            ..base
        },
        Language::Sql => Spec { line_comments: &["--"], keywords: SQL_KEYWORDS, case_insensitive: true, capital_types: false, ..base },
        Language::Lua => Spec { line_comments: &["--"], block_comment: Some(("--[[", "]]")), keywords: LUA_KEYWORDS, capital_types: false, ..base },
        _ => base,
    }
}

/// Carried from one line to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Carry {
    #[default]
    None,
    BlockComment,
    /// A string that runs past the line's end: its quote, and whether it's tripled.
    Str(char, bool),
    /// A raw string, where a backslash is only a backslash.
    Raw(RawEnd),
    /// XML: inside `<!-- -->`.
    XmlComment,
    /// XML: inside a tag, between its name and `>`.
    XmlTag,
}

/// What closes a raw string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawEnd {
    /// Rust's `"##`, with as many hashes as opened it.
    Hashes(usize),
    /// C#'s `"""`, with as many quotes as opened it.
    Quotes(usize),
    /// C#'s `@"..."`, where `""` is a quote inside.
    Verbatim,
    /// C++'s `)name"`, the name being up to 16 characters.
    Named([char; 16], usize),
}

impl RawEnd {
    /// The raw string opening at `at`, and where its inside starts.
    fn opening(chars: &[char], at: usize, spec: &Spec) -> Option<(RawEnd, usize)> {
        // Asked about every character, so most are turned away here.
        if !matches!(chars[at], 'r' | 'b' | 'c' | 'R' | 'L' | 'u' | 'U' | '@' | '$' | '"') || at > 0 && is_word(chars[at - 1]) {
            return None;
        }
        let count = |from: usize, wanted: char| chars[from.min(chars.len())..].iter().take_while(|c| **c == wanted).count();
        if spec.keywords == RUST_KEYWORDS {
            let r = at + matches!(chars[at], 'b' | 'c') as usize;
            let hashes = count(r + 1, '#');
            let quote = r + 1 + hashes;
            return (chars.get(r) == Some(&'r') && chars.get(quote) == Some(&'"')).then_some((RawEnd::Hashes(hashes), quote + 1));
        }
        if spec.keywords == CSHARP_KEYWORDS {
            let dollars = count(at, '$');
            let quotes = count(at + dollars, '"');
            if quotes >= 3 {
                return Some((RawEnd::Quotes(quotes), at + dollars + quotes));
            }
            return ["@\"", "$@\"", "@$\""].iter().find(|open| starts_with_at(chars, at, open, false)).map(|open| (RawEnd::Verbatim, at + open.len()));
        }
        if spec.keywords == C_KEYWORDS {
            let open = ["R\"", "LR\"", "uR\"", "UR\"", "u8R\""].iter().find(|open| starts_with_at(chars, at, open, false))?;
            let from = at + open.len();
            let length = chars[from..].iter().take(17).position(|c| *c == '(')?;
            let mut name = ['\0'; 16];
            name[..length].copy_from_slice(&chars[from..from + length]);
            return Some((RawEnd::Named(name, length), from + length + 1));
        }
        None
    }

    /// Just past the string's end, if it ends on this line.
    fn find(self, chars: &[char], from: usize) -> Option<usize> {
        let mut index = from;
        while index < chars.len() {
            let rest = &chars[index + 1..];
            let run = |wanted: char| rest.iter().take_while(|c| **c == wanted).count();
            match (self, chars[index]) {
                (RawEnd::Hashes(hashes), '"') if run('#') >= hashes => return Some(index + 1 + hashes),
                (RawEnd::Quotes(quotes), '"') => {
                    let found = 1 + run('"');
                    if found >= quotes {
                        return Some(index + found);
                    }
                    index += found;
                    continue;
                }
                (RawEnd::Verbatim, '"') if run('"') == 0 => return Some(index + 1),
                (RawEnd::Verbatim, '"') => index += 1,
                (RawEnd::Named(name, length), ')') if rest.starts_with(&name[..length]) && rest.get(length) == Some(&'"') => return Some(index + length + 2),
                _ => {}
            }
            index += 1;
        }
        None
    }
}

/// Colours every line of `text`, split on `\n`.
pub fn highlight(language: Language, text: &str) -> Vec<Line> {
    if language == Language::Markdown {
        return md::highlight(text);
    }
    let mut carry = Carry::None;
    text.split('\n').map(|line| highlight_line(language, line, &mut carry)).collect()
}

/// Lines that are too long to be worth colouring, such as minified files, stay plain.
const LONGEST_COLOURED_LINE: usize = 4_000;

fn highlight_line(language: Language, line: &str, carry: &mut Carry) -> Line {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Painter::new(&chars);
    if chars.len() > LONGEST_COLOURED_LINE {
        return out.finish();
    }
    match language {
        Language::Plain | Language::Markdown => {}
        Language::Json => scan_json(&chars, &mut out),
        Language::Yaml => scan_yaml(&chars, &mut out),
        Language::Toml | Language::Ini => scan_ini(&chars, &mut out, language == Language::Toml, carry),
        Language::Xml => scan_xml(&chars, &mut out, carry),
        Language::Css => scan_css(&chars, &mut out, carry),
        Language::Csv => scan_csv(&chars, &mut out),
        Language::Log => scan_log(&chars, &mut out),
        _ => scan_code(&chars, &mut out, &spec(language), carry),
    }
    out.finish()
}

/// Collects tones by character, then turns them into runs in UTF-16 units.
struct Painter<'a> {
    chars: &'a [char],
    tones: Vec<Tone>,
}

impl<'a> Painter<'a> {
    fn new(chars: &'a [char]) -> Painter<'a> {
        Painter { chars, tones: vec![Tone::Text; chars.len()] }
    }

    fn paint(&mut self, from: usize, to: usize, tone: Tone) {
        let to = to.min(self.tones.len());
        for slot in &mut self.tones[from.min(to)..to] {
            *slot = tone;
        }
    }

    fn finish(self) -> Line {
        let mut runs: Vec<Run> = Vec::new();
        let mut unit = 0u32;
        for (c, tone) in self.chars.iter().zip(&self.tones) {
            let width = c.len_utf16() as u32;
            let look = Look { tone: *tone, ..Look::default() };
            match runs.last_mut() {
                Some(last) if last.look == look => last.end += width,
                _ => runs.push(Run { start: unit, end: unit + width, look }),
            }
            unit += width;
        }
        Line { runs, heading: 0 }
    }
}

fn starts_with_at(chars: &[char], at: usize, pattern: &str, case_insensitive: bool) -> bool {
    let mut index = at;
    for p in pattern.chars() {
        let Some(&c) = chars.get(index) else { return false };
        let same = if case_insensitive { c.to_ascii_lowercase() == p.to_ascii_lowercase() } else { c == p };
        if !same {
            return false;
        }
        index += 1;
    }
    true
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A number starting at `at`: digits, with a decimal point, exponent, hex or a suffix.
fn number_end(chars: &[char], at: usize) -> usize {
    let mut index = at;
    while index < chars.len() && (chars[index].is_ascii_alphanumeric() || chars[index] == '_' || chars[index] == '.') {
        if chars[index] == '.' && !chars.get(index + 1).is_some_and(|c| c.is_ascii_digit()) {
            break;
        }
        index += 1;
    }
    index
}

/// Where a string that starts with `quote` at `at` ends (just past its closing quote), or `None`
/// if it runs past the line.
fn string_end(chars: &[char], at: usize, quote: char, triple: bool, escapes: bool) -> Option<usize> {
    let mut index = at;
    while index < chars.len() {
        let c = chars[index];
        if escapes && c == '\\' {
            index += 2;
            continue;
        }
        if c == quote {
            if !triple {
                return Some(index + 1);
            }
            if chars.get(index + 1) == Some(&quote) && chars.get(index + 2) == Some(&quote) {
                return Some(index + 3);
            }
        }
        index += 1;
    }
    None
}

fn scan_code(chars: &[char], out: &mut Painter, spec: &Spec, carry: &mut Carry) {
    let mut index = 0;
    // Go's backtick strings are raw.
    let escapes = |quote: char| quote != '`' || spec.keywords != GO_KEYWORDS;
    // Carry on with a comment or string from the line before.
    match *carry {
        Carry::BlockComment => {
            let (_, close) = spec.block_comment.unwrap_or(("/*", "*/"));
            match find(chars, 0, close) {
                Some(end) => {
                    out.paint(0, end + close.chars().count(), Tone::Comment);
                    index = end + close.chars().count();
                    *carry = Carry::None;
                }
                None => {
                    out.paint(0, chars.len(), Tone::Comment);
                    return;
                }
            }
        }
        Carry::Raw(raw) => match raw.find(chars, 0) {
            Some(end) => {
                out.paint(0, end, Tone::Str);
                index = end;
                *carry = Carry::None;
            }
            None => {
                out.paint(0, chars.len(), Tone::Str);
                return;
            }
        },
        Carry::Str(quote, triple) => match string_end(chars, 0, quote, triple, escapes(quote)) {
            Some(end) => {
                out.paint(0, end, Tone::Str);
                index = end;
                *carry = Carry::None;
            }
            None => {
                out.paint(0, chars.len(), Tone::Str);
                return;
            }
        },
        _ => *carry = Carry::None,
    }
    while index < chars.len() {
        let c = chars[index];
        if spec.line_comments.iter().any(|lead| starts_with_at(chars, index, lead, true)) {
            // Batch's `rem` only counts at a word's start.
            out.paint(index, chars.len(), Tone::Comment);
            return;
        }
        if let Some((open, close)) = spec.block_comment {
            if starts_with_at(chars, index, open, false) {
                let after = index + open.chars().count();
                match find(chars, after, close) {
                    Some(end) => {
                        let stop = end + close.chars().count();
                        out.paint(index, stop, Tone::Comment);
                        index = stop;
                        continue;
                    }
                    None => {
                        out.paint(index, chars.len(), Tone::Comment);
                        *carry = Carry::BlockComment;
                        return;
                    }
                }
            }
        }
        if let Some((raw, from)) = RawEnd::opening(chars, index, spec) {
            let end = raw.find(chars, from);
            out.paint(index, end.unwrap_or(chars.len()), Tone::Str);
            let Some(end) = end else {
                *carry = Carry::Raw(raw);
                return;
            };
            index = end;
            continue;
        }
        if spec.quotes.contains(&c) {
            // An apostrophe inside a word, or Rust's lifetimes, isn't a string.
            let lifetime = c == '\'' && chars.get(index + 2) != Some(&'\'') && chars.get(index + 1).is_some_and(|n| is_word(*n)) && chars.get(index + 3) != Some(&'\'');
            let inside_word = c == '\'' && index > 0 && is_word(chars[index - 1]);
            if !(lifetime && spec.keywords == RUST_KEYWORDS) && !inside_word {
                let triple = spec.triple_quotes && chars.get(index + 1) == Some(&c) && chars.get(index + 2) == Some(&c);
                let from = if triple { index + 3 } else { index + 1 };
                match string_end(chars, from, c, triple, escapes(c)) {
                    Some(end) => {
                        out.paint(index, end, Tone::Str);
                        index = end;
                        continue;
                    }
                    None => {
                        out.paint(index, chars.len(), Tone::Str);
                        // Only strings that can span lines carry on.
                        if triple || c == '`' {
                            *carry = Carry::Str(c, triple);
                        }
                        return;
                    }
                }
            }
        }
        if c.is_ascii_digit() && (index == 0 || !is_word(chars[index - 1])) {
            let end = number_end(chars, index);
            out.paint(index, end, Tone::Number);
            index = end;
            continue;
        }
        if (spec.dollar_variables && c == '$') || (spec.at_names && c == '@') {
            let mut end = index + 1;
            if c == '$' && chars.get(end) == Some(&'{') {
                end = chars[end..].iter().position(|c| *c == '}').map_or(chars.len(), |p| end + p + 1);
            } else {
                while end < chars.len() && (is_word(chars[end]) || chars[end] == '.' && c == '@') {
                    end += 1;
                }
            }
            let word: String = chars[index..end].iter().collect::<String>().to_ascii_lowercase();
            let tone = if spec.constants.iter().any(|k| k.eq_ignore_ascii_case(&word)) {
                Tone::Number
            } else if c == '@' {
                Tone::Keyword
            } else {
                Tone::Kind
            };
            out.paint(index, end, tone);
            index = end.max(index + 1);
            continue;
        }
        if is_word(c) || (spec.case_insensitive && c == '-' && chars.get(index + 1).is_some_and(|n| n.is_alphabetic())) {
            let mut end = index + 1;
            while end < chars.len() && is_word(chars[end]) {
                end += 1;
            }
            let word: String = chars[index..end].iter().collect();
            let matches = |list: &[&str]| {
                if spec.case_insensitive { list.iter().any(|k| k.eq_ignore_ascii_case(&word)) } else { list.contains(&word.as_str()) }
            };
            let macro_call = chars.get(end) == Some(&'!') && spec.keywords == RUST_KEYWORDS;
            let tone = if matches(spec.keywords) {
                Some(Tone::Keyword)
            } else if matches(spec.constants) {
                Some(Tone::Number)
            } else if macro_call {
                Some(Tone::Keyword)
            } else if spec.capital_types && word.chars().next().is_some_and(char::is_uppercase) && word.chars().any(char::is_lowercase) {
                Some(Tone::Kind)
            } else {
                None
            };
            if let Some(tone) = tone {
                out.paint(index, if macro_call { end + 1 } else { end }, tone);
            }
            index = end;
            continue;
        }
        if matches!(c, '{' | '}' | '(' | ')' | '[' | ']' | ';' | ',') {
            out.paint(index, index + 1, Tone::Punct);
        }
        index += 1;
    }
}

fn find(chars: &[char], from: usize, pattern: &str) -> Option<usize> {
    (from..chars.len()).find(|&at| starts_with_at(chars, at, pattern, false))
}

fn scan_json(chars: &[char], out: &mut Painter) {
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' {
            let end = string_end(chars, index + 1, '"', false, true).unwrap_or(chars.len());
            let next = chars[end..].iter().find(|c| !c.is_whitespace());
            out.paint(index, end, if next == Some(&':') { Tone::Kind } else { Tone::Str });
            index = end;
            continue;
        }
        if c == '/' && chars.get(index + 1) == Some(&'/') {
            out.paint(index, chars.len(), Tone::Comment);
            return;
        }
        if c.is_ascii_digit() || (c == '-' && chars.get(index + 1).is_some_and(char::is_ascii_digit)) {
            let end = number_end(chars, index + 1);
            out.paint(index, end, Tone::Number);
            index = end;
            continue;
        }
        if c.is_alphabetic() {
            let end = (index..chars.len()).find(|&i| !chars[i].is_alphanumeric()).unwrap_or(chars.len());
            out.paint(index, end, Tone::Number);
            index = end;
            continue;
        }
        if matches!(c, '{' | '}' | '[' | ']' | ':' | ',') {
            out.paint(index, index + 1, Tone::Punct);
        }
        index += 1;
    }
}

/// A plain value: numbers and constants stand out, quoted text is a string.
fn scan_value(chars: &[char], from: usize, out: &mut Painter, comment: &[char]) {
    let mut index = from;
    while index < chars.len() {
        let c = chars[index];
        if comment.contains(&c) && (index == 0 || chars[index - 1].is_whitespace()) {
            out.paint(index, chars.len(), Tone::Comment);
            return;
        }
        if c == '"' || c == '\'' {
            let end = string_end(chars, index + 1, c, false, c == '"').unwrap_or(chars.len());
            out.paint(index, end, Tone::Str);
            index = end;
            continue;
        }
        if (c.is_ascii_digit() || c == '-' && chars.get(index + 1).is_some_and(char::is_ascii_digit)) && (index == 0 || !is_word(chars[index - 1])) {
            let end = number_end(chars, index + 1);
            if end == chars.len() || !is_word(chars[end]) {
                out.paint(index, end, Tone::Number);
            }
            index = end;
            continue;
        }
        if is_word(c) {
            let end = (index..chars.len()).find(|&i| !is_word(chars[i])).unwrap_or(chars.len());
            let word: String = chars[index..end].iter().collect::<String>().to_ascii_lowercase();
            if matches!(word.as_str(), "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "none" | "nil") && (index == from || chars[index - 1].is_whitespace() || chars[index - 1] == '=') {
                out.paint(index, end, Tone::Number);
            }
            index = end;
            continue;
        }
        if matches!(c, '[' | ']' | '{' | '}' | ',') {
            out.paint(index, index + 1, Tone::Punct);
        }
        index += 1;
    }
}

fn scan_yaml(chars: &[char], out: &mut Painter) {
    let mut index = chars.iter().position(|c| !c.is_whitespace()).unwrap_or(chars.len());
    if chars.get(index) == Some(&'#') {
        out.paint(index, chars.len(), Tone::Comment);
        return;
    }
    if starts_with_at(chars, index, "---", false) || starts_with_at(chars, index, "...", false) {
        out.paint(index, index + 3, Tone::Punct);
        return;
    }
    while chars.get(index) == Some(&'-') && chars.get(index + 1).is_none_or(|c| *c == ' ') {
        out.paint(index, index + 1, Tone::Punct);
        index += 2;
    }
    // `key:` up to the first colon that's followed by a space or the line's end, outside quotes.
    let mut at = index;
    let mut quote = None;
    while at < chars.len() {
        let c = chars[at];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if (c == '"' || c == '\'') && at == index => quote = Some(c),
            None if c == '#' && at > 0 && chars[at - 1] == ' ' => break,
            None if c == ':' && chars.get(at + 1).is_none_or(|n| *n == ' ') => {
                out.paint(index, at, Tone::Kind);
                out.paint(at, at + 1, Tone::Punct);
                scan_value(chars, at + 1, out, &['#']);
                return;
            }
            None => {}
        }
        at += 1;
    }
    scan_value(chars, index, out, &['#']);
}

fn scan_ini(chars: &[char], out: &mut Painter, toml: bool, carry: &mut Carry) {
    if let Carry::Str(quote, _) = *carry {
        match string_end(chars, 0, quote, true, quote == '"') {
            Some(end) => {
                out.paint(0, end, Tone::Str);
                *carry = Carry::None;
                scan_value(chars, end, out, &['#']);
            }
            None => out.paint(0, chars.len(), Tone::Str),
        }
        return;
    }
    let start = chars.iter().position(|c| !c.is_whitespace()).unwrap_or(chars.len());
    match chars.get(start) {
        Some(';') | Some('#') => {
            out.paint(start, chars.len(), Tone::Comment);
            return;
        }
        Some('[') => {
            let end = chars.iter().rposition(|c| *c == ']').map_or(chars.len(), |i| i + 1);
            out.paint(start, end, Tone::Kind);
            scan_value(chars, end, out, &['#', ';']);
            return;
        }
        _ => {}
    }
    let separator = chars.iter().position(|c| *c == '=' || (!toml && *c == ':'));
    match separator {
        Some(at) if at > start => {
            out.paint(start, at, Tone::Keyword);
            out.paint(at, at + 1, Tone::Punct);
            let value = (at + 1..chars.len()).find(|&i| !chars[i].is_whitespace()).unwrap_or(chars.len());
            for quote in ['"', '\''] {
                if toml && starts_with_at(chars, value, &quote.to_string().repeat(3), false) && string_end(chars, value + 3, quote, true, quote == '"').is_none() {
                    out.paint(value, chars.len(), Tone::Str);
                    *carry = Carry::Str(quote, true);
                    return;
                }
            }
            scan_value(chars, at + 1, out, if toml { &['#'] } else { &[';', '#'] });
        }
        _ => scan_value(chars, start, out, &['#', ';']),
    }
}

fn scan_xml(chars: &[char], out: &mut Painter, carry: &mut Carry) {
    let mut index = 0;
    loop {
        match *carry {
            Carry::XmlComment => match find(chars, index, "-->") {
                Some(end) => {
                    out.paint(index, end + 3, Tone::Comment);
                    index = end + 3;
                    *carry = Carry::None;
                }
                None => {
                    out.paint(index, chars.len(), Tone::Comment);
                    return;
                }
            },
            Carry::XmlTag => {
                // Attributes, up to the tag's end.
                while index < chars.len() {
                    let c = chars[index];
                    if c == '>' || (c == '/' && chars.get(index + 1) == Some(&'>')) || (c == '?' && chars.get(index + 1) == Some(&'>')) {
                        let end = if c == '>' { index + 1 } else { index + 2 };
                        out.paint(index, end, Tone::Punct);
                        index = end;
                        *carry = Carry::None;
                        break;
                    }
                    if c == '"' || c == '\'' {
                        let end = string_end(chars, index + 1, c, false, false).unwrap_or(chars.len());
                        out.paint(index, end, Tone::Str);
                        index = end;
                        continue;
                    }
                    if is_word(c) || c == ':' || c == '-' {
                        let end = (index..chars.len()).find(|&i| !(is_word(chars[i]) || matches!(chars[i], ':' | '-' | '.'))).unwrap_or(chars.len());
                        out.paint(index, end, Tone::Keyword);
                        index = end;
                        continue;
                    }
                    index += 1;
                }
                if *carry == Carry::XmlTag {
                    return;
                }
            }
            _ => {}
        }
        // Text until the next tag.
        let Some(open) = (index..chars.len()).find(|&i| chars[i] == '<') else {
            entities(chars, index, chars.len(), out);
            return;
        };
        entities(chars, index, open, out);
        if starts_with_at(chars, open, "<!--", false) {
            *carry = Carry::XmlComment;
            index = open;
            continue;
        }
        if starts_with_at(chars, open, "<![CDATA[", false) {
            let end = find(chars, open, "]]>").map_or(chars.len(), |e| e + 3);
            out.paint(open, end, Tone::Str);
            index = end;
            continue;
        }
        let mut name = open + 1;
        while name < chars.len() && matches!(chars[name], '/' | '?' | '!') {
            name += 1;
        }
        out.paint(open, name, Tone::Punct);
        let end = (name..chars.len()).find(|&i| !(is_word(chars[i]) || matches!(chars[i], ':' | '-' | '.'))).unwrap_or(chars.len());
        out.paint(name, end, Tone::Kind);
        index = end;
        *carry = Carry::XmlTag;
    }
}

fn entities(chars: &[char], from: usize, to: usize, out: &mut Painter) {
    let mut index = from;
    while index < to {
        if chars[index] == '&' {
            if let Some(end) = (index + 1..to.min(index + 12)).find(|&i| chars[i] == ';') {
                out.paint(index, end + 1, Tone::Number);
                index = end + 1;
                continue;
            }
        }
        index += 1;
    }
}

fn scan_css(chars: &[char], out: &mut Painter, carry: &mut Carry) {
    let mut index = 0;
    if *carry == Carry::BlockComment {
        match find(chars, 0, "*/") {
            Some(end) => {
                out.paint(0, end + 2, Tone::Comment);
                index = end + 2;
                *carry = Carry::None;
            }
            None => {
                out.paint(0, chars.len(), Tone::Comment);
                return;
            }
        }
    }
    while index < chars.len() {
        let c = chars[index];
        if c == '/' && chars.get(index + 1) == Some(&'*') {
            match find(chars, index + 2, "*/") {
                Some(end) => {
                    out.paint(index, end + 2, Tone::Comment);
                    index = end + 2;
                    continue;
                }
                None => {
                    out.paint(index, chars.len(), Tone::Comment);
                    *carry = Carry::BlockComment;
                    return;
                }
            }
        }
        if c == '/' && chars.get(index + 1) == Some(&'/') {
            out.paint(index, chars.len(), Tone::Comment);
            return;
        }
        if c == '"' || c == '\'' {
            let end = string_end(chars, index + 1, c, false, true).unwrap_or(chars.len());
            out.paint(index, end, Tone::Str);
            index = end;
            continue;
        }
        if c == '#' && chars.get(index + 1).is_some_and(|n| n.is_ascii_hexdigit()) {
            let end = (index + 1..chars.len()).find(|&i| !chars[i].is_ascii_alphanumeric()).unwrap_or(chars.len());
            out.paint(index, end, Tone::Number);
            index = end;
            continue;
        }
        if c.is_ascii_digit() && (index == 0 || !is_word(chars[index - 1]) && chars[index - 1] != '-') {
            let end = (index..chars.len()).find(|&i| !(chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '%')).unwrap_or(chars.len());
            out.paint(index, end, Tone::Number);
            index = end;
            continue;
        }
        if c == '@' {
            let end = (index + 1..chars.len()).find(|&i| !(is_word(chars[i]) || chars[i] == '-')).unwrap_or(chars.len());
            out.paint(index, end, Tone::Keyword);
            index = end;
            continue;
        }
        if is_word(c) || c == '-' {
            let end = (index..chars.len()).find(|&i| !(is_word(chars[i]) || chars[i] == '-')).unwrap_or(chars.len());
            // A property: a name followed by a colon, then a value and `;` or the line's end.
            let next = chars[end..].iter().position(|c| !c.is_whitespace()).map(|p| chars[end + p]);
            let rest: String = chars[end..].iter().collect();
            if next == Some(':') && (rest.contains(';') || !rest.contains('{')) {
                out.paint(index, end, Tone::Kind);
            }
            index = end;
            continue;
        }
        if matches!(c, '{' | '}' | ':' | ';' | ',') {
            out.paint(index, index + 1, Tone::Punct);
        }
        index += 1;
    }
}

/// Each column takes the next colour, so a row reads across.
fn scan_csv(chars: &[char], out: &mut Painter) {
    const TONES: [Tone; 5] = [Tone::Text, Tone::Kind, Tone::Str, Tone::Keyword, Tone::Number];
    let separator = if chars.contains(&'\t') { '\t' } else if chars.iter().filter(|c| **c == ';').count() > chars.iter().filter(|c| **c == ',').count() { ';' } else { ',' };
    let (mut column, mut start, mut quoted) = (0usize, 0usize, false);
    for (index, c) in chars.iter().enumerate() {
        if *c == '"' {
            quoted = !quoted;
        } else if *c == separator && !quoted {
            out.paint(start, index, TONES[column % TONES.len()]);
            out.paint(index, index + 1, Tone::Punct);
            column += 1;
            start = index + 1;
        }
    }
    out.paint(start, chars.len(), TONES[column % TONES.len()]);
}

fn scan_log(chars: &[char], out: &mut Painter) {
    // A timestamp at the start stands back.
    let stamp = chars.iter().take_while(|c| c.is_ascii_digit() || matches!(c, '-' | ':' | '.' | '/' | ' ' | 'T' | 'Z' | ',' | '+' | '[')).count();
    let stamp = chars[..stamp].iter().rposition(|c| c.is_ascii_digit()).map_or(0, |i| i + 1);
    if stamp >= 6 {
        out.paint(0, stamp, Tone::Comment);
    }
    let mut index = stamp;
    while index < chars.len() {
        if !is_word(chars[index]) {
            index += 1;
            continue;
        }
        let end = (index..chars.len()).find(|&i| !is_word(chars[i])).unwrap_or(chars.len());
        let word: String = chars[index..end].iter().collect::<String>().to_ascii_uppercase();
        let tone = match word.as_str() {
            "ERROR" | "ERR" | "FATAL" | "CRITICAL" | "CRIT" | "FAIL" | "FAILED" | "PANIC" | "EXCEPTION" => Some(Tone::Error),
            "WARN" | "WARNING" => Some(Tone::Warning),
            "INFO" | "NOTICE" => Some(Tone::Kind),
            "DEBUG" | "TRACE" | "VERBOSE" => Some(Tone::Comment),
            _ => None,
        };
        if let Some(tone) = tone {
            out.paint(index, end, tone);
        }
        index = end;
    }
    scan_quoted(chars, stamp, out);
}

fn scan_quoted(chars: &[char], from: usize, out: &mut Painter) {
    let mut index = from;
    while index < chars.len() {
        if chars[index] == '"' {
            if let Some(end) = string_end(chars, index + 1, '"', false, true) {
                out.paint(index, end, Tone::Str);
                index = end;
                continue;
            }
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tone at each character, as one letter: t text, k keyword, s string, c comment, n number,
    /// y kind, p punctuation, e error, w warning.
    fn tones(language: Language, text: &str) -> Vec<String> {
        highlight(language, text)
            .iter()
            .zip(text.split('\n'))
            .map(|(line, source)| {
                let units: Vec<u16> = source.encode_utf16().collect();
                let mut out = String::new();
                for run in &line.runs {
                    let letter = match run.look.tone {
                        Tone::Keyword => 'k',
                        Tone::Str => 's',
                        Tone::Comment => 'c',
                        Tone::Number => 'n',
                        Tone::Kind => 'y',
                        Tone::Punct => 'p',
                        Tone::Error => 'e',
                        Tone::Warning => 'w',
                        _ => 't',
                    };
                    for _ in run.start..run.end {
                        out.push(letter);
                    }
                }
                assert_eq!(out.len(), units.len(), "runs cover the line: {source:?}");
                out
            })
            .collect()
    }

    #[test]
    fn languages_come_from_names() {
        assert_eq!(Language::for_name(r"C:\x\notes.MD"), Language::Markdown);
        assert_eq!(Language::for_name("config.yml"), Language::Yaml);
        assert_eq!(Language::for_name("a.tsx"), Language::JavaScript);
        assert_eq!(Language::for_name("Makefile"), Language::Shell);
        assert_eq!(Language::for_name("README"), Language::Plain);
        assert_eq!(Language::for_name("app.log"), Language::Log);
    }

    #[test]
    fn rust_keywords_strings_comments() {
        let t = tones(Language::Rust, "let s = \"hi\"; // done");
        assert_eq!(t[0], "kkktttttssssptccccccc");
    }

    #[test]
    fn block_comments_carry_across_lines() {
        let t = tones(Language::C, "a /* one\ntwo */ b");
        assert_eq!(t[0], "ttcccccc");
        assert_eq!(t[1], "cccccctt");
    }

    #[test]
    fn raw_strings_carry_until_their_own_end() {
        // Every character of a line in the string's colour, or none of it.
        let strings = |language, text: &str| -> Vec<Option<bool>> {
            highlight(language, text)
                .iter()
                .map(|line| {
                    let string = |run: &Run| run.look.tone == Tone::Str;
                    if line.runs.iter().all(string) { Some(true) } else if line.runs.iter().any(string) { None } else { Some(false) }
                })
                .collect()
        };
        let (all, some, none) = (Some(true), None, Some(false));
        assert_eq!(strings(Language::Rust, "let a = r#\"one\nlet \"x\" \\\nend\"#;\nlet b = 1;"), [some, all, some, none]);
        assert_eq!(strings(Language::Rust, "br##\"\n\"# not yet\n\"##\nlet r = 1;"), [all, all, all, none]);
        assert_eq!(strings(Language::CSharp, "var a = @\"one\nsay \"\"hi\"\" c:\\\nend\";\nvar b = 1;"), [some, all, some, none]);
        assert_eq!(strings(Language::CSharp, "var a = $\"\"\"\"\n\"\"\" int x\n\"\"\"\";\nint b = 1;"), [some, all, some, none]);
        assert_eq!(strings(Language::C, "auto a = R\"sql(\nint x)\"\n)sql\";\nint b = 1;"), [some, all, some, none]);
        assert_eq!(strings(Language::Go, "a := `one \\`\nvar b = 1"), [some, none]);
        // Names that only look like the start of one.
        assert_eq!(strings(Language::Rust, "let r = br + r#type;\nfor x in y {}"), [none, none]);
        assert_eq!(strings(Language::CSharp, "var s = $\"{a}\";\nint @class = 1;"), [some, none]);
    }

    #[test]
    fn python_triple_strings_carry() {
        let t = tones(Language::Python, "x = \"\"\"a\nb\"\"\" # c");
        assert_eq!(t[0], "ttttssss");
        assert_eq!(t[1], "sssstccc");
    }

    #[test]
    fn json_keys_differ_from_values() {
        let t = tones(Language::Json, "{\"a\": \"b\", \"n\": 12, \"x\": true}");
        assert_eq!(t[0], "pyyypt" .to_string() + "sssptyyypt" + "nnptyyypt" + "nnnnp");
    }

    #[test]
    fn yaml_keys_and_comments() {
        let t = tones(Language::Yaml, "name: app # x\n- 3");
        assert_eq!(t[0], "yyyypttttttcc".replace("ttttttcc", "tttttccc"));
        assert_eq!(t[1], "ptn");
    }

    #[test]
    fn ini_sections_and_keys() {
        let t = tones(Language::Ini, "[core]\nkey = 1 ; note");
        assert_eq!(t[0], "yyyyyy");
        assert_eq!(t[1], "kkkkptntcccccc");
    }

    #[test]
    fn xml_tags_attributes_and_comments_across_lines() {
        let t = tones(Language::Xml, "<a href=\"x\">hi</a><!-- c\nd -->");
        assert_eq!(t[0], "pytkkkktssspttppypcccccc");
        assert_eq!(t[1], "ccccc");
    }

    #[test]
    fn logs_mark_levels() {
        let t = tones(Language::Log, "2026-11-20 10:00:01 ERROR boom");
        assert!(t[0].starts_with("ccccccccccccccccccc"));
        assert!(t[0].contains("eeeee"));
    }

    #[test]
    fn csv_columns_cycle_and_respect_quotes() {
        let t = tones(Language::Csv, "a,\"b,c\",d");
        assert_eq!(t[0], "tpyyyyypsss".replace("sss", "s"));
    }

    #[test]
    fn wide_characters_count_two_units() {
        let t = tones(Language::Rust, "\"🎉\"");
        assert_eq!(t[0], "ssss");
    }

    #[test]
    fn very_long_lines_stay_plain() {
        let line = "a".repeat(LONGEST_COLOURED_LINE + 1);
        assert_eq!(highlight(Language::Json, &line)[0].runs.len(), 1);
    }
}
