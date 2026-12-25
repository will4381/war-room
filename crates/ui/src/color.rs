//! Color tokens. Color carries state; everything else is neutral.

use gpui::Rgba;

pub const BG: Rgba = hex(0x080808, 1.);
pub const PANEL: Rgba = hex(0x0b0b0b, 1.);
/// Separators, selected rows.
pub const FRAME: Rgba = hex(0x161616, 1.);
pub const TEXT: Rgba = hex(0xdcdcdc, 1.);
pub const MUTED: Rgba = hex(0xdcdcdc, 0.68);
/// The quietest tone that still reads at 4.5:1 on `BG`.
pub const FAINT: Rgba = hex(0xdcdcdc, 0.53);
/// A hovered row or top-level navigation item.
pub const HOVER: Rgba = hex(0xdcdcdc, 0.04);
/// One opaque fill for fields and secondary controls, even on floating panels.
pub const CONTROL: Rgba = hex(0x1b1b1b, 1.);
pub const CONTROL_HOVER: Rgba = hex(0xffffff, 0.11);
/// A selected page tab or toggled icon button.
pub const CONTROL_SELECTED: Rgba = hex(0xffffff, 0.17);
pub const SUCCESS: Rgba = hex(0x22f566, 1.);
/// Needs a person: blocked, failed, destructive. Also the focus ring.
pub const ACTION: Rgba = hex(0xf0682a, 1.);
/// Text links stay distinct from the darker blue working indicator.
pub const LINK: Rgba = hex(0x79baff, 1.);
pub const WORKING: Rgba = hex(0x3f8ae6, 1.);
pub const REVIEW: Rgba = hex(0xe9d73c, 1.);

const fn hex(rgb: u32, a: f32) -> Rgba {
    Rgba {
        r: (rgb >> 16 & 0xff) as f32 / 255.,
        g: (rgb >> 8 & 0xff) as f32 / 255.,
        b: (rgb & 0xff) as f32 / 255.,
        a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(front: Rgba, back: Rgba) -> f32 {
        let luminance = |c: [f32; 3]| {
            let [r, g, b] = c.map(|v| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let over = |f: f32, b: f32| f * front.a + b * (1. - front.a);
        let (front, back) = (
            luminance([
                over(front.r, back.r),
                over(front.g, back.g),
                over(front.b, back.b),
            ]),
            luminance([back.r, back.g, back.b]),
        );
        (front.max(back) + 0.05) / (front.min(back) + 0.05)
    }

    #[test]
    fn text_and_state_colors_are_readable() {
        for color in [TEXT, MUTED, FAINT, SUCCESS, ACTION, LINK, WORKING, REVIEW] {
            for surface in [BG, PANEL] {
                assert!(
                    contrast(color, surface) >= 4.5,
                    "{color:?} is {}",
                    contrast(color, surface)
                );
            }
        }
        for color in [TEXT, MUTED, SUCCESS, ACTION, LINK, WORKING, REVIEW] {
            assert!(contrast(color, FRAME) >= 4.5, "{color:?} on a selected row");
        }
        for surface in [BG, PANEL, FRAME] {
            for (color, fill) in [
                (MUTED, CONTROL),
                (ACTION, CONTROL),
                (TEXT, CONTROL_HOVER),
                (TEXT, CONTROL_SELECTED),
            ] {
                let ratio = contrast(color, surface.blend(fill));
                assert!(ratio >= 4.5, "{color:?} on {fill:?} is {ratio}");
            }
        }
    }
}
