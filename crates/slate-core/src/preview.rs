//! A document as a page to read: Markdown turned into HTML, and the page around it.

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use std::collections::HashMap;

/// The colours a preview page takes from the theme, as CSS values such as `#171717`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub dark: bool,
    pub background: String,
    /// Body text.
    pub text: String,
    /// Headings and bold.
    pub strong: String,
    pub muted: String,
    pub divider: String,
    pub edge: String,
    pub accent: String,
    /// Behind a word of code.
    pub code: String,
    /// Behind a block of code.
    pub card: String,
    pub selection: String,
}

/// What a Markdown page may load: pictures, sound and film from anywhere, its own styles, and
/// the page's font. No scripts at all, whatever the document has in it.
pub const MARKDOWN_POLICY: &str = "default-src 'none'; img-src * data: blob:; media-src * data: blob:; style-src 'unsafe-inline'; font-src 'self' data:; base-uri 'none'; form-action 'none'";

/// What a web page may load until its file is allowed more: its styles, pictures, sound, film and
/// fonts, from the files beside it. No scripts, no internet, no pages inside it and no forms.
pub const PAGE_POLICY: &str = "default-src 'none'; img-src 'self' data: blob:; media-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; base-uri 'self'; form-action 'none'";

/// Whether a web page looks like it wants what [`PAGE_POLICY`] keeps from it. It's only for
/// deciding whether to offer it, so a guess will do.
pub fn wants_more(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    if ["<script", "<iframe", "<frame", "javascript:"].iter().any(|sign| text.contains(sign)) {
        return true;
    }
    // What the page runs when something happens: ` onclick="`.
    let handler = text.match_indices(" on").any(|(at, _)| {
        let rest = text[at + 3..].trim_start_matches(|c: char| c.is_ascii_lowercase());
        rest.len() + 3 < text.len() - at && rest.trim_start().strip_prefix('=').is_some_and(|value| value.trim_start().starts_with(['"', '\'']))
    });
    // Something from the internet that loads by itself. A link that waits for a click doesn't.
    handler
        || text.match_indices("//").any(|(at, _)| {
            let before = text[..at].trim_end_matches("https:").trim_end_matches("http:").trim_end().trim_end_matches(['"', '\'']).trim_end();
            if before.ends_with("url(") || before.ends_with("@import") {
                return true;
            }
            let Some(before) = before.strip_suffix('=').map(str::trim_end) else { return false };
            let tag = before.rfind('<').map_or("", |open| &before[open + 1..]);
            ["src", "srcset", "poster"].iter().any(|name| before.ends_with(name)) || (before.ends_with("href") && ["link", "image", "use"].iter().any(|name| tag.starts_with(name)))
        })
}

/// Markdown as the HTML that goes inside the page: tables, task lists, strikethrough and
/// footnotes included, with headings given ids so links within the page work.
///
/// Each paragraph, heading, list item, code block and table row starts with an empty
/// `<span data-l="N">`, N being the line of the text it came from, counted from 0. That's how
/// the page and the text are scrolled to the same place.
pub fn markdown_body(text: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut events: Vec<(Event, std::ops::Range<usize>)> = Parser::new_ext(text, options).into_offset_iter().collect();
    // Each heading gets an id made from its words, as GitHub does, unless it brought its own.
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut index = 0;
    while index < events.len() {
        if let Event::Start(Tag::Heading { id: None, .. }) = &events[index].0 {
            let mut words = String::new();
            for (event, _) in &events[index + 1..] {
                match event {
                    Event::End(TagEnd::Heading(_)) => break,
                    Event::Text(part) | Event::Code(part) => words.push_str(part),
                    _ => {}
                }
            }
            let mut slug = slug(&words);
            let count = used.entry(slug.clone()).or_insert(0);
            if *count > 0 {
                slug = format!("{slug}-{count}");
            }
            *count += 1;
            if let Event::Start(Tag::Heading { id, .. }) = &mut events[index].0 {
                *id = Some(CowStr::from(slug));
            }
        }
        index += 1;
    }
    // Where each line starts, to tell which line a block came from.
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let mut marked = Vec::with_capacity(events.len() + events.len() / 3);
    let mut row = None;
    for (event, range) in events {
        let from = match &event {
            Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item | Tag::CodeBlock(_)) => Some(range.start),
            // A row's mark goes in its first cell: nothing else can sit between a row and its cells.
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                row = Some(range.start);
                None
            }
            Event::Start(Tag::TableCell) => row.take(),
            _ => None,
        };
        marked.push(event);
        if let Some(from) = from {
            let line = starts.partition_point(|&start| start <= from) - 1;
            marked.push(Event::InlineHtml(CowStr::from(format!(r#"<span data-l="{line}"></span>"#))));
        }
    }
    let mut body = String::with_capacity(text.len() * 2);
    html::push_html(&mut body, marked.into_iter());
    body
}

/// A heading's words as an id: lower case, spaces as hyphens, punctuation dropped.
fn slug(words: &str) -> String {
    let mut slug = String::new();
    for c in words.trim().chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else if c == ' ' || c == '-' || c == '_' {
            slug.push(if c == '_' { '_' } else { '-' });
        }
    }
    if slug.is_empty() { "section".to_string() } else { slug }
}

/// The page a Markdown preview lives in. `body` goes inside `#content`, which is what later
/// edits replace. `font_url` is where the page finds Geist.
pub fn markdown_page(body: &str, look: &Look, font_url: &str) -> String {
    let scheme = if look.dark { "dark" } else { "light" };
    let Look { background, text, strong, muted, divider, edge, accent, code, card, selection, .. } = look;
    let policy = MARKDOWN_POLICY;
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="{policy}">
<meta name="color-scheme" content="{scheme}">
<style>
@font-face {{ font-family: "Geist"; src: url("{font_url}") format("truetype"); font-weight: 100 900; }}
:root {{ color-scheme: {scheme}; }}
html {{ background: {background}; }}
body {{ margin: 0; font: 16px/1.65 "Geist", "Segoe UI Variable Text", "Segoe UI", sans-serif; color: {text}; overflow-wrap: break-word; -webkit-font-smoothing: antialiased; }}
#content {{ max-width: 720px; margin: 0 auto; padding: 36px 40px 96px; }}
#content > :first-child {{ margin-top: 0; }}
h1, h2, h3, h4, h5, h6 {{ color: {strong}; font-weight: 600; line-height: 1.25; margin: 1.9em 0 0.6em; letter-spacing: -0.01em; }}
h1 {{ font-size: 30px; letter-spacing: -0.02em; }}
h2 {{ font-size: 22px; }}
h3 {{ font-size: 18px; }}
h4, h5, h6 {{ font-size: 16px; }}
h6 {{ color: {muted}; }}
p, ul, ol, blockquote, pre, table, dl {{ margin: 0 0 1em; }}
a {{ color: {accent}; text-decoration: underline; text-decoration-color: {edge}; text-decoration-thickness: 1px; text-underline-offset: 3px; }}
a:hover {{ text-decoration-color: currentColor; }}
strong, b {{ font-weight: 600; color: {strong}; }}
code, kbd, samp {{ font: 0.875em "Cascadia Mono", Consolas, monospace; background: {code}; border-radius: 5px; padding: 0.15em 0.4em; }}
pre {{ background: {card}; border: 1px solid {edge}; border-radius: 8px; padding: 14px 16px; overflow: auto; line-height: 1.5; }}
pre code {{ background: none; padding: 0; font-size: 13.5px; }}
blockquote {{ border-left: 3px solid {edge}; margin-left: 0; margin-right: 0; padding: 0.1em 0 0.1em 16px; color: {muted}; }}
blockquote > :last-child {{ margin-bottom: 0; }}
hr {{ border: 0; border-top: 1px solid {divider}; margin: 2em 0; }}
table {{ border-collapse: collapse; display: block; overflow-x: auto; font-size: 14.5px; }}
th, td {{ border-bottom: 1px solid {divider}; padding: 8px 28px 8px 0; text-align: left; vertical-align: top; }}
th {{ font-weight: 600; color: {strong}; border-bottom-color: {edge}; }}
img, video {{ max-width: 100%; border-radius: 6px; }}
ul, ol {{ padding-left: 1.5em; }}
li {{ margin: 0.25em 0; }}
li > p {{ margin: 0.4em 0; }}
li:has(> input[type="checkbox"]) {{ list-style: none; margin-left: -1.3em; }}
input[type="checkbox"] {{ accent-color: {accent}; margin: 0 0.5em 0 0; vertical-align: -1px; }}
del {{ color: {muted}; }}
.footnote-definition {{ color: {muted}; font-size: 14px; display: flex; gap: 8px; }}
.footnote-definition p {{ margin: 0 0 0.5em; }}
::selection {{ background: {selection}; }}
::-webkit-scrollbar {{ width: 12px; height: 12px; }}
::-webkit-scrollbar-thumb {{ background: {edge}; border-radius: 6px; border: 3px solid {background}; }}
::-webkit-scrollbar-thumb:hover {{ background: {muted}; }}
::-webkit-scrollbar-corner {{ background: transparent; }}
</style>
</head>
<body>
<article id="content">
{body}
</article>
</body>
</html>
"#
    )
}

/// `text` as a JavaScript string literal, quotes included, safe inside a script.
pub fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_that_wants_more_is_noticed() {
        for page in [
            "<p>a</p><SCRIPT>go()</SCRIPT>",
            "<script src=a.js></script>",
            "<button onclick=\"go()\">Go</button>",
            "<img src=x onerror = 'go()'>",
            "<img src=\"https://a.b/c.png\">",
            "<img src=//a.b/c.png>",
            "<link rel=stylesheet href='https://a.b/c.css'>",
            "<style>@import \"https://a.b/c.css\";</style>",
            "<style>p { background: url( 'http://a.b/c.png' ) }</style>",
            "<iframe src=a.html></iframe>",
        ] {
            assert!(wants_more(page), "{page}");
        }
        for page in [
            "",
            "<p>Plain, based on = \"nothing\"</p>",
            "<a href=\"https://a.b\">A link</a> to https://a.b",
            "<img src=\"a.png\"><link rel=stylesheet href=\"a.css\">",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"><path d=\"M0 0\"/></svg>",
            "\u{e9} on",
        ] {
            assert!(!wants_more(page), "{page}");
        }
    }

    #[test]
    fn headings_get_ids_and_repeats_are_numbered() {
        let body = markdown_body("# How to help\n\n## Steps\n\n## Steps\n");
        assert!(body.contains(r#"<h1 id="how-to-help">"#), "{body}");
        assert!(body.contains(r#"<h2 id="steps">"#), "{body}");
        assert!(body.contains(r#"<h2 id="steps-1">"#), "{body}");
    }

    #[test]
    fn tables_tasks_and_strikethrough_render() {
        let body = markdown_body("| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] todo\n\n~~gone~~\n");
        assert!(body.contains("<table>"), "{body}");
        assert!(body.contains(r#"type="checkbox""#), "{body}");
        assert!(body.contains("<del>gone</del>"), "{body}");
    }

    #[test]
    fn bold_inside_a_list_renders() {
        let body = markdown_body("- Give **one step at a time** and wait.\n");
        assert!(body.contains("<strong>one step at a time</strong>"), "{body}");
    }

    #[test]
    fn blocks_say_which_line_they_came_from() {
        let body = markdown_body("# Title\n\nFirst.\n\n- one\n- two\n\n```\ncode\n```\n\n| a |\n|---|\n| 1 |\n");
        assert!(body.contains(r#"<h1 id="title"><span data-l="0"></span>Title</h1>"#), "{body}");
        assert!(body.contains(r#"<p><span data-l="2"></span>First.</p>"#), "{body}");
        assert!(body.contains(r#"<li><span data-l="4"></span>one</li>"#) && body.contains(r#"<li><span data-l="5"></span>two</li>"#), "{body}");
        assert!(body.contains(r#"<pre><code><span data-l="7"></span>code"#), "{body}");
        assert!(body.contains(r#"<th><span data-l="11"></span>a</th>"#) && body.contains(r#"<td><span data-l="13"></span>1</td>"#), "{body}");
    }

    #[test]
    fn script_strings_cannot_close_their_script() {
        let s = js_string("a</script>\"b\\\n\u{2028}");
        assert_eq!(s, "\"a\\u003c/script>\\\"b\\\\\\n\\u2028\"");
    }

    #[test]
    fn the_page_wraps_the_body() {
        let look = Look {
            dark: true,
            background: "#171717".into(),
            text: "#e3e3e3".into(),
            strong: "#ffffff".into(),
            muted: "#9a9a9a".into(),
            divider: "#262626".into(),
            edge: "#303030".into(),
            accent: "#60cdff".into(),
            code: "#242424".into(),
            card: "#1c1c1c".into(),
            selection: "#264f78".into(),
        };
        let page = markdown_page("<p>hi</p>", &look, "/font.ttf");
        assert!(page.contains(r#"<article id="content">"#) && page.contains("<p>hi</p>"));
        assert!(page.contains("color-scheme: dark") && page.contains(r#"url("/font.ttf")"#));
    }
}
