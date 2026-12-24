use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Bounds, ElementId, Hsla, IntoElement, ParentElement, Pixels, Styled,
    Svg, Window, canvas, div, point, px, svg,
};
use war_motion::{line, paint_stroke};

pub(crate) const PATH: &str = "mark.svg";
pub(crate) const SVG: &[u8] = include_bytes!("../../../assets/mark.svg");

// The geometry of assets/mark.svg, in its 112-unit frame. A test compares the two.
const FRAME: f32 = 112.;
const WIDTH: f32 = 4.8;
const SHORT: [[(f32, f32); 2]; 2] = [
    [(33.25, 36.75), (41.12, 53.39)],
    [(49.87, 33.27), (57.75, 49.88)],
];
const LONG: [(f32, f32); 4] = [
    (77.8, 34.11),
    (74.76, 52.04),
    (65.66, 68.82),
    (43.73, 79.58),
];

/// The mark in its original frame. The drawing fills about 45% of `size`.
pub fn mark(size: Pixels, color: impl Into<Hsla>) -> Svg {
    svg().path(PATH).size(size).flex_none().text_color(color)
}

/// The mark, drawn stroke by stroke in writing order when it first appears. Under a second, once.
pub fn mark_reveal(
    id: impl Into<ElementId>,
    size: Pixels,
    color: impl Into<Hsla>,
) -> impl IntoElement {
    let color = color.into();
    div().size(size).flex_none().with_animation(
        id,
        Animation::new(Duration::from_millis(820)),
        move |element, t| {
            element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| paint_mark(bounds, t, color, window),
                )
                .size_full(),
            )
        },
    )
}

/// Paints the mark into the square `bounds`. `progress` runs from nothing at 0 to complete at 1.
pub fn paint_mark(
    bounds: Bounds<Pixels>,
    progress: f32,
    color: impl Into<Hsla>,
    window: &mut Window,
) {
    let color = color.into();
    let scale = bounds.size.width / px(FRAME);
    let at = |(x, y): (f32, f32)| bounds.origin + point(px(x * scale), px(y * scale));
    let strokes = [
        (line(at(SHORT[0][0]), at(SHORT[0][1])), 0., 0.26),
        (line(at(SHORT[1][0]), at(SHORT[1][1])), 0.2, 0.46),
        (LONG.map(at), 0.4, 1.),
    ];
    for (curve, start, end) in strokes {
        let t = ((progress - start) / (end - start)).clamp(0., 1.);
        paint_stroke(
            curve,
            1. - (1. - t).powi(3),
            px(WIDTH * scale),
            color,
            window,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_and_canvas_share_one_geometry() {
        let n = |v: f32| v.to_string();
        let point = |(x, y): (f32, f32)| format!("{} {}", n(x), n(y));
        let mut expected: Vec<_> = SHORT
            .iter()
            .map(|[a, b]| format!("M{} {}", point(*a), point(*b)))
            .collect();
        expected.push(format!(
            "M{}C{} {} {}",
            point(LONG[0]),
            point(LONG[1]),
            point(LONG[2]),
            point(LONG[3])
        ));
        for asset in [SVG, include_bytes!("../../../assets/icon.svg")] {
            let svg = std::str::from_utf8(asset).unwrap();
            assert!(svg.contains(&format!("stroke-width=\"{WIDTH}\"")) && !svg.contains("linecap"));
            for path in &expected {
                assert!(svg.contains(path.as_str()), "{path}");
            }
        }
    }
}
