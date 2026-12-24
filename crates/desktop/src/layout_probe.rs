//! GPUI's debug selectors are absent from optimized tests. Record the same
//! rectangles there with a non-interactive, absolutely positioned canvas.
//! Neither path adds layout work to an installed application.

use gpui::{InteractiveElement, ParentElement};

pub(crate) trait LayoutProbe: ParentElement + InteractiveElement + Sized {
    fn layout_probe(self, name: &'static str) -> Self {
        #[cfg(all(test, not(debug_assertions)))]
        return self.child(optimized::marker(name));
        #[cfg(not(all(test, not(debug_assertions))))]
        self.debug_selector(|| name.into())
    }
}
impl<T: ParentElement + InteractiveElement> LayoutProbe for T {}

#[cfg(test)]
pub(crate) fn bounds(
    cx: &mut gpui::VisualTestContext,
    name: &'static str,
) -> Option<gpui::Bounds<gpui::Pixels>> {
    #[cfg(debug_assertions)]
    return cx.debug_bounds(name);
    #[cfg(not(debug_assertions))]
    optimized::bounds(cx, name)
}

#[cfg(all(test, not(debug_assertions)))]
mod optimized {
    use gpui::{
        Bounds, Global, IntoElement, Pixels, Styled, VisualTestContext, WeakEntity, WindowId,
        canvas,
    };
    use std::collections::HashMap;

    type Marker = (WeakEntity<()>, Bounds<Pixels>);
    #[derive(Default)]
    struct Layout(HashMap<(WindowId, &'static str), Marker>);
    impl Global for Layout {}

    pub(super) fn marker(name: &'static str) -> impl IntoElement {
        canvas(
            move |rect, window, cx| {
                // Let GPUI expire a measurement as soon as the element disappears.
                let alive = window.use_keyed_state(name, cx, |_, _| ());
                let key = (window.window_handle().window_id(), name);
                cx.default_global::<Layout>()
                    .0
                    .insert(key, (alive.downgrade(), rect));
            },
            |_, _, _, _| (),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    pub(super) fn bounds(cx: &mut VisualTestContext, name: &'static str) -> Option<Bounds<Pixels>> {
        cx.update(|window, cx| {
            let key = (window.window_handle().window_id(), name);
            let (alive, rect) = cx.try_global::<Layout>()?.0.get(&key)?;
            alive.upgrade().map(|_| *rect)
        })
    }
}
