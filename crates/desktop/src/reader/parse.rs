//! Markdown source to a tree of blocks.

use std::{cell::OnceCell, ops::Range, rc::Rc};

use gpui::{
    FontStyle, FontWeight, HighlightStyle, SharedString, StrikethroughStyle, UnderlineStyle, px,
};
pub use pulldown_cmark::{Alignment, BlockQuoteKind};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use war_ui::color;

use super::links::{self, opens};
use crate::input::is_unsafe;

/// Deeper quotes and lists join their parent, so hostile nesting cannot overflow the stack.
const MAX_DEPTH: usize = 12;

pub type Highlights = Vec<(Range<usize>, HighlightStyle)>;

/// A run of text with its styles and links, both sorted and not overlapping.
#[derive(Debug, Default)]
pub struct Inline {
    pub text: SharedString,
    pub highlights: Highlights,
    pub links: Vec<(Range<usize>, SharedString)>,
    /// The longest line in rems, for a table cell. Filled when the table is first drawn.
    pub width: OnceCell<f32>,
}

#[derive(Debug)]
pub struct Code {
    pub language: SharedString,
    pub text: SharedString,
    /// Filled when the block is first drawn.
    pub highlights: OnceCell<Highlights>,
}

#[derive(Debug)]
pub struct Item {
    pub checked: Option<bool>,
    pub blocks: Vec<Rc<Block>>,
}

#[derive(Debug)]
pub enum Block {
    Heading(usize, Rc<Inline>),
    Paragraph(Rc<Inline>),
    Code(Rc<Code>),
    /// The first number, if the list is ordered.
    List(Option<u64>, Vec<Item>),
    Quote(Option<BlockQuoteKind>, Vec<Rc<Block>>),
    Footnote(SharedString, Vec<Rc<Block>>),
    /// The first row is the header.
    Table(Vec<Alignment>, Vec<Vec<Rc<Inline>>>),
    Rule,
}

/// The full reader and one-line excerpts share the same Markdown dialect and
/// presentation of local thread references. Leave examples in code alone.
pub(crate) fn events(markdown: &str) -> impl Iterator<Item = Event<'_>> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut literal = false;
    pulldown_cmark::TextMergeStream::new(Parser::new_ext(markdown, options)).map(
        move |mut event| {
            match &mut event {
                Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_)) => literal = true,
                Event::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => literal = false,
                Event::Text(text) if !literal => {
                    if let Some(label) = links::thread_text(text) {
                        *text = label.into();
                    }
                }
                _ => {}
            }
            event
        },
    )
}

pub fn parse(markdown: &str) -> Vec<Rc<Block>> {
    let mut builder = Builder::default();
    builder.stack.push(Frame::default());
    for event in events(markdown) {
        builder.event(event);
    }
    builder.flush();
    // The parser closes everything it opens, so only the root is left.
    builder.stack.swap_remove(0).blocks
}

#[derive(Default)]
enum Kind {
    #[default]
    Root,
    Item,
    List(Option<u64>),
    Quote(Option<BlockQuoteKind>),
    Footnote(SharedString),
}

/// An open container and what it holds so far.
#[derive(Default)]
struct Frame {
    kind: Kind,
    checked: Option<bool>,
    items: Vec<Item>,
    blocks: Vec<Rc<Block>>,
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    /// Containers open beyond `MAX_DEPTH`.
    too_deep: usize,

    text: String,
    highlights: Highlights,
    links: Vec<(Range<usize>, SharedString)>,
    bold: usize,
    italic: usize,
    strike: usize,
    /// Open links and images: where the text starts, and the address.
    targets: Vec<(usize, String)>,

    /// The language of the open code block.
    code: Option<SharedString>,
    table: Vec<Vec<Rc<Inline>>>,
    aligns: Vec<Alignment>,
}

impl Builder {
    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) if self.code.is_none() && self.targets.is_empty() => {
                self.prose(&text)
            }
            Event::Text(text) => {
                // Angle brackets and Markdown links with a URL as their entire
                // label should read like the same URL pasted into a paragraph.
                let label = self
                    .targets
                    .last()
                    .filter(|(start, url)| *start == self.text.len() && url == text.as_ref())
                    .and_then(|(_, url)| links::label(url));
                self.push(label.as_deref().unwrap_or(&text), false);
            }
            Event::Code(text) => self.push(&text, true),
            // Shown as written, never interpreted. Line breaks are the one exception.
            Event::Html(html) | Event::InlineHtml(html) => {
                let is_break = matches!(html.trim(), "<br>" | "<br/>" | "<br />");
                self.push(if is_break { "\n" } else { &html }, false)
            }
            Event::SoftBreak => self.push(" ", false),
            Event::HardBreak => self.push("\n", false),
            Event::Rule => {
                self.flush();
                self.add(Block::Rule);
            }
            Event::TaskListMarker(checked) => self.top().checked = Some(checked),
            Event::FootnoteReference(label) => self.push(&format!("[{label}]"), false),
            Event::InlineMath(text) | Event::DisplayMath(text) => self.push(&text, true),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Strong => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                let scheme = if link_type == LinkType::Email {
                    "mailto:"
                } else {
                    ""
                };
                self.targets
                    .push((self.text.len(), format!("{scheme}{dest_url}")));
            }
            Tag::Image { dest_url, .. } => {
                self.targets.push((self.text.len(), dest_url.to_string()));
                self.push("Image: ", false);
            }
            // The cells carry the content.
            Tag::TableHead | Tag::TableRow => self.table.push(Vec::new()),
            Tag::TableCell => {}
            _ => {
                // A tight list item holds text with no paragraph around it.
                self.flush();
                match tag {
                    Tag::CodeBlock(kind) => {
                        self.code = Some(match kind {
                            CodeBlockKind::Fenced(info) => {
                                let end = info.find([' ', ',', '{']).unwrap_or(info.len());
                                visible(&info[..end]).into()
                            }
                            CodeBlockKind::Indented => SharedString::default(),
                        })
                    }
                    Tag::MetadataBlock(_) => self.code = Some("yaml".into()),
                    Tag::Table(aligns) => self.aligns = aligns,
                    Tag::List(_) | Tag::Item | Tag::BlockQuote(_) | Tag::FootnoteDefinition(_) => {
                        if self.too_deep > 0 || self.stack.len() > MAX_DEPTH {
                            self.too_deep += 1;
                        } else {
                            self.stack.push(Frame {
                                kind: match tag {
                                    Tag::List(start) => Kind::List(start),
                                    Tag::BlockQuote(kind) => Kind::Quote(kind),
                                    Tag::FootnoteDefinition(label) => {
                                        Kind::Footnote(visible(&label).into())
                                    }
                                    _ => Kind::Item,
                                },
                                ..Frame::default()
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Strong => self.bold -= 1,
            TagEnd::Emphasis => self.italic -= 1,
            TagEnd::Strikethrough => self.strike -= 1,
            TagEnd::Link | TagEnd::Image => self.end_link(),
            TagEnd::Heading(level) => {
                let text = self.take();
                self.add(Block::Heading(level as usize, text));
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                let text = std::mem::take(&mut self.text);
                self.highlights.clear();
                let code = Code {
                    language: self.code.take().unwrap_or_default(),
                    text: text.trim_end_matches('\n').to_owned().into(),
                    highlights: OnceCell::new(),
                };
                self.add(Block::Code(Rc::new(code)));
            }
            TagEnd::TableCell => {
                let cell = self.take();
                if let Some(row) = self.table.last_mut() {
                    row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {}
            TagEnd::Table => {
                let table = Block::Table(
                    std::mem::take(&mut self.aligns),
                    std::mem::take(&mut self.table),
                );
                self.add(table);
            }
            TagEnd::List(_) | TagEnd::Item | TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition => {
                self.flush();
                if self.too_deep > 0 {
                    self.too_deep -= 1;
                } else if let Some(frame) = self.stack.pop() {
                    self.close(frame);
                }
            }
            _ => self.flush(),
        }
    }

    fn close(&mut self, mut frame: Frame) {
        match frame.kind {
            Kind::Root => {}
            Kind::Item => self.top().items.push(Item {
                checked: frame.checked,
                blocks: frame.blocks,
            }),
            Kind::List(start) => {
                // Items beyond the depth limit left their blocks here.
                if !frame.blocks.is_empty() {
                    frame.items.push(Item {
                        checked: None,
                        blocks: frame.blocks,
                    });
                }
                self.add(Block::List(start, frame.items));
            }
            Kind::Quote(kind) => self.add(Block::Quote(kind, frame.blocks)),
            Kind::Footnote(label) => self.add(Block::Footnote(label, frame.blocks)),
        }
    }

    fn prose(&mut self, text: &str) {
        let mut offset = 0;
        for (at, shown, href) in
            links::references(text).take(links::MAX_LINKS.saturating_sub(self.links.len()))
        {
            self.push(&text[offset..at], false);
            self.targets.push((self.text.len(), href.to_string()));
            // A written owner/repo#N already has the desired label.
            let label = links::label(&href);
            self.push(label.as_deref().unwrap_or(shown), false);
            self.end_link();
            offset = at + shown.len();
        }
        self.push(&text[offset..], false);
    }

    fn end_link(&mut self) {
        let Some((start, url)) = self.targets.pop() else {
            return;
        };
        // An image inside a link: the outer link wins, since links cannot overlap.
        if !self.targets.is_empty() {
            return;
        }
        if links::is_thread(&url) {
            // The link label is the useful part. Don't append the local ID.
            return;
        }
        if !opens(&url) {
            // It cannot be opened from here, so say where it pointed.
            return self.push(&format!(" ({url})"), false);
        }
        let end = self.text.len();
        if start < end {
            self.links.push((start..end, url.into()));
        }
    }

    fn push(&mut self, text: &str, code: bool) {
        let start = self.text.len();
        if self.code.is_some() {
            self.text += &visible(text);
            return;
        }
        self.text += &visible(text);
        let line = |color| UnderlineStyle {
            thickness: px(1.),
            color: Some(color),
            wavy: false,
        };
        let linked = self.targets.first().is_some_and(|(_, url)| opens(url));
        let style = HighlightStyle {
            color: linked.then(|| color::LINK.into()),
            font_weight: (self.bold > 0).then_some(FontWeight::SEMIBOLD),
            font_style: (self.italic > 0).then_some(FontStyle::Italic),
            background_color: code.then(|| color::FRAME.into()),
            underline: linked.then(|| line(color::LINK.into())),
            strikethrough: (self.strike > 0).then(|| StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
            fade_out: None,
        };
        let end = self.text.len();
        if start == end || style == HighlightStyle::default() {
            return;
        }
        match self.highlights.last_mut() {
            Some((range, last)) if *last == style && range.end == start => range.end = end,
            _ => self.highlights.push((start..end, style)),
        }
    }

    fn take(&mut self) -> Rc<Inline> {
        Rc::new(Inline {
            text: std::mem::take(&mut self.text).into(),
            highlights: std::mem::take(&mut self.highlights),
            links: std::mem::take(&mut self.links),
            width: OnceCell::new(),
        })
    }

    /// Ends the open paragraph, if there is one.
    fn flush(&mut self) {
        // HTML blocks end with a line break of their own.
        self.text.truncate(self.text.trim_end().len());
        let end = self.text.len();
        self.highlights.retain_mut(|(range, _)| {
            range.end = range.end.min(end);
            range.start < range.end
        });
        self.links.retain_mut(|(range, _)| {
            range.end = range.end.min(end);
            range.start < range.end
        });
        if !self.text.is_empty() {
            let text = self.take();
            self.add(Block::Paragraph(text));
        }
    }

    fn top(&mut self) -> &mut Frame {
        self.stack
            .last_mut()
            .expect("the root frame is never popped")
    }

    fn add(&mut self, block: Block) {
        self.top().blocks.push(Rc::new(block));
    }
}

fn visible(text: &str) -> String {
    text.replace(is_unsafe, "")
}
