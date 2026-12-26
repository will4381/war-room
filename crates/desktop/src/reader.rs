//! Native Markdown for long-form reading. See `docs/controls.md`.
//!
//! `parse` turns the source into a tree of blocks and `view` draws it. The source is untrusted: HTML is
//! shown as text, nothing is fetched, and only validated web, mail and War Room links open.

mod highlight;
mod links;
mod parse;
pub(crate) use links::{activate, task_number};
pub(crate) use parse::events;
#[cfg(test)]
mod tests;
mod view;

use std::rc::Rc;

use gpui::{IntoElement, ParentElement as _, SharedString, Styled as _, div};
use parse::Block;

/// A parsed document. Cloning is cheap.
#[derive(Clone)]
pub struct Reader {
    source: SharedString,
    blocks: Rc<[Rc<Block>]>,
}

impl Reader {
    /// Code is highlighted when it is first drawn, so this stays fast for long documents.
    pub fn parse(markdown: &str) -> Self {
        Self {
            source: SharedString::new(markdown),
            blocks: parse::parse(markdown).into(),
        }
    }

    /// The Markdown it was parsed from, for a "Copy as Markdown" action.
    pub fn source(&self) -> &SharedString {
        &self.source
    }

    /// The number of top-level blocks.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// One top-level block with the space above it, for a virtualized `gpui::list`.
    /// Text color is inherited, as it is for `render`.
    pub fn block(&self, ix: usize) -> impl IntoElement + use<> {
        view::spaced(&self.blocks, ix, false)
    }

    /// The whole document. It fills the width and takes the height it needs.
    pub fn render(&self) -> impl IntoElement + use<> {
        div()
            .w_full()
            .min_w_0()
            .children((0..self.len()).map(|ix| self.block(ix)))
    }
}
