use std::{cell::RefCell, rc::Rc};

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, point, size};

use super::*;

struct Host {
    input: Entity<Input>,
    events: Events,
    _events: Subscription,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(200.))
            .h(px(120.))
            .line_height(px(20.))
            .child(self.input.clone())
    }
}

type Events = Rc<RefCell<Vec<InputEvent>>>;

fn open(
    cx: &mut TestAppContext,
    build: fn(Input) -> Input,
) -> (Entity<Input>, Events, &mut VisualTestContext) {
    cx.update(init);
    let (host, cx) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| build(Input::new("Placeholder", window, cx)));
        let events = Events::default();
        let log = events.clone();
        let subscription = cx.subscribe(&input, move |_, _, event: &InputEvent, _| {
            log.borrow_mut().push(*event);
        });
        window.focus(&input.focus_handle(cx), cx);
        Host {
            input,
            events,
            _events: subscription,
        }
    });
    cx.run_until_parked();
    let (input, events) =
        cx.read_entity(&host, |host, _| (host.input.clone(), host.events.clone()));
    (input, events, cx)
}

fn text(input: &Entity<Input>, cx: &mut VisualTestContext) -> String {
    cx.read_entity(input, |input, _| input.text().to_owned())
}

fn selection(input: &Entity<Input>, cx: &mut VisualTestContext) -> Range<usize> {
    cx.read_entity(input, |input, _| input.selection.clone())
}

fn paste(text: &str, cx: &mut VisualTestContext) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    cx.dispatch_action(Paste);
}

#[gpui::test]
fn editing_keeps_graphemes_whole(cx: &mut TestAppContext) {
    let (input, events, cx) = open(cx, |input| input);
    // A family joined from three people, and "e" with a combining accent.
    let family = "👨‍👩‍👧";
    cx.simulate_input("a");
    paste(&format!("{family}e\u{301}"), cx);
    cx.simulate_keystrokes("left left");
    assert_eq!(selection(&input, cx), 1..1);
    cx.simulate_keystrokes("shift-right");
    assert_eq!(selection(&input, cx), 1..1 + family.len());
    cx.simulate_keystrokes("backspace");
    assert_eq!(text(&input, cx), "ae\u{301}");
    cx.simulate_keystrokes("end backspace");
    assert_eq!(text(&input, cx), "a");
    assert!(
        events
            .borrow()
            .iter()
            .all(|event| *event == InputEvent::Changed)
    );
}

#[gpui::test]
fn pasted_text_is_cleaned_and_never_submits(cx: &mut TestAppContext) {
    let (input, events, cx) = open(cx, |input| input);
    paste("rm\0 -rf\u{202e}\r\nnow\u{1b}\n", cx);
    assert_eq!(text(&input, cx), "rm -rf now");
    assert_eq!(*events.borrow(), [InputEvent::Changed]);

    paste(&"x".repeat(MAX_BYTES), cx);
    assert_eq!(text(&input, cx), "rm -rf now");

    cx.simulate_keystrokes("enter escape");
    assert_eq!(
        events.borrow()[1..],
        [InputEvent::Submit, InputEvent::Escape]
    );
}

#[gpui::test]
fn undo_groups_words_and_compositions(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input);
    cx.simulate_input("one two");
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "に", None, window, cx);
            input.replace_and_mark_text_in_range(None, "にほ", Some(1..2), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(7..9));
            assert_eq!(
                input.selected_text_range(false, window, cx).unwrap().range,
                8..9
            );
            input.replace_text_in_range(None, "日本", window, cx);
            assert_eq!(input.marked, None);
        })
    });
    assert_eq!(text(&input, cx), "one two日本");
    cx.dispatch_action(Undo);
    assert_eq!(text(&input, cx), "one two");
    cx.dispatch_action(Undo);
    assert_eq!(text(&input, cx), "one ");
    cx.dispatch_action(Redo);
    cx.dispatch_action(Redo);
    assert_eq!(text(&input, cx), "one two日本");
}

#[gpui::test]
fn utf16_ranges_from_the_system_are_bounded(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input);
    cx.simulate_input("a😀b");
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            let mut adjusted = None;
            let text = input.text_for_range(1..3, &mut adjusted, window, cx);
            assert_eq!(text.as_deref(), Some("😀"));
            assert_eq!(input.text_length_utf16(window, cx), Some(4));
            input.replace_text_in_range(Some(3..99), "!", window, cx);
            assert_eq!(input.text(), "a😀!");
        })
    });
}

#[gpui::test]
fn multiline_wraps_moves_and_scrolls(cx: &mut TestAppContext) {
    let (input, events, cx) = open(cx, |input| input.multiline(2..=3));
    cx.simulate_input("abc");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("defgh");
    cx.simulate_keystrokes("up");
    assert_eq!(selection(&input, cx), 3..3);
    // The column survives passing through a shorter line.
    cx.simulate_keystrokes("down");
    assert_eq!(selection(&input, cx), 9..9);
    assert_eq!(text(&input, cx), "abc\ndefgh");
    let height = |input: &Input| input.bounds.size.height;
    assert_eq!(cx.read_entity(&input, |input, _| height(input)), px(40.));

    paste(&"\nline".repeat(20), cx);
    cx.read_entity(&input, |input, _| {
        assert_eq!(height(input), px(60.));
        assert_eq!(input.scroll.y, input.layout.height() - px(60.));
    });
    cx.dispatch_action(Move {
        to: Motion::Start,
        select: false,
    });
    assert_eq!(cx.read_entity(&input, |input, _| input.scroll.y), px(0.));

    let wheel = |y: f32, cx: &mut VisualTestContext| {
        let position = cx.read_entity(&input, |input, _| input.bounds.center());
        cx.simulate_event(ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        });
        cx.read_entity(&input, |input, _| input.scroll.y)
    };
    assert_eq!(wheel(-30., cx), px(30.));
    assert_eq!(wheel(500., cx), px(0.));

    events.borrow_mut().clear();
    cx.simulate_keystrokes("secondary-enter");
    assert_eq!(*events.borrow(), [InputEvent::Submit]);
}

#[gpui::test]
fn short_forms_keep_actions_near_the_text(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input.multiline(2..=4));
    let height =
        |cx: &mut VisualTestContext| cx.read_entity(&input, |input, _| input.bounds.size.height);
    assert_eq!(height(cx), px(40.));
    paste("one\ntwo\nthree\nfour\nfive", cx);
    assert_eq!(height(cx), px(80.));
    cx.simulate_keystrokes("secondary-a backspace");
    assert_eq!(height(cx), px(40.));
}

#[gpui::test]
fn layout_reuse_matches_a_fresh_layout(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input.multiline(1..=9));
    let starts = |input: &Input| input.layout.starts();
    let fresh = |text: &str| -> Vec<usize> {
        let starts = text.match_indices('\n').map(|(ix, _)| ix + 1);
        [0].into_iter().chain(starts).collect()
    };
    for value in [
        "a\na\na",
        "a\na",
        "a\nb\na\na",
        "",
        "\n\n",
        "b\na\nlonger\na",
    ] {
        input.update(cx, |input, cx| input.set_text(value, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.read_entity(&input, |input, _| starts(input)),
            fresh(value),
            "{value:?}"
        );
    }
}

#[gpui::test]
fn mouse_places_drags_and_selects_words(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input);
    cx.simulate_input("hello world");
    let at = |ix: usize, cx: &mut VisualTestContext| {
        cx.read_entity(&input, |input, _| {
            input.bounds.origin + input.position(ix) + point(px(1.), px(5.))
        })
    };
    let (two, seven) = (at(2, cx), at(7, cx));
    cx.simulate_click(two, Modifiers::none());
    assert_eq!(selection(&input, cx), 2..2);

    cx.simulate_mouse_down(two, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(seven, MouseButton::Left, Modifiers::none());
    // Below the input: the drag goes on.
    cx.simulate_mouse_move(
        seven + point(px(0.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(seven, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(two, None, Modifiers::none());
    assert_eq!(selection(&input, cx), 2..7);

    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: seven,
        click_count: 2,
        ..Default::default()
    });
    assert_eq!(selection(&input, cx), 6..11);
    cx.dispatch_action(Copy);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("world"));
}

#[gpui::test]
fn masked_text_stays_private(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, Input::masked);
    cx.simulate_accessibility_activation();
    cx.simulate_input("hunter two");
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    cx.dispatch_action(SelectAll);
    cx.dispatch_action(Cut);
    assert_eq!(text(&input, cx), "hunter two");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("before"));
    cx.simulate_keystrokes("left right");
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            assert_eq!(&*input.shown(), "••••••••••");
            assert!(input.undo.is_empty());
            assert_eq!(input.text_for_range(0..5, &mut None, window, cx), None);
        });
        let tree = window.debug_a11y_tree_json().unwrap_or_default();
        assert!(!tree.contains("hunter"), "{tree}");
    });
}

#[gpui::test]
fn assistive_technology_gets_text_and_caret(cx: &mut TestAppContext) {
    let (_, _, cx) = open(cx, |input| input.multiline(1..=4).label("Notes"));
    cx.simulate_accessibility_activation();
    cx.simulate_input("héllo");
    cx.simulate_keystrokes("enter");
    cx.update(|window, _| {
        let tree = window.debug_a11y_tree_json().unwrap_or_default();
        for part in ["Notes", "héllo\\n", "MultilineTextInput"] {
            assert!(tree.contains(part), "{part} is missing from {tree}");
        }
    });
}

#[gpui::test]
fn an_idle_input_does_not_redraw(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, |input| input);
    cx.simulate_input("x");
    let count = Rc::new(std::cell::Cell::new(0));
    let seen = count.clone();
    let _observe = cx.update(|_, cx| cx.observe(&input, move |_, _| seen.set(seen.get() + 1)));
    cx.simulate_resize(size(px(500.), px(500.)));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(count.get(), 0);
}
