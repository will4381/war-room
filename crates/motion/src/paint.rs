use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Bounds, ElementId, Hsla, IntoElement, ParentElement, PathBuilder,
    Pixels, Point, Styled, Window, canvas, div, fill, point, px, size,
};

/// Start, two control points, end.
pub type Cubic = [Point<Pixels>; 4];

/// A straight line as a [`Cubic`] that draws at constant speed.
pub fn line(from: Point<Pixels>, to: Point<Pixels>) -> Cubic {
    [from, lerp(from, to, 1. / 3.), lerp(from, to, 2. / 3.), to]
}

/// Strokes the first `progress` (`0..=1`) of a curve, with square ends.
pub fn paint_stroke(
    curve: Cubic,
    progress: f32,
    width: Pixels,
    color: impl Into<Hsla>,
    window: &mut Window,
) {
    if progress <= 0. {
        return;
    }
    let [start, a, b, end] = split(curve, progress.min(1.));
    let mut path = PathBuilder::stroke(width);
    path.move_to(start);
    path.cubic_bezier_to(end, a, b);
    if let Ok(path) = path.build() {
        window.paint_path(path, color.into());
    }
}

/// The part of `curve` before `t`, by de Casteljau.
fn split([p0, p1, p2, p3]: Cubic, t: f32) -> Cubic {
    let (a, b, c) = (lerp(p0, p1, t), lerp(p1, p2, t), lerp(p2, p3, t));
    let (d, e) = (lerp(a, b, t), lerp(b, c, t));
    [p0, a, d, lerp(d, e, t)]
}

fn lerp(from: Point<Pixels>, to: Point<Pixels>, t: f32) -> Point<Pixels> {
    point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t)
}

/// A fragment function over a grid of square cells: `shade(column, row)` returns each cell's color, or `None` to
/// skip it. Cells outside the visible area are never shaded.
// ponytail: one quad per lit cell, which is fine for rows and marks. A window-sized field needs a real shader.
pub fn paint_cells(
    bounds: Bounds<Pixels>,
    cell: Pixels,
    gap: Pixels,
    window: &mut Window,
    shade: impl Fn(usize, usize) -> Option<Hsla>,
) {
    let pitch = cell + gap;
    let visible = window.content_mask().bounds.intersect(&bounds);
    if pitch <= px(0.) || visible.size.width <= px(0.) || visible.size.height <= px(0.) {
        return;
    }
    let range = |from: Pixels, to: Pixels, origin: Pixels, length: Pixels| {
        let whole = ((length + gap) / pitch).floor() as usize;
        let first = ((from - origin) / pitch).floor().max(0.) as usize;
        first..(((to - origin) / pitch).ceil() as usize).min(whole)
    };
    for row in range(
        visible.top(),
        visible.bottom(),
        bounds.top(),
        bounds.size.height,
    ) {
        for column in range(
            visible.left(),
            visible.right(),
            bounds.left(),
            bounds.size.width,
        ) {
            if let Some(color) = shade(column, row) {
                let origin = bounds.origin + point(pitch * column as f32, pitch * row as f32);
                window.paint_quad(fill(Bounds::new(origin, size(cell, cell)), color));
            }
        }
    }
}

/// 4×4 ordered dither threshold, in `0..1`. Light a cell when its value exceeds this.
pub fn bayer(column: usize, row: usize) -> f32 {
    const MATRIX: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    (MATRIX[row % 4][column % 4] as f32 + 0.5) / 16.
}

/// A dithered wave that crosses the nearest `relative()` ancestor once, when mounted. Then it paints nothing.
/// It ignores the mouse. Mount it only in response to a live event.
pub fn sweep(id: impl Into<ElementId>, color: impl Into<Hsla>) -> impl IntoElement {
    let color = color.into();
    div().absolute().inset_0().overflow_hidden().with_animation(
        id,
        Animation::new(Duration::from_millis(560)).with_easing(|t| 1. - (1. - t).powi(2)),
        move |element, t| {
            if t >= 1. {
                return element;
            }
            element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| paint_sweep(bounds, t, color, window),
                )
                .size_full(),
            )
        },
    )
}

fn paint_sweep(bounds: Bounds<Pixels>, t: f32, color: Hsla, window: &mut Window) {
    let tail = (bounds.size.width / px(4.) * 0.35).max(12.);
    let head = t * (bounds.size.width / px(4.) + tail);
    paint_cells(bounds, px(3.), px(1.), window, |column, row| {
        let behind = (head - column as f32) / tail;
        let strength = if (0. ..1.).contains(&behind) {
            (1. - behind).powi(2)
        } else {
            0.
        };
        (strength > bayer(column, row)).then(|| color.opacity(0.5 * strength))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_the_start_and_reaches_the_end() {
        let curve = [(0., 0.), (0., 10.), (10., 10.), (10., 0.)].map(|(x, y)| point(px(x), px(y)));
        assert_eq!(split(curve, 1.), curve);
        assert_eq!(split(curve, 0.5)[3], point(px(5.), px(7.5)));
        let half = split(line(curve[0], curve[3]), 0.5)[3];
        assert!((half.x - px(5.)).abs() < px(0.001), "{half:?}");
    }

    #[test]
    fn bayer_covers_every_level_once() {
        let mut levels: Vec<_> = (0..16)
            .map(|i| (bayer(i % 4, i / 4) * 16.) as usize)
            .collect();
        levels.sort_unstable();
        assert_eq!(levels, (0..16).collect::<Vec<_>>());
    }
}
