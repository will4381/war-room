use std::{cell::Cell, fmt::Write as _, time::Instant};

use gpui::{
    Context, KeyDownEvent, KeyUpEvent, Keystroke, Render, TestAppContext, VisualTestContext,
    Window, div, prelude::*, px,
};

use super::{
    Reader,
    highlight::highlight,
    links::opens,
    parse::{Block, Inline, parse},
};

/// The structure of a document, without its styles.
fn outline(blocks: &[std::rc::Rc<Block>]) -> String {
    let mut out = String::new();
    for block in blocks {
        match &**block {
            Block::Heading(level, text) => write!(out, "h{level}({})", text.text),
            Block::Paragraph(text) => write!(out, "p({})", text.text),
            Block::Code(code) => write!(out, "code:{}({})", code.language, code.text),
            Block::List(start, items) => {
                let items: Vec<_> = items
                    .iter()
                    .map(|item| format!("{:?}:{}", item.checked, outline(&item.blocks)))
                    .collect();
                write!(out, "list:{start:?}[{}]", items.join(","))
            }
            Block::Quote(kind, blocks) => write!(out, "quote:{kind:?}[{}]", outline(blocks)),
            Block::Footnote(label, blocks) => write!(out, "note:{label}[{}]", outline(blocks)),
            Block::Table(_, rows) => {
                let rows = rows.iter().map(|row| {
                    let cells: Vec<_> = row.iter().map(|cell| cell.text.to_string()).collect();
                    cells.join("|")
                });
                write!(out, "table({})", rows.collect::<Vec<_>>().join("/"))
            }
            Block::Rule => write!(out, "rule"),
        }
        .unwrap();
    }
    out
}

fn check(markdown: &str, expected: &str) {
    assert_eq!(outline(&parse(markdown)), expected, "{markdown:?}");
}

fn inline(markdown: &str) -> Inline {
    let mut blocks = parse(markdown);
    let block = std::rc::Rc::try_unwrap(blocks.swap_remove(0)).unwrap();
    match block {
        Block::Paragraph(text) => std::rc::Rc::try_unwrap(text).unwrap(),
        other => panic!("not a paragraph: {other:?}"),
    }
}

#[test]
fn blocks_keep_their_structure() {
    check("# A *b*\n\ntext\nmore\n\n---", "h1(A b)p(text more)rule");
    check(
        "```rust ignore\n\tfn a() {}\n\n```",
        "code:rust(\tfn a() {})",
    );
    check(
        "- a\n  - b\n- c",
        "list:None[None:p(a)list:None[None:p(b)],None:p(c)]",
    );
    check("3. a\n\n   b", "list:Some(3)[None:p(a)p(b)]");
    check(
        "- [x] a\n- [ ] b",
        "list:None[Some(true):p(a),Some(false):p(b)]",
    );
    check("| a | b |\n|---|--:|\n| 1 | `2` |", "table(a|b/1|2)");
    check("> [!WARNING]\n> a", "quote:Some(Warning)[p(a)]");
    check("a[^1]\n\n[^1]: b", "p(a[1])note:1[p(b)]");
    check("---\ntitle: x\n---\n\na", "code:yaml(title: x)p(a)");
    check("", "");
}

#[test]
fn inline_styles_cover_the_right_text() {
    let text = inline("é **b *c*** `d` ~~e~~");
    let styled: Vec<_> = text
        .highlights
        .iter()
        .map(|(r, _)| &text.text[r.clone()])
        .collect();
    assert_eq!(styled, ["b ", "c", "d", "e"]);
    assert!(
        text.highlights[1].1.font_style.is_some() && text.highlights[1].1.font_weight.is_some()
    );
}

#[test]
fn only_web_and_mail_links_open() {
    let text = inline("[a](https://x.dev) [b][r] <me@x.dev>\n\n[r]: HTTP://y.dev");
    let links: Vec<_> = text
        .links
        .iter()
        .map(|(r, url)| (&text.text[r.clone()], &**url))
        .collect();
    let mail = ("me@x.dev", "mailto:me@x.dev");
    assert_eq!(links, [("a", "https://x.dev"), ("b", "HTTP://y.dev"), mail]);

    for url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "./a.md",
        "x-apple:1",
        "https://a\nb",
    ] {
        assert!(!opens(url), "{url}");
    }
    let text = inline("[safe](file:///etc/passwd)");
    assert!(text.links.is_empty());
    assert_eq!(&*text.text, "safe (file:///etc/passwd)");
}

#[test]
fn thread_references_keep_the_label_and_never_launch_another_app() {
    let url = "t3-thread://v2/94a7908e-f4d2-431d-a10d-55cd55b54246/mcp:launch:abc123";
    assert!(!opens(url));
    for text in [
        format!("Workstream · Agent latency (p95) ({url})"),
        format!("Workstream · [Agent latency (p95)]({url})"),
        format!("Workstream · **Agent latency (p95)** ({url})"),
    ] {
        let body = inline(&format!("{text}. See #8."));
        assert_eq!(
            body.text.as_ref(),
            "Workstream · Agent latency (p95). See #8."
        );
        assert_eq!(body.links.len(), 1);
        assert_eq!(&body.text[body.links[0].0.clone()], "#8");
    }
    for text in [
        url.to_owned(),
        format!("<{url}>"),
        format!("[{url}]({url})"),
    ] {
        let body = inline(&text);
        assert_eq!(body.text.as_ref(), "T3 thread");
        assert!(body.links.is_empty());
    }
    check(
        &format!("See {url}, then {url}."),
        "p(See T3 thread, then T3 thread.)",
    );
    check(&format!("`{url}`"), &format!("p({url})"));
    check(&format!("```\n{url}\n```"), &format!("code:({url})"));
    let web = format!("https://example.com/?next={url}");
    assert_eq!(inline(&web).links[0].1.as_ref(), web);
}

#[test]
fn pasted_links_have_short_labels_and_keep_their_actual_destination() {
    for (url, label) in [
        ("warroom://example.org/myteam/task/12", "Task #12"),
        (
            "https://github.com/example/room/pull/17",
            "PR example/room#17",
        ),
    ] {
        for source in [
            url.to_owned(),
            format!("<{url}>"),
            format!("[{url}]({url})"),
        ] {
            let text = inline(&source);
            assert_eq!(text.text.as_ref(), label);
            assert_eq!(text.links, vec![(0..label.len(), url.into())]);
        }
        assert_eq!(
            inline(&format!("[my label]({url})")).text.as_ref(),
            "my label"
        );
    }
    let text = inline(
        "See **#12** or https://github.com/lo/room/pull/88, org/notes#23 and (https://example.org/a_(b)).",
    );
    let links = text
        .links
        .iter()
        .map(|(range, url)| (&text.text[range.clone()], url.as_ref()))
        .collect::<Vec<_>>();
    assert_eq!(
        links,
        [
            ("#12", "#12"),
            ("PR lo/room#88", "https://github.com/lo/room/pull/88"),
            ("org/notes#23", "https://github.com/org/notes/issues/23"),
            ("https://example.org/a_(b)", "https://example.org/a_(b)"),
        ]
    );
    assert!(text.highlights.iter().all(|(_, s)| s.underline.is_some()));
    let text = inline(
        "💡 warroom://example.org/myteam/task/12/revision/2. [tests](https://github.com/example/tests/pull/1)",
    );
    assert_eq!(&*text.text, "💡 Task #12 · revision 2. tests");
    assert_eq!(text.links.len(), 2);
    assert_eq!(
        &*text.links[0].1,
        "warroom://example.org/myteam/task/12/revision/2"
    );
    let link = inline("https://github.com/owner/repo/pull/5#discussion_r123");
    assert_eq!(link.text, link.links[0].1);
    assert_eq!(
        inline("www.example.com github.com/org/notes/pull/6")
            .links
            .len(),
        2
    );
}

#[test]
fn autolinks_leave_code_and_unsafe_targets_alone() {
    let text = inline(
        "Use `#12 https://example.org` A#45 #27a #0 #10001 #1234567 or https://me:pass@example.org/",
    );
    assert!(text.links.is_empty(), "{text:?}");
    let text = inline("[#22 / https://example.org](https://example.com)");
    assert_eq!(text.links.len(), 1);
    assert_eq!(&*text.links[0].1, "https://example.com");
    for url in [
        "warroom://evil/x/create/1",
        "https:///etc/passwd",
        "https://a:b@x.dev",
        "mailto:a%0D%0Ab@example.org",
        "warroom://x/w/task/1?body=hello",
    ] {
        assert!(!opens(url), "{url}");
    }
    let many = inline(&"#15 ".repeat(1000));
    assert_eq!(many.links.len(), super::links::MAX_LINKS);
    assert_eq!(many.text.matches("#15").count(), 1000);
}

#[test]
fn html_images_and_hidden_characters_are_inert() {
    check("<script>a()</script>", "p(<script>a()</script>)");
    check("a<br>b <b>c</b>", "p(a\nb <b>c</b>)");
    check("a\u{202e}b", "p(ab)");
    let text = inline("![alt](https://x.dev/a.png)");
    assert_eq!((&*text.text, text.links.len()), ("Image: alt", 1));
    let text = inline("[![alt](https://img.dev/a.png)](https://x.dev)");
    assert_eq!((text.links.len(), &*text.links[0].1), (1, "https://x.dev"));
}

#[test]
fn hostile_nesting_is_flattened() {
    for unit in ["> ", "- ", "1. "] {
        let blocks = parse(&format!("{}deep\n\nafter", unit.repeat(5000)));
        assert!(outline(&blocks).contains("deep") && outline(&blocks).contains("after"));
    }
    parse(&"*a **b ".repeat(5000));
    parse(&"[".repeat(20000));
}

#[test]
fn highlighting_covers_known_languages_only() {
    let code = "// é\nlet a = \"b\";\n";
    for language in ["rust", "ts", "toml", "sh", "json", "diff", "python"] {
        let ranges = highlight(code, language);
        assert_eq!(
            ranges.last().map(|(range, _)| range.end),
            Some(code.len()),
            "{language}"
        );
        for (range, _) in ranges {
            assert!(code.is_char_boundary(range.start) && code.is_char_boundary(range.end));
        }
    }
    assert!(highlight(code, "").is_empty() && highlight(code, "nonsense").is_empty());
    assert!(highlight(&"x".repeat(5000), "rust").is_empty());
}

struct Page(Reader, Cell<usize>);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.1.set(self.1.get() + 1);
        div().w(px(600.)).child(self.0.render())
    }
}

/// Clicks from the keyboard happen when the key is released.
fn press_enter(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
}

const SAMPLE: &str = include_str!("sample.md");

#[gpui::test]
fn a_document_draws_copies_and_opens_links(cx: &mut TestAppContext) {
    let reader = Reader::parse(SAMPLE);
    assert_eq!(reader.source(), SAMPLE);
    let (page, cx) = cx.add_window_view(|_, _| Page(reader, Cell::new(0)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // The first tab stop is the first link, the last one a Copy button.
    cx.update(|window, cx| window.focus_next(cx));
    press_enter(cx);
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/spec"));
    cx.update(|window, cx| {
        window.blur(cx);
        window.focus_prev(cx);
    });
    press_enter(cx);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|code| code.starts_with("- let old")));

    cx.update(|window, _| {
        let tree = window.debug_a11y_tree_json().unwrap_or_default();
        for role in [
            "Heading",
            "List",
            "Table",
            "ColumnHeader",
            "Link",
            "Button",
            "Code",
        ] {
            assert!(tree.contains(&format!("\"{role}\"")), "{role} is missing");
        }
    });
    // "Copied" goes back to "Copy" once, then nothing draws.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    let draws = cx.read_entity(&page, |page, _| page.1.get());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(cx.read_entity(&page, |page, _| page.1.get()), draws);
}

/// `cargo test -p war-desktop --release -- --ignored --nocapture parsing_time`
#[test]
#[ignore = "a measurement"]
fn parsing_time() {
    let markdown = SAMPLE.repeat(256 * 1024 / SAMPLE.len());
    let start = Instant::now();
    let reader = Reader::parse(&markdown);
    println!(
        "{} KiB, {} blocks: {:?}",
        markdown.len() / 1024,
        reader.len(),
        start.elapsed()
    );
}
