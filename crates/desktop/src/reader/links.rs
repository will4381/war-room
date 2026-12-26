//! Detect references only in prose. The real destination is always available on hover and to VoiceOver.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;
use url::Url;
use war_client::{Destination, Location};

use crate::{input::is_unsafe, session::Session};

/// Avoid creating thousands of tab stops for a generated log.
pub(super) const MAX_LINKS: usize = 256;

pub(super) fn is_thread(url: &str) -> bool {
    url.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("t3-thread"))
}

/// Local thread IDs aren't useful to other readers. Keep the name in
/// "Workstream · Title (address)" and a short label for a standalone address.
/// Run only on prose, never on the Markdown being stored or copied.
pub(super) fn thread_text(text: &str) -> Option<String> {
    static THREAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)t3-thread://[^\s<>()"`“”]+"#).unwrap());
    if !text.contains("://") {
        return None;
    }
    let mut start = 0;
    let mut out = String::new();
    for m in THREAD.find_iter(text) {
        let before = &text[start..m.start()];
        if before.ends_with(|c: char| !c.is_whitespace() && !"([“‘\"'".contains(c)) {
            continue;
        }
        if let Some(label) = before.strip_suffix('(')
            && label.ends_with(char::is_whitespace)
            && text[m.end()..].starts_with(')')
        {
            out.push_str(label.trim_end_matches([' ', '\t']));
            start = m.end() + 1;
        } else {
            out.push_str(before);
            out.push_str("T3 thread");
            start = m.start() + trim_end(m.as_str()).len();
        }
    }
    if start == 0 {
        return None;
    }
    out.push_str(&text[start..]);
    Some(out)
}

pub(crate) fn task_number(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('#')?;
    let n = digits.parse().ok()?;
    ((1..=war_core::limits::TASKS_MAX).contains(&n) && n.to_string() == digits).then_some(n)
}

pub(crate) fn opens(url: &str) -> bool {
    if url.len() > 8192
        || url.contains(|c: char| c.is_whitespace() || c.is_control() || is_unsafe(c) || c == '\\')
    {
        return false;
    }
    if task_number(url).is_some() || Location::parse(url).is_some() {
        return true;
    }
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "http" | "https" => {
            url.split_once("://")
                .is_some_and(|(_, rest)| !rest.starts_with('/'))
                && parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
        }
        "mailto" => {
            !parsed.path().is_empty()
                && !url.to_ascii_lowercase().contains("%0a")
                && !url.to_ascii_lowercase().contains("%0d")
        }
        _ => false,
    }
}

pub(crate) fn activate(url: &str, cx: &mut gpui::App) {
    if let Some(location) = Location::parse(url) {
        Session::global(cx).update(cx, |s, cx| s.open_location(location, cx));
    } else if let Some(n) = task_number(url) {
        Session::global(cx).update(cx, |s, cx| s.navigate(Destination::Task(n), cx));
    } else if opens(url) {
        cx.open_url(url);
    }
}

// Tokenize before trimming punctuation. Balanced parentheses belong to URLs such as Wiki paths.
static CANDIDATES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i:https?://|warroom://|www\.|github\.com/)[^\s<>"\x60“”]+|[a-zA-Z0-9][a-zA-Z0-9-]{0,38}/[a-zA-Z0-9_.-]{1,100}#[1-9][0-9]{0,9}|#[1-9][0-9]{0,4}"#
).unwrap()
});

fn trim_end(s: &str) -> &str {
    let mut round = s
        .matches(')')
        .count()
        .saturating_sub(s.matches('(').count());
    let mut square = s
        .matches(']')
        .count()
        .saturating_sub(s.matches('[').count());
    s.trim_end_matches(|c| match c {
        '.' | ',' | '!' | '?' | ':' | ';' | '\'' | '’' | '}' | '。' | '，' => true,
        ')' if round > 0 => {
            round -= 1;
            true
        }
        ']' if square > 0 => {
            square -= 1;
            true
        }
        _ => false,
    })
}

pub(super) fn references(text: &str) -> impl Iterator<Item = (usize, &str, Cow<'_, str>)> {
    CANDIDATES.find_iter(text).filter_map(|m| {
        let start = m.start();
        if text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || "_/@#.-".contains(c))
        {
            return None;
        }
        let shown = trim_end(m.as_str());
        let lower = |prefix: &str| {
            shown
                .get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        };
        let href = if lower("www.") || lower("github.com/") {
            Cow::Owned(format!("https://{shown}"))
        } else if shown.contains("://") {
            Cow::Borrowed(shown)
        } else {
            if text[m.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                return None;
            }
            match shown.split_once('#')? {
                ("", _) => Cow::Borrowed(shown),
                (repo, n) if !repo.ends_with("/.") && !repo.ends_with("/..") => {
                    Cow::Owned(format!("https://github.com/{repo}/issues/{n}"))
                }
                _ => return None,
            }
        };
        opens(&href).then_some((start, shown, href))
    })
}

/// Collapse only exact GitHub permalinks. Preserve custom Markdown labels and line anchors.
pub(super) fn label(href: &str) -> Option<String> {
    if let Some(location) = Location::parse(href) {
        return Some(match location.destination {
            Destination::Project(_) => "War Room project".to_owned(),
            Destination::Task(n) => format!("Task #{n}"),
            Destination::Revision(n, v) => format!("Task #{n} · revision {v}"),
            Destination::Entry(n, _) => format!("Task #{n} · entry"),
        });
    }
    let path = href
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/');
    let mut parts = path.split('/');
    let (owner, repo, kind, n) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || ![owner, repo].iter().all(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        || !n.bytes().all(|b| b.is_ascii_digit())
        || n.starts_with('0')
        || n.parse::<u64>().ok()? == 0
    {
        return None;
    }
    match kind {
        "pull" => Some(format!("PR {owner}/{repo}#{n}")),
        "issues" => Some(format!("{owner}/{repo}#{n}")),
        _ => None,
    }
}
