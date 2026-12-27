//! Actions, their keys, and the menus.

use gpui::{Action, App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

use crate::{
    input,
    lists::View,
    updates,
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
        /// Opens the selected task or objective.
        Open,
        /// Undoes the last step inwards: reading, detail, filter, list.
        Back,
        Read,
        /// Space opens the document only when it isn't activating a focused control.
        ReadSelection,
        NextRevision,
        PreviousRevision,
        CopyMarkdown,
        /// Clears a notification from the inbox.
        Clear,
        Commands,
        DocumentActions,
        FocusFilter,
        Facets,
        Workspaces,
        NewTask,
        NewObjective,
        Invite,
        CopyAgentPrompt,
        AddAgent,
        ShowSettings,
        ShowMap,
        ShowOperators,
        ShowBriefing,
        ShowUpdates,
        CheckForUpdates,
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

#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct InspectRecord(pub war_core::Id);

#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct FromBriefing(pub war_core::Id, pub Option<war_core::intel::Reference>);

/// [`Do`], chosen from the menu. A menu item takes over the key of its action, and a menu must never own a
/// bare letter.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct Choose(pub Verb);

pub fn init(cx: &mut App) {
    /// Single letters and digits, so never while the user types.
    const KEYS: Option<&str> = Some("Room && !Input && !Inspector");
    /// These have no meaning in a single line of text.
    const LIST: Option<&str> = Some("Palette || Filter || Room && !Input");
    const ROOM: Option<&str> = Some("Room");

    let mut keys = vec![
        KeyBinding::new("escape", Back, Some("Inspector")),
        KeyBinding::new("enter", Open, Some("Inspector")),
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
        KeyBinding::new("space", ReadSelection, KEYS),
        KeyBinding::new("cmd-f", FocusFilter, ROOM),
        KeyBinding::new("/", FocusFilter, KEYS),
        KeyBinding::new("cmd-n", NewTask, ROOM),
        KeyBinding::new("n", NewTask, KEYS),
        KeyBinding::new("cmd-shift-n", NewObjective, ROOM),
        KeyBinding::new("shift-n", NewObjective, KEYS),
        KeyBinding::new("cmd-k", Commands, ROOM),
        KeyBinding::new("1", ShowMap, KEYS),
        KeyBinding::new("cmd-1", ShowMap, ROOM),
        KeyBinding::new("3", ShowBriefing, KEYS),
        KeyBinding::new("cmd-3", ShowBriefing, ROOM),
        KeyBinding::new("cmd-shift-b", ShowBriefing, ROOM),
        KeyBinding::new("cmd-shift-p", Commands, ROOM),
        KeyBinding::new("cmd-shift-o", Workspaces, ROOM),
        KeyBinding::new("cmd-shift-c", CopyMarkdown, ROOM),
        KeyBinding::new("cmd-,", ShowSettings, ROOM),
        KeyBinding::new("cmd-r", Reconnect, None),
        KeyBinding::new("alt-cmd-left", Narrower, ROOM),
        KeyBinding::new("alt-cmd-right", Wider, ROOM),
        KeyBinding::new("tab", NextControl, None),
        KeyBinding::new("shift-tab", PreviousControl, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", FullScreen, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
    ];
    for view in [View::Tasks, View::Activity] {
        let menu = ["cmd-2", "cmd-3", "cmd-4"][view as usize];
        keys.push(KeyBinding::new(menu, Go(view), ROOM));
        keys.push(KeyBinding::new(view.key(), Go(view), KEYS));
    }
    for (verb, _, key, ..) in TABLE {
        if !key.is_empty() {
            keys.push(KeyBinding::new(key, Do(verb), KEYS));
        }
    }
    cx.bind_keys(keys);
    crate::strategy::init(cx);

    cx.on_action(|_: &CheckForUpdates, cx| updates::ask(cx));
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
}

pub fn set_menus(cx: &mut App) {
    let verb = |verb: Verb| MenuItem::action(verb.label(), Choose(verb));
    cx.set_menus([
        Menu::new("War Room").items([
            MenuItem::action("Check for Updates…", CheckForUpdates),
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
            MenuItem::action("New Objective", NewObjective),
            MenuItem::separator(),
            MenuItem::action("Copy Invite Link", Invite),
            MenuItem::action("Copy Agent Prompt", CopyAgentPrompt),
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
        Menu::new("Task").items([verb(Verb::Claim), verb(Verb::Renew), verb(Verb::Release)]),
        Menu::new("View").items([
            MenuItem::action("Objectives", ShowMap),
            MenuItem::action("Tasks", Go(View::Tasks)),
            MenuItem::action("Needs you", ShowBriefing),
            MenuItem::action("Updates", ShowUpdates),
            MenuItem::action("All messages", Go(View::Inbox)),
            MenuItem::action("Activity", Go(View::Activity)),
            MenuItem::action("Agent activity", ShowOperators),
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
