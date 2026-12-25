//! One expandable preview at a time. No untrusted file is opened by the OS.
//! Preview bytes come from the same authenticated download as Save.

use super::*;
use gpui::{ObjectFit, RenderImage, img};
use image::{ImageDecoder, ImageFormat, ImageReader};
use std::{io::Cursor, sync::Arc};
use war_core::Attachment;

pub(super) struct Preview {
    id: Id,
    content: Option<Content>,
    _loading: Task<()>,
}

enum Content {
    Picture(Arc<RenderImage>),
    Markdown(Reader),
    Text(SharedString),
}

const MAX_TEXT: u32 = 64 * 1024;

fn kind(file: &Attachment) -> Option<&'static str> {
    let (_, ext) = file.name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "webp" => Some("image"),
        "md" | "markdown" if file.bytes <= MAX_TEXT => Some("markdown"),
        "txt" | "diff" | "patch" | "json" | "log" | "csv" | "rs" | "ts" | "js" | "py" | "toml"
            if file.bytes <= MAX_TEXT =>
        {
            Some("text")
        }
        _ => None,
    }
}

fn picture(bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    let bad = |_| "This image can’t be previewed.".to_owned();
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Unreadable image.")?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err("This image format can’t be previewed.".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(bad)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > 16_777_216 || width == 0 || height == 0 {
        return Err("This image is too large to preview.".into());
    }
    let orientation = decoder.orientation().map_err(bad)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(bad)?;
    image.apply_orientation(orientation);
    let image = if image.width() > 1344 || image.height() > 860 {
        image.thumbnail(1344, 860)
    } else {
        image
    };
    let mut pixels = image.into_rgba8();
    // RenderImage takes BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

pub(super) fn size_label(bytes: u32) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KB", bytes as f32 / 1024.),
        _ => format!("{:.1} MB", bytes as f32 / 1_048_576.),
    }
}

impl Detail {
    fn toggle_preview(&mut self, id: Id, expected: Attachment, cx: &mut Context<Self>) {
        if self.preview.as_ref().is_some_and(|p| p.id == id) {
            self.preview = None;
        } else {
            let read = self.session.read(cx).get_file(id.clone(), cx);
            let requested = id.clone();
            let loading = cx.spawn(async move |this, cx| {
                let result = match read.await {
                    Ok(file) if file.metadata() == &expected => match kind(&expected) {
                        Some("image") => cx
                            .background_spawn(async move { picture(file.data()) })
                            .await
                            .map(Content::Picture),
                        mode => std::str::from_utf8(file.data())
                            .map_err(|_| "This file isn’t UTF-8 text.".into())
                            .map(|s| {
                                if mode == Some("markdown") {
                                    Content::Markdown(Reader::parse(s))
                                } else {
                                    Content::Text(s.replace(crate::input::is_unsafe, "").into())
                                }
                            }),
                    },
                    Ok(_) => Err("The file doesn’t match this entry.".into()),
                    Err(e) => Err(e.to_string()),
                };
                this.update(cx, |this, cx| {
                    let Some(p) = this.preview.as_mut().filter(|p| p.id == requested) else {
                        return;
                    };
                    match result {
                        Ok(content) => p.content = Some(content),
                        Err(e) => {
                            this.preview = None;
                            this.session
                                .update(cx, |s, cx| s.set_notice(Some(Notice::error(e)), cx));
                        }
                    }
                    this.list.remeasure_items(0..this.entries.len());
                    cx.notify();
                })
                .ok();
            });
            self.preview = Some(Preview {
                id,
                content: None,
                _loading: loading,
            });
        }
        self.list.remeasure_items(0..self.entries.len());
        cx.notify();
    }

    pub(super) fn attachment(&self, id: &str, metadata: &Attachment, cx: &Context<Self>) -> Div {
        if metadata.validate().is_err() {
            return div()
                .pl(px(INDENT))
                .text_color(color::ACTION)
                .child("Invalid attachment");
        }
        let selected = self.preview.as_ref().filter(|p| p.id == id);
        let save_id = id.to_owned();
        let save_file = metadata.clone();
        let row = div()
            .id("file")
            .role(Role::Group)
            .aria_label(format!(
                "Attachment · {} · {}",
                metadata.name,
                size_label(metadata.bytes)
            ))
            .flex()
            .items_center()
            .w_full()
            .gap(px(6.))
            .child(
                one_line("filename", metadata.name.clone())
                    .flex_1()
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                div()
                    .type_label()
                    .text_color(color::FAINT)
                    .flex_none()
                    .mr(px(4.))
                    .child(size_label(metadata.bytes)),
            )
            .when(kind(metadata).is_some(), |el| {
                let label = if selected.is_some() {
                    "Hide"
                } else {
                    "Preview"
                };
                let id = id.to_owned();
                let metadata = metadata.clone();
                el.child(Button::new("preview", label).quiet().on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.toggle_preview(id.clone(), metadata.clone(), cx);
                    },
                )))
            })
            .child(
                Button::new("save", "Save…").on_click(cx.listener(move |this, _, _, cx| {
                    this.session.update(cx, |session, cx| {
                        session.save_file(save_id.clone(), save_file.clone(), cx)
                    });
                })),
            );
        let preview = selected.map(|p| {
            let area = div().id("file-preview").mt(px(10.)).w_full().min_w_0();
            match &p.content {
                Some(Content::Picture(image)) => {
                    let size = image.size(0);
                    let height = (size.height.0 as f32 / size.width.0 as f32 * 620.)
                        .min(size.height.0 as f32)
                        .clamp(24., 420.);
                    // Use explicit pixel bounds. A percentage height can resolve
                    // against the whole virtual row when GPUI first measures it.
                    let width = (size.width.0 as f32).min(620.);
                    area.role(Role::Image)
                        .aria_label(metadata.name.clone())
                        .flex()
                        .items_center()
                        .max_h(px(height))
                        .layout_probe("preview-image")
                        .overflow_hidden()
                        .child(
                            img(image.clone())
                                .w(px(width))
                                .max_w_full()
                                .h(px(height))
                                .object_fit(ObjectFit::Contain),
                        )
                }
                Some(Content::Markdown(reader)) => area.type_prose().child(reader.render()),
                Some(Content::Text(text)) => area.type_code().child(text.clone()),
                None => area.text_color(color::MUTED).child("Loading preview…"),
            }
        });
        div().pl(px(INDENT)).pt(px(5.)).child(row).children(preview)
    }
}
