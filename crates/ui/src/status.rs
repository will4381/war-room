use std::{fmt::Write, sync::LazyLock, time::Duration};

use gpui::{
    AnimationExt, BorderStyle, Bounds, ElementId, Hsla, IntoElement, ParentElement, Pixels, Rgba,
    Styled, Svg, TimedTransformation, Transformation, Window, canvas, div, fill, outline, point,
    px, radians, relative, size, svg,
};
use war_motion::{Cubic, bayer, line, paint_cells, paint_stroke, settle};

use crate::color;

/// The state of a piece of work. Drawn square.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Idle,
    Queued,
    Working,
    Review,
    Blocked,
    Failed,
    Done,
}

impl Status {
    pub fn color(self) -> Rgba {
        match self {
            Status::Idle => color::FAINT,
            Status::Queued => color::MUTED,
            Status::Working => color::WORKING,
            Status::Review => color::REVIEW,
            Status::Blocked | Status::Failed => color::ACTION,
            Status::Done => color::SUCCESS,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Idle => "Idle",
            Status::Queued => "Queued",
            Status::Working => "Working",
            Status::Review => "In review",
            Status::Blocked => "Blocked",
            Status::Failed => "Failed",
            Status::Done => "Done",
        }
    }
}

/// The state of a person or agent. Drawn round.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Presence {
    /// Doing something right now.
    Active,
    Online,
    Away,
    Offline,
}

impl Presence {
    pub fn label(self) -> &'static str {
        match self {
            Presence::Active => "Active",
            Presence::Online => "Online",
            Presence::Away => "Away",
            Presence::Offline => "Offline",
        }
    }
}

/// The direction of a [`transmission`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    Out,
    In,
    Idle,
}

/// A 10 px status mark. When the same `id` changes to [`Status::Working`], its cells light in turn once. When it changes
/// to [`Status::Done`], the check draws itself. Then both hold still.
pub fn status(id: impl Into<ElementId>, status: Status) -> impl IntoElement {
    // One spring per mark: 0 is at rest, 1 is a drawn check, -1 is four lit cells.
    let target = match status {
        Status::Working => -1.,
        Status::Done => 1.,
        _ => 0.,
    };
    div()
        .size(px(10.))
        .flex_none()
        .with_spring(id, settle(target), move |element, phase| {
            element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| paint_status(bounds, status, phase, window),
                )
                .size_full(),
            )
        })
}

fn paint_status(bounds: Bounds<Pixels>, status: Status, phase: f32, window: &mut Window) {
    let color = status.color();
    let inner = bounds.inset(px(1.));
    match status {
        Status::Idle => {
            window.paint_quad(outline(inner, color, BorderStyle::Solid).corner_radii(px(2.)))
        }
        Status::Queued => {
            for (x, y) in [(0., 0.), (6., 0.), (0., 6.), (6., 6.)] {
                window.paint_quad(fill(
                    Bounds::new(inner.origin + point(px(x), px(y)), size(px(2.), px(2.))),
                    color,
                ));
            }
        }
        Status::Working => {
            for (turn, (x, y)) in CELLS.into_iter().enumerate() {
                let lit = (-phase * 4. - turn as f32).clamp(0., 1.);
                window.paint_quad(fill(
                    Bounds::new(
                        bounds.origin + point(px(6. * x), px(6. * y)),
                        size(px(4.), px(4.)),
                    ),
                    Hsla::from(color).opacity(0.2 + 0.8 * lit),
                ));
            }
        }
        Status::Review => {
            window.paint_quad(outline(inner, color, BorderStyle::Solid).corner_radii(px(2.)));
            let half = Bounds::new(inner.origin + point(px(0.), px(4.)), size(px(8.), px(4.)));
            window.paint_quad(fill(half, color));
        }
        Status::Blocked => {
            window.paint_quad(fill(
                Bounds::new(inner.origin + point(px(0.), px(3.)), size(px(8.), px(2.))),
                color,
            ));
        }
        Status::Failed => {
            for stroke in [
                line(inner.origin, inner.bottom_right()),
                line(inner.bottom_left(), inner.top_right()),
            ] {
                paint_stroke(stroke, 1., px(1.5), color, window);
            }
        }
        Status::Done => paint_done(bounds, phase.max(0.), color, window),
    }
}

/// A filled square with the check cut into it. `done` runs from an outline at 0 to complete at 1.
pub(crate) fn paint_done(bounds: Bounds<Pixels>, done: f32, color: Rgba, window: &mut Window) {
    let unit = bounds.size.width / 10.;
    if done < 1. {
        window.paint_quad(outline(bounds, color, BorderStyle::Solid).corner_radii(unit * 2.));
    }
    let shade = Rgba {
        a: color.a * (done * 2.).clamp(0., 1.),
        ..color
    };
    window.paint_quad(fill(bounds, shade).corner_radii(unit * 2.));
    let at = |x: f32, y: f32| bounds.origin + point(unit * x, unit * y);
    let progress = ((done - 0.3) / 0.7).clamp(0., 1.);
    // One path would need a join. The second stroke starts inside the first, so the corner is solid.
    let strokes: [(Cubic, f32, f32); 2] = [
        (line(at(2.1, 4.9), at(4.6, 7.4)), 0., 0.35),
        (line(at(3.55, 7.4), at(7.9, 2.9)), 0.35, 1.),
    ];
    for (stroke, start, end) in strokes {
        paint_stroke(
            stroke,
            (progress - start) / (end - start),
            unit * 1.5,
            color::BG,
            window,
        );
    }
}

// Loops are sprites that GPUI moves at present time, so they never re-render a view. All sprites share one clock and
// have no phase of their own, so each loader cell is a small window onto a different part of one moving strip.
pub(crate) const AFTERGLOW: &str = "effects/afterglow.svg";
pub(crate) const PACKET: &str = "effects/packet.svg";
pub(crate) const PACKET_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 2"><path d="M0 0h2v2H0z" opacity=".25"/><path d="M4 0h2v2H4z" opacity=".55"/><path d="M8 0h2v2H8z"/></svg>"#;

/// The four cells of a working mark or loader, clockwise from the top left.
const CELLS: [(f32, f32); 4] = [(0., 0.), (1., 0.), (1., 1.), (0., 1.)];

/// Cells of travel in one loop. Longer is sharper, but the strip must fit GPUI's 1024 px atlas at 2x.
const TRAVEL: usize = 24;

/// Two loops of a flash that decays, plus one cell so the last window stays covered.
pub(crate) static AFTERGLOW_SVG: LazyLock<String> = LazyLock::new(|| {
    let mut strip = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {} 1">"#,
        TRAVEL * 2 + 1
    );
    for x in 0..=TRAVEL * 2 {
        let age = (x % TRAVEL) as f32 / TRAVEL as f32;
        let glow = 0.14 + 0.86 * (1. - age).powi(3);
        write!(strip, r#"<path d="M{x} 0h1v1h-1z" opacity="{glow:.3}"/>"#).unwrap();
    }
    strip + "</svg>"
});

/// Four cells lit in turn. No text, no layout shift, no re-rendering, but it presents frames for as long as it is on
/// screen: use it only while something is loading.
pub fn loader(diameter: Pixels, color: impl Into<Hsla>) -> impl IntoElement {
    let color = color.into();
    let cell = diameter * 0.4;
    let travel = cell * TRAVEL as f32;
    div()
        .relative()
        .size(diameter)
        .flex_none()
        .children(CELLS.into_iter().enumerate().map(move |(turn, (x, y))| {
            let phase = (1. - turn as f32 / 4.) % 1.;
            let strip = sprite(AFTERGLOW, color)
                .left(-travel * phase)
                .top_0()
                .w(travel * 2. + cell)
                .h(cell);
            div()
                .absolute()
                .left(diameter * 0.6 * x)
                .top(diameter * 0.6 * y)
                .size(cell)
                .overflow_hidden()
                .child(
                    strip.with_timed_transformation(
                        TimedTransformation::new(Duration::from_millis(1100))
                            .to(Transformation::translate(point(-travel, px(0.))))
                            .with_max_fps(24.),
                    ),
                )
        }))
}

/// A 10 px presence dot. It never moves: a halo tells [`Presence::Active`] from [`Presence::Online`].
pub fn presence(presence: Presence) -> impl IntoElement {
    let dot = div()
        .absolute()
        .left(px(2.))
        .top(px(2.))
        .size(px(6.))
        .rounded_full();
    let slot = div().relative().size(px(10.)).flex_none();
    match presence {
        Presence::Online => slot.child(dot.bg(color::SUCCESS)),
        Presence::Away => slot.child(dot.border(px(1.5)).border_color(color::MUTED)),
        Presence::Offline => slot.child(
            dot.border_1()
                .border_color(Hsla::from(color::FAINT).opacity(0.6)),
        ),
        Presence::Active => slot
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .bg(Hsla::from(color::SUCCESS).opacity(0.24)),
            )
            .child(dot.bg(color::SUCCESS)),
    }
}

/// A dotted line with packets crossing it. Render [`Flow::Idle`] when nothing is moving.
pub fn transmission(width: Pixels, flow: Flow) -> impl IntoElement {
    let packet = px(10.);
    let track = div()
        .relative()
        .w(width)
        .h(px(2.))
        .flex_none()
        .overflow_hidden()
        .child(
            canvas(
                |_, _, _| (),
                |bounds, _, window, _| {
                    paint_cells(bounds, px(2.), px(2.), window, |_, _| {
                        Some(Hsla::from(color::TEXT).opacity(0.16))
                    })
                },
            )
            .size_full(),
        );
    // The packet starts with one cell showing: GPUI drops sprites that begin fully clipped.
    let (start, end, turn) = match flow {
        Flow::Idle => return track,
        Flow::Out => (px(2.) - packet, width, 0.),
        Flow::In => (width - px(2.), -packet, std::f32::consts::PI),
    };
    let pose = Transformation::rotate(radians(turn));
    track.child(
        sprite(PACKET, color::WORKING)
            .left(start)
            .top_0()
            .w(packet)
            .h(px(2.))
            .with_timed_transformation(
                TimedTransformation::new(Duration::from_secs_f32(0.35 + width / px(90.)))
                    .from(pose)
                    .to(pose.with_translation(point(end - start, px(0.))))
                    .with_max_fps(30.),
            ),
    )
}

/// Dotted progress, `0..=1`. The leading column fills cell by cell.
pub fn meter(value: f32, width: Pixels, color: impl Into<Hsla>) -> impl IntoElement {
    let (value, color) = (value.clamp(0., 1.), color.into());
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let filled = value * ((bounds.size.width + px(1.)) / px(3.)).floor();
            paint_cells(bounds, px(2.), px(1.), window, |column, row| {
                let lit = filled - column as f32 > bayer(column, row);
                Some(if lit {
                    color
                } else {
                    Hsla::from(color::TEXT).opacity(0.12)
                })
            });
        },
    )
    .w(width)
    .max_w(relative(1.))
    .h(px(8.))
    .flex_none()
}

fn sprite(path: &'static str, color: impl Into<Hsla>) -> Svg {
    svg().path(path).absolute().text_color(color)
}
