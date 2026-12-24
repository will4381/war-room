//! Actions, their keys, and the menus.

use gpui::{Action, App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

use war_core::Verdict;

use crate::{
    input,
    lists::View,
    verbs::{Do, TABLE, Verb},
};

actions!(
    room,
    [
        Up,
        Down,
        PageUp,
        PageDown,
        Home,
        End,
        /// Moves from the list to the detail, or opens the selected project.
        Open,
        /// Undoes the last step inwards: reading, detail, filter, list.
        Back,
        Read,
        NextRevision,
        PreviousRevision,
        CopyMarkdown,
        /// Clears a notification from the inbox.
        Clear,
        Commands,
        FocusFilter,
        Facets,
        Workspaces,
        NewTask,
        NewProject,
        Invite,
        AddAgent,
        ShowSettings,
        Reconnect,
        Narrower,
        Wider,
        NextControl,
        PreviousControl,
        CloseWindow,
        Minimize,
        Zoom,
        FullScreen,
        Hide,
        HideOthers,
        ShowAll,
        Quit,
    ]
);

/// Shows one of the four lists.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct Go(pub View);

/// [`Do`], chosen from the menu. A menu item takes over the key of its action, and a menu must never own a
/// bare letter.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct Choose(pub Verb);

/// Chooses the verdict of the review that is being written.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct SetVerdict(pub Verdict);

pub fn init(cx: &mut App) {
    /// Single letters and digits, so never while the user types.
    const KEYS: Option<&str> = Some("Room && !Input");
    /// These have no meaning in a single line of text.
    const LIST: Option<&str> = Some("Palette || Filter || Room && !Input");
    const ROOM: Option<&str> = Some("Room");
    const COMPOSE: Option<&str> = Some("Compose");

    let mut keys = vec![
        KeyBinding::new("up", Up, LIST),
        KeyBinding::new("down", Down, LIST),
        KeyBinding::new("ctrl-p", Up, LIST),
        KeyBinding::new("ctrl-n", Down, LIST),
        KeyBinding::new("pageup", PageUp, LIST),
        KeyBinding::new("pagedown", PageDown, LIST),
        KeyBinding::new("k", Up, KEYS),
        KeyBinding::new("j", Down, KEYS),
        KeyBinding::new("home", Home, KEYS),
        KeyBinding::new("end", End, KEYS),
        KeyBinding::new("cmd-up", Home, KEYS),
        KeyBinding::new("cmd-down", End, KEYS),
        KeyBinding::new("enter", Open, KEYS),
        KeyBinding::new("right", Open, KEYS),
        KeyBinding::new("left", Back, KEYS),
        KeyBinding::new("escape", Back, KEYS),
        KeyBinding::new("]", NextRevision, KEYS),
        KeyBinding::new("[", PreviousRevision, KEYS),
        KeyBinding::new("x", Clear, KEYS),
        KeyBinding::new("backspace", Clear, KEYS),
        KeyBinding::new("f", Facets, KEYS),
        // The first key of an action is the one that the menu shows and owns.
        KeyBinding::new("cmd-enter", Read, KEYS),
        KeyBinding::new("space", Read, KEYS),
        KeyBinding::new("cmd-f", FocusFilter, ROOM),
        KeyBinding::new("/", FocusFilter, KEYS),
        KeyBinding::new("cmd-n", NewTask, ROOM),
        KeyBinding::new("n", NewTask, KEYS),
        KeyBinding::new("cmd-shift-n", NewProject, ROOM),
        KeyBinding::new("shift-n", NewProject, KEYS),
        KeyBinding::new("cmd-k", Commands, ROOM),
        KeyBinding::new("cmd-shift-p", Commands, ROOM),
        KeyBinding::new("cmd-shift-o", Workspaces, ROOM),
        KeyBinding::new("cmd-shift-c", CopyMarkdown, ROOM),
        KeyBinding::new("cmd-,", ShowSettings, ROOM),
        KeyBinding::new("cmd-r", Reconnect, None),
        KeyBinding::new("alt-cmd-left", Narrower, ROOM),
        KeyBinding::new("alt-cmd-right", Wider, ROOM),
        KeyBinding::new("cmd-shift-a", SetVerdict(Verdict::Approved), COMPOSE),
        KeyBinding::new(
            "cmd-shift-r",
            SetVerdict(Verdict::ChangesRequested),
            COMPOSE,
        ),
        KeyBinding::new("cmd-shift-m", SetVerdict(Verdict::Commented), COMPOSE),
        KeyBinding::new("tab", NextControl, None),
        KeyBinding::new("shift-tab", PreviousControl, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", FullScreen, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
    ];
    for view in View::ALL {
        let menu = ["cmd-1", "cmd-2", "cmd-3", "cmd-4"][view as usize];
        keys.push(KeyBinding::new(menu, Go(view), ROOM));
        keys.push(KeyBinding::new(view.key(), Go(view), KEYS));
    }
    for (verb, _, key, ..) in TABLE {
        if !key.is_empty() {
            keys.push(KeyBinding::new(key, Do(verb), KEYS));
        }
    }
    cx.bind_keys(keys);

    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
}

pub fn set_menus(cx: &mut App) {
    let verb = |verb: Verb| MenuItem::action(verb.label(), Choose(verb));
    cx.set_menus([
        Menu::new("War Room").items([
            MenuItem::action("Settings…", ShowSettings),
            MenuItem::action("Switch Workspace…", Workspaces),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide War Room", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit War Room", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Task", NewTask),
            MenuItem::action("New Project", NewProject),
            MenuItem::separator(),
            MenuItem::action("Invite Someone…", Invite),
            MenuItem::action("Add Agent…", AddAgent),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Copy as Markdown", CopyMarkdown),
            MenuItem::action("Filter", FocusFilter),
        ]),
        Menu::new("Task").items([
            verb(Verb::Answer),
            verb(Verb::Review),
            verb(Verb::Submit),
            verb(Verb::Claim),
            verb(Verb::Complete),
            MenuItem::separator(),
            verb(Verb::Comment),
            verb(Verb::Ask),
            verb(Verb::RequestReview),
            MenuItem::separator(),
            verb(Verb::Edit),
            verb(Verb::Assign),
            verb(Verb::Move),
            verb(Verb::Prioritize),
            MenuItem::separator(),
            verb(Verb::Reopen),
            verb(Verb::Cancel),
        ]),
        Menu::new("View").items([
            MenuItem::action("Inbox", Go(View::Inbox)),
            MenuItem::action("Projects", Go(View::Projects)),
            MenuItem::action("Tasks", Go(View::Tasks)),
            MenuItem::action("Activity", Go(View::Activity)),
            MenuItem::separator(),
            MenuItem::action("Read", Read),
            MenuItem::action("All Commands", Commands),
            MenuItem::action("Reconnect", Reconnect),
            MenuItem::separator(),
            MenuItem::action("Narrower List", Narrower),
            MenuItem::action("Wider List", Wider),
            MenuItem::action("Enter Full Screen", FullScreen),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
    ]);
}
