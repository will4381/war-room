//! The solid behind a flat silhouette. Each part of the outline is inflated like a cushion, and the parts are merged.
//! Its surface is `z² = u(x, y)`, the same on the front and the back, in the units of the upstream 100 × 100 view box.

/// Samples per side, one per unit, at the centers of the units.
const N: usize = 100;
/// `u` where there is nothing near.
const EMPTY: f32 = -60.;
/// Half the depth that no body exceeds, squared.
const DEPTH: f32 = 25. * 25.;

type Point = [f32; 2];

/// One value per sample. The fixed size spares the hot loops their bounds checks.
type Field<T = f32> = Box<[T; N * N]>;

pub(super) struct Relief {
    u: Field,
    /// The slope of `u` along x and y, and how open the surface is: 1 is a bare dome, 0 a deep crease.
    slopes: Field<[f32; 3]>,
    /// The largest half depth within 15 units of each sample. No ray moves farther to the side while it crosses the
    /// body, so it can only miss where this is zero.
    peaks: Field,
    /// The silhouette, blurred. The character throws it on the disc behind.
    shadow: Field,
    /// The largest half depth.
    pub top: f32,
    pub center: Point,
    /// Where the body stands: it leans and stretches from here.
    pub base: f32,
    /// From the center to the farthest point.
    pub reach: f32,
    pub eyes: [Point; 2],
    /// Half the width and half the height of an open eye.
    pub eye: Point,
}

impl Relief {
    pub fn new(svg: &str) -> Self {
        let outlines = outlines(path_data(svg));
        let (solid, holes): (Vec<_>, Vec<_>) = outlines.iter().partition(|o| area(o) > 0.);
        let mut u = field(EMPTY);
        // Upstream's one body of revolution: discs on a bar, seen from the side.
        let turned = solid.len() == 7;
        for outline in solid {
            let mut part = vec![outline.as_slice()];
            part.extend(
                holes
                    .iter()
                    .filter(|hole| winding(outline, middle(hole)) > 0)
                    .map(|hole| hole.as_slice()),
            );
            let part = if turned { turn(&part) } else { inflate(&part) };
            for (value, part) in u.iter_mut().zip(part.iter()) {
                *value = value.max(*part);
            }
        }
        for value in u.iter_mut().filter(|u| **u > 0.) {
            *value /= 1. + *value / DEPTH;
        }
        let top = u.iter().fold(0f32, |top, u| top.max(*u)).sqrt();

        let points = || outlines.iter().flatten();
        let extent = |axis: usize| {
            let (low, high) = points().fold((f32::MAX, f32::MIN), |(low, high), p| {
                (low.min(p[axis]), high.max(p[axis]))
            });
            ((low + high) / 2., high)
        };
        let ((x, _), (y, base)) = (extent(0), extent(1));
        let (eyes, eye) = eyes(svg);
        Self {
            slopes: slopes(&u),
            peaks: peaks(&u),
            shadow: shadow(&u),
            u,
            top,
            center: [x, y],
            base,
            reach: points()
                .map(|p| (p[0] - x).hypot(p[1] - y))
                .fold(0., f32::max),
            eyes,
            eye,
        }
    }

    #[inline(always)]
    pub fn u(&self, x: f32, y: f32) -> f32 {
        let (cell, fx, fy) = locate(x, y);
        let (a, b) = (self.u[cell], self.u[cell + 1]);
        let (c, d) = (self.u[cell + N], self.u[cell + N + 1]);
        let (top, bottom) = (a + (b - a) * fx, c + (d - c) * fx);
        top + (bottom - top) * fy
    }

    #[inline(always)]
    pub fn slopes(&self, x: f32, y: f32) -> [f32; 3] {
        let (cell, fx, fy) = locate(x, y);
        let (a, b) = (self.slopes[cell], self.slopes[cell + 1]);
        let (c, d) = (self.slopes[cell + N], self.slopes[cell + N + 1]);
        std::array::from_fn(|i| {
            let (top, bottom) = (a[i] + (b[i] - a[i]) * fx, c[i] + (d[i] - c[i]) * fx);
            top + (bottom - top) * fy
        })
    }

    #[inline(always)]
    pub fn peak(&self, x: f32, y: f32) -> f32 {
        self.peaks[locate(x, y).0]
    }

    #[inline(always)]
    pub fn shadow(&self, x: f32, y: f32) -> f32 {
        self.shadow[locate(x, y).0]
    }
}

fn field<T: Copy>(value: T) -> Field<T> {
    let all = vec![value; N * N].into_boxed_slice();
    all.try_into().ok().expect("it has that length")
}

/// The sample up and left of a point, and how far the point is from it. Points outside move to the border, where
/// every body is empty.
#[inline(always)]
fn locate(x: f32, y: f32) -> (usize, f32, f32) {
    const LAST: f32 = (N - 2) as f32;
    let (x, y) = ((x - 0.5).clamp(0., LAST), (y - 0.5).clamp(0., LAST));
    let (column, row) = (x as usize, y as usize);
    // The minimum changes nothing, but tells the compiler that all four corners exist.
    let cell = (row * N + column).min(N * N - N - 2);
    (cell, x - column as f32, y - row as f32)
}

fn at(cell: usize) -> Point {
    [(cell % N) as f32 + 0.5, (cell / N) as f32 + 0.5]
}

/// Solves `∇²u = -4` with `u = 0` on the outline. That makes a ball of a circle, a tube of a strip, and everything in
/// between without a ridge.
fn inflate(part: &[&[Point]]) -> Field {
    let distance = distances(part);
    let mut u = field(0.);
    let around = |cell: usize| [cell - 1, cell + 1, cell - N, cell + N];
    // The outline passes between samples. A neighbor outside counts as the value that puts zero exactly on it.
    let past = |inside: usize, outside: usize| -distance[outside] / distance[inside].max(0.2);
    let inside: Vec<(usize, f32)> = (0..N * N)
        .filter(|cell| distance[*cell] > 0.)
        .map(|cell| {
            let outside = around(cell).into_iter().filter(|n| distance[*n] <= 0.);
            (cell, 4. + outside.map(|n| past(cell, n)).sum::<f32>())
        })
        .collect();
    // Successive over-relaxation, with the factor and the number of passes for a square of this size.
    let across = (inside.len() as f32).sqrt();
    let push = 2. / (1. + (std::f32::consts::PI / (across + 2.)).sin());
    for _ in 0..across as usize + 12 {
        for &(cell, weight) in &inside {
            let sum = u[cell - 1] + u[cell + 1] + u[cell - N] + u[cell + N];
            u[cell] += push * ((sum + 4.) / weight - u[cell]);
        }
    }
    let mut out = field(EMPTY);
    let mut shares = field(0f32);
    for &(cell, _) in &inside {
        out[cell] = u[cell].max(0.01);
        for n in around(cell).into_iter().filter(|n| distance[*n] <= 0.) {
            let value = -out[cell] * past(cell, n);
            out[n] = if shares[n] == 0. {
                value
            } else {
                out[n] + value
            };
            shares[n] += 1.;
        }
    }
    for (value, shares) in out.iter_mut().zip(shares.iter()) {
        *value /= shares.max(1.);
    }
    out
}

/// Turns a part around the horizontal line through its middle.
fn turn(part: &[&[Point]]) -> Field {
    let distance = distances(part);
    let mut out = field(EMPTY);
    let axis = 50.;
    for column in 0..N {
        let cells = || (0..N).map(|row| row * N + column);
        let radius = cells()
            .map(|cell| (at(cell)[1] - axis).abs() + distance[cell].clamp(-0.5, 0.5))
            .zip(cells())
            .filter(|(_, cell)| distance[*cell] > 0.)
            .map(|(radius, _)| radius)
            .fold(0., f32::max);
        for cell in cells() {
            let rise = radius * radius - (at(cell)[1] - axis).powi(2);
            // Round the rims, or a disc seen from the front has no side to catch the light.
            let rim = distance[cell] * 60.;
            out[cell] = rise.min(rim).max(EMPTY);
        }
    }
    out
}

/// The slopes of `u`, and the light that reaches its creases.
fn slopes(u: &Field) -> Field<[f32; 3]> {
    let height = |cell: usize| u[cell].sqrt();
    let mut slopes = field([0., 0., 1.]);
    for (cell, out) in slopes.iter_mut().enumerate() {
        let (column, row) = (cell % N, cell / N);
        if !(5..N - 5).contains(&column) || !(5..N - 5).contains(&row) || u[cell] == EMPTY {
            continue;
        }
        let slope = |step: usize| {
            let (before, after) = (u[cell - step], u[cell + step]);
            // Beyond the band around the outline there is nothing to compare with.
            match (before == EMPTY, after == EMPTY) {
                (false, false) => (after - before) / 2.,
                (true, false) => after - u[cell],
                (false, true) => u[cell] - before,
                (true, true) => 0.,
            }
        };
        // A crease lies lower than the middle of two points on either side of it. On a dome, no point does.
        let mut crease = 0.;
        if u[cell] > 0. {
            for step in [1, N, N + 1, N - 1] {
                for far in [2, 5] {
                    let (a, b) = (cell - step * far, cell + step * far);
                    if u[a] > 0. && u[b] > 0. {
                        let dip = (height(a) + height(b)) / 2. - height(cell);
                        crease += dip.max(0.) / far as f32;
                    }
                }
            }
        }
        *out = [slope(1), slope(N), 1. / (1. + 0.55 * crease)];
    }
    slopes
}

fn peaks(u: &Field) -> Field {
    let mut peaks = field(0f32);
    for (peak, u) in peaks.iter_mut().zip(u.iter()) {
        // A hair above the surface, so that a ray starts outside.
        *peak = if *u > 0. { u.sqrt() + 0.01 } else { 0. };
    }
    for step in [1, N] {
        // Together they reach 16 samples to either side: the farthest shift and the rounding to a sample.
        for far in [1, 2, 4, 8, 1] {
            let source = peaks.clone();
            for (cell, peak) in peaks.iter_mut().enumerate() {
                let place = if step == 1 { cell % N } else { cell / N };
                if place >= far {
                    *peak = peak.max(source[cell - far * step]);
                }
                if place + far < N {
                    *peak = peak.max(source[cell + far * step]);
                }
            }
        }
    }
    peaks
}

fn shadow(u: &Field) -> Field {
    const RADIUS: usize = 3;
    let mut shadow = field(0f32);
    for (shadow, u) in shadow.iter_mut().zip(u.iter()) {
        *shadow = f32::from(*u > 0.);
    }
    for step in [1, N, 1, N] {
        let source = shadow.clone();
        for row in RADIUS..N - RADIUS {
            for column in RADIUS..N - RADIUS {
                let cell = row * N + column;
                let first = cell - RADIUS * step;
                let sum: f32 = (0..=2 * RADIUS).map(|i| source[first + i * step]).sum();
                shadow[cell] = sum / (2 * RADIUS + 1) as f32;
            }
        }
    }
    shadow
}

/// How far each sample is inside the outline. Exact within two units of it and only a sign beyond. The first polygon
/// is the outline and the others are holes in it.
fn distances(part: &[&[Point]]) -> Field {
    let mut nearest = field(3f32);
    let mut inside = field(false);
    for (i, polygon) in part.iter().enumerate() {
        let mut turns = field(0i8);
        for (a, b) in edges(polygon) {
            let range = |axis: usize| {
                let (low, high) = (a[axis].min(b[axis]) - 2., a[axis].max(b[axis]) + 2.);
                low.max(0.) as usize..(high.max(0.) as usize + 1).min(N)
            };
            for row in range(1) {
                for column in range(0) {
                    let cell = row * N + column;
                    nearest[cell] = nearest[cell].min(to_segment(at(cell), a, b));
                }
                // Every sample to the left of an edge is once more inside, or once less.
                let y = row as f32 + 0.5;
                if (a[1] <= y) != (b[1] <= y) {
                    let x = a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                    let left = ((x - 0.5).ceil().max(0.) as usize).min(N);
                    let turn = if b[1] > a[1] { 1 } else { -1 };
                    for turns in &mut turns[row * N..row * N + left] {
                        *turns += turn;
                    }
                }
            }
        }
        for (inside, turns) in inside.iter_mut().zip(turns.iter()) {
            *inside = if i == 0 {
                *turns != 0
            } else {
                *inside && *turns == 0
            };
        }
    }
    for (cell, value) in nearest.iter_mut().enumerate() {
        let border = |place: usize| place == 0 || place == N - 1;
        if !inside[cell] || border(cell % N) || border(cell / N) {
            *value = -*value;
        }
    }
    nearest
}

fn edges(polygon: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    let next = polygon.iter().cycle().skip(1);
    polygon.iter().copied().zip(next.copied())
}

fn to_segment(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let along = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (dx * dx + dy * dy).max(1e-9);
    let along = along.clamp(0., 1.);
    let (x, y) = (p[0] - a[0] - dx * along, p[1] - a[1] - dy * along);
    (x * x + y * y).sqrt()
}

/// How often a polygon goes around a point, clockwise on screen.
fn winding(polygon: &[Point], [x, y]: Point) -> i32 {
    edges(polygon)
        .filter(|(a, b)| (a[1] <= y) != (b[1] <= y))
        .filter(|(a, b)| a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) > x)
        .map(|(a, b)| if b[1] > a[1] { 1 } else { -1 })
        .sum()
}

/// Positive if the polygon is clockwise on screen, as upstream's outlines are. Its holes are not.
fn area(polygon: &[Point]) -> f32 {
    edges(polygon).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum()
}

fn middle(polygon: &[Point]) -> Point {
    [0, 1].map(|axis| polygon.iter().map(|p| p[axis]).sum::<f32>() / polygon.len() as f32)
}

/// The body of an avatar file: the last path in it.
fn path_data(svg: &str) -> &str {
    let start = svg.rfind(" d=\"").expect("an avatar has a path") + 4;
    svg[start..].split('"').next().unwrap()
}

fn eyes(svg: &str) -> ([Point; 2], Point) {
    let mut rects = svg.split("<rect ").skip(1).map(|rect| {
        ["x", "y", "width", "height"].map(|name| -> f32 {
            let value = rect.split(&format!("{name}=\"")).nth(1);
            let value = value.and_then(|rest| rest.split('"').next());
            value
                .and_then(|v| v.parse().ok())
                .expect("an eye has a size")
        })
    });
    let [a, b] = [(); 2].map(|()| rects.next().expect("an avatar has two eyes"));
    let center = |[x, y, w, h]: [f32; 4]| [x + w / 2., y + h / 2.];
    ([center(a), center(b)], [a[2] / 2., a[3] / 2.])
}

/// The closed outlines of a path as polygons. Knows what upstream uses: absolute M, L, H, V, C, Q, A and Z.
fn outlines(data: &str) -> Vec<Vec<Point>> {
    const STEPS: usize = 10;
    let mut outlines: Vec<Vec<Point>> = Vec::new();
    let mut rest = data;
    while let Some(command) = rest.chars().next() {
        rest = &rest[1..];
        let end = rest
            .find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let numbers: Vec<f32> = rest[..end]
            .split([' ', ','])
            .filter(|n| !n.is_empty())
            .map(|n| n.parse().expect("a path has plain numbers"))
            .collect();
        rest = &rest[end..];
        if command == 'M' {
            outlines.push(vec![[numbers[0], numbers[1]]]);
            continue;
        }
        if command == 'Z' {
            continue;
        }
        let line = outlines.last_mut().expect("a path starts with M");
        let size = match command {
            'H' | 'V' => 1,
            'L' => 2,
            'Q' => 4,
            'C' => 6,
            'A' => 7,
            other => panic!("no support for {other} in a path"),
        };
        for n in numbers.chunks_exact(size) {
            let from = *line.last().unwrap();
            let steps = (1..=STEPS).map(|i| i as f32 / STEPS as f32);
            match command {
                'H' => line.push([n[0], from[1]]),
                'V' => line.push([from[0], n[0]]),
                'L' => line.push([n[0], n[1]]),
                'Q' => line.extend(steps.map(|t| {
                    let s = 1. - t;
                    [0, 1].map(|i| s * s * from[i] + 2. * s * t * n[i] + t * t * n[2 + i])
                })),
                'C' => line.extend(steps.map(|t| {
                    let s = 1. - t;
                    [0, 1].map(|i| {
                        s * s * s * from[i]
                            + 3. * s * s * t * n[i]
                            + 3. * s * t * t * n[2 + i]
                            + t * t * t * n[4 + i]
                    })
                })),
                _ => arc(from, n, line),
            }
        }
    }
    outlines
}

/// An elliptical arc, by the conversion in appendix B.2.4 of the SVG 2 specification.
fn arc(from: Point, n: &[f32], line: &mut Vec<Point>) {
    let (mut rx, mut ry) = (n[0], n[1]);
    let (sin, cos) = n[2].to_radians().sin_cos();
    let to = [n[5], n[6]];
    let (dx, dy) = ((from[0] - to[0]) / 2., (from[1] - to[1]) / 2.);
    let (x, y) = (cos * dx + sin * dy, cos * dy - sin * dx);
    if x == 0. && y == 0. {
        return;
    }
    let grow = ((x / rx).powi(2) + (y / ry).powi(2)).sqrt().max(1.);
    (rx, ry) = (rx * grow, ry * grow);
    let spread = (rx * y).powi(2) + (ry * x).powi(2);
    let root = (((rx * ry).powi(2) - spread) / spread).max(0.).sqrt();
    let root = if (n[3] != 0.) == (n[4] != 0.) {
        -root
    } else {
        root
    };
    let (cx, cy) = (root * rx * y / ry, -root * ry * x / rx);
    let start = ((y - cy) / ry).atan2((x - cx) / rx);
    let end = ((-y - cy) / ry).atan2((-x - cx) / rx);
    let clockwise = n[4] != 0.;
    let mut sweep = end - start;
    if clockwise && sweep < 0. {
        sweep += std::f32::consts::TAU;
    } else if !clockwise && sweep > 0. {
        sweep -= std::f32::consts::TAU;
    }
    let steps = (sweep.abs() * 5.).ceil().max(2.) as usize;
    line.extend((1..=steps).map(|i| {
        let (s, c) = (start + sweep * i as f32 / steps as f32).sin_cos();
        let (x, y) = (cx + rx * c, cy + ry * s);
        [
            cos * x - sin * y + (from[0] + to[0]) / 2.,
            sin * x + cos * y + (from[1] + to[1]) / 2.,
        ]
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_circle_becomes_a_ball() {
        let svg = r#"<rect x="35" y="40" width="6" height="18"/><rect x="55" y="40" width="6" height="18"/><path mask="" d="M50 20A30 30 0 0 1 50 80A30 30 0 0 1 50 20Z"/>"#;
        let relief = Relief::new(svg);
        assert_eq!(relief.eyes, [[38., 49.], [58., 49.]]);
        for [x, y] in [[50f32, 50.], [60., 50.], [40., 65.], [50., 74.]] {
            let ball = 900. - (x - 50.).powi(2) - (y - 50.).powi(2);
            let ball = ball / (1. + ball / DEPTH);
            let u = relief.u(x, y);
            let [across, down, open] = relief.slopes(x, y);
            assert!((u - ball).abs() < 12., "{u} should be {ball} at {x}, {y}");
            // It falls away from the middle, and has no creases.
            assert!(across * (x - 50.) <= 0.1 && down * (y - 50.) <= 0.1);
            assert!(open > 0.97, "{open}");
        }
        // The edge is where the outline is, not at the nearest sample.
        for angle in 0..48 {
            let (sin, cos) = (angle as f32 / 48. * std::f32::consts::TAU).sin_cos();
            let on = |radius: f32| relief.u(50. + cos * radius, 50. + sin * radius);
            assert!(on(29.6) > 0. && on(30.4) < 0., "at step {angle}");
        }
    }

    #[test]
    fn a_hole_stays_open() {
        let mug = include_str!("../../../../assets/avatars/mug.svg");
        let relief = Relief::new(mug);
        assert!(relief.u(74., 53.) < 0., "between the cup and its handle");
        assert!(relief.u(83., 53.) > 0. && relief.u(42., 53.) > 0.);
    }
}
