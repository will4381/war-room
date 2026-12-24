use gpui::{Hsla, Styled, Svg, px, svg};

macro_rules! icons {
    ($($variant:ident => $name:literal,)*) => {
        /// Relative Design fill icons with an outlined magnifier for search.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant,)* }

        impl Icon {
            pub const ALL: &[Icon] = &[$(Icon::$variant,)*];

            pub(crate) fn path(self) -> &'static str {
                match self { $(Icon::$variant => concat!("icons/", $name, ".svg"),)* }
            }

            pub(crate) fn svg(self) -> &'static [u8] {
                match self {
                    $(Icon::$variant => include_bytes!(concat!("../../../assets/icons/", $name, ".svg")),)*
                }
            }
        }
    };
}

icons! {
    Activity => "activity",
    AlertCircle => "alert-circle",
    AlertTriangle => "alert-triangle",
    Archive => "archive",
    ArrowDown => "arrow-down",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUp => "arrow-up",
    ArrowUpRight => "arrow-up-right",
    AtSign => "at-sign",
    Bell => "bell",
    BellOff => "bell-off",
    BookOpen => "book-open",
    Bookmark => "bookmark",
    Bot => "bot",
    Chat => "chat",
    ChatDots => "chat-dots",
    Check => "check",
    CheckCircle => "check-circle",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    ChevronUp => "chevron-up",
    ChevronsUpDown => "chevrons-up-down",
    Circle => "circle",
    CircleDashed => "circle-dashed",
    Clock => "clock",
    Code => "code",
    Command => "command",
    Copy => "copy",
    CornerDownLeft => "corner-down-left",
    Cpu => "cpu",
    Cross => "cross",
    CrossCircle => "cross-circle",
    Download => "download",
    ExternalLink => "external-link",
    Eye => "eye",
    EyeOff => "eye-off",
    File => "file",
    FileCode => "file-code",
    FileText => "file-text",
    Filter => "filter",
    Fingerprint => "fingerprint",
    Folder => "folder",
    FolderOpen => "folder-open",
    GitBranch => "git-branch",
    GitCommit => "git-commit",
    GitMerge => "git-merge",
    GitPullRequest => "git-pull-request",
    Globe => "globe",
    Hash => "hash",
    Heading => "heading",
    HelpCircle => "help-circle",
    History => "history",
    Inbox => "inbox",
    Key => "key",
    Laptop => "laptop",
    Link => "link",
    List => "list",
    ListChecks => "list-checks",
    Lock => "lock",
    LogOut => "log-out",
    Menu => "menu",
    Minus => "minus",
    MoreHorizontal => "more-horizontal",
    Network => "network",
    Notebook => "notebook",
    Paperclip => "paperclip",
    Pause => "pause",
    Pencil => "pencil",
    Pin => "pin",
    Play => "play",
    Plus => "plus",
    Power => "power",
    Quote => "quote",
    Refresh => "refresh",
    Reply => "reply",
    Search => "search",
    Send => "send",
    Server => "server",
    Settings => "settings",
    ShieldCheck => "shield-check",
    Sidebar => "sidebar",
    SidebarRight => "sidebar-right",
    Sliders => "sliders",
    Smartphone => "smartphone",
    Stop => "stop",
    Terminal => "terminal",
    Trash => "trash",
    Undo => "undo",
    Unlock => "unlock",
    Upload => "upload",
    User => "user",
    UserGroup => "user-group",
    UserPlus => "user-plus",
    WifiOff => "wifi-off",
    Zap => "zap",
}

/// A 14 px icon that does not shrink. GPUI icons do not inherit text color, so it is an argument.
pub fn icon(icon: Icon, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(icon.path())
        .size(px(14.))
        .flex_none()
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_has_an_open_lens() {
        let search = std::str::from_utf8(Icon::Search.svg()).unwrap();
        assert!(search.contains("<circle ") && search.contains(r#"stroke="currentColor""#));
        assert_eq!(search.matches("fill=").count(), 1);
        assert!(search.contains(r#"fill="none""#));
    }

    #[test]
    fn every_icon_file_is_listed_static_and_scalable() {
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icons");
        let mut files: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                format!(
                    "icons/{}",
                    entry.unwrap().file_name().into_string().unwrap()
                )
            })
            .collect();
        files.sort();
        let mut listed: Vec<_> = Icon::ALL.iter().map(|icon| icon.path()).collect();
        listed.sort();
        assert_eq!(files, listed);

        for icon in Icon::ALL {
            let svg = std::str::from_utf8(icon.svg()).unwrap();
            assert!(
                svg.starts_with("<svg ") && svg.contains("viewBox=\"0 0 24 24\""),
                "{icon:?}"
            );
            for banned in [
                "<script",
                "<style",
                "<animate",
                "<image",
                "<foreignObject",
                "href",
                "var(",
                " on",
                "style=",
                "class=",
                // GPUI's SVG parser ignores it, so the dashes beside it would show.
                "pathLength",
            ] {
                assert!(!svg.contains(banned), "{icon:?} contains {banned}");
            }
        }
    }
}
