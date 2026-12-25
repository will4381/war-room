//! Subscribe before reading the first page. The inbox is the source of truth:
//! a reconnect, an event or an expiring lease can change it without a new assignment.

use super::{
    connection, present,
    wake::{Listener, Next},
};
use crate::args::Wake;
use crate::output::{Code, Error, Out, Result, json_line, print};
use crate::render;
use crate::session::{Ctx, Place, Session, keys, unexpected};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};
use war_client::{Client, Mode, Start, Status, Update};
use war_core::{ActivityKind, Change, InboxItem, Millis, limits};
use war_protocol::{Query, QueryResult};

pub(super) struct Page {
    pub items: Vec<InboxItem>,
    pub next: Option<String>,
    seq: i64,
    refresh_at: Option<Millis>,
}

pub(super) async fn page(
    client: &Client,
    all: bool,
    limit: Option<usize>,
    after: Option<String>,
) -> Result<Page> {
    let query = Query::Inbox {
        include_acked: all,
        limit,
        after: after.clone(),
    };
    let QueryResult::Inbox {
        items,
        next,
        seq,
        refresh_at,
    } = client.query(query).await?
    else {
        return Err(unexpected());
    };
    if after.is_some() && seq == 0 {
        return Err(Error::new(
            Code::Internal,
            "this server does not support inbox paging",
        ));
    }
    if let Some(cursor) = next.as_deref()
        && (items.is_empty()
            || Some(cursor) == after.as_deref()
            || cursor.is_empty()
            || cursor.len() > 160
            || !cursor
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b)))
    {
        return Err(unexpected());
    }
    Ok(Page {
        items,
        next,
        seq,
        refresh_at,
    })
}

pub(super) async fn show(
    s: &Session,
    all: bool,
    limit: Option<usize>,
    after: Option<String>,
) -> Result<Out> {
    let page = page(&s.client, all, limit, after).await?;
    let mut human = render::inbox(&page.items, &s.people, s.now());
    if let Some(next) = &page.next {
        let include = if all { " --all" } else { "" };
        human.push_str(&format!(
            "\nMore items with war inbox{include} --after={next}\n"
        ));
    }
    Ok(Out::new(
        json!({ "items": present(s, page.items), "next": page.next, "seq": page.seq }),
        human,
    ))
}

pub(super) fn emit(row: Value) -> Result<()> {
    print(&(json_line(&row) + "\n"))
}

pub(super) async fn wait(
    ctx: &Ctx,
    all: bool,
    limit: Option<usize>,
    count: Option<u64>,
    wake: Option<Wake>,
) -> Result<()> {
    let (place, key) = if let Some(id) = wake.as_ref().and_then(|w| w.id.as_deref()) {
        super::agent_key(ctx, id)?
    } else {
        if wake.is_some() {
            Listener::validate_scope(ctx)?;
        }
        let place = ctx.place()?;
        let key = keys()?.load(&place.identity)?;
        (place, key)
    };
    let mut listener = wake
        .map(|args| Listener::open(ctx, &place, &key, args))
        .transpose()?;
    let interruptible = listener.is_some();
    let client = ctx
        .connect(
            &place,
            key,
            Start::Authenticate,
            Mode::Watch { since: None },
        )
        .await?;
    let mut updates = client.updates();
    // Coalesce notifications while a query is running. A Watch socket stops reading
    // if events back up, so keep draining it even while waiting for query replies.
    let (notify, changed) = watch::channel(0_u64);
    let listen = async {
        while let Some(update) = updates.next().await {
            let directory_changed = match update {
                Update::Presence { .. } => continue,
                Update::Status(Status::Closed { error }) => {
                    return Err(error.unwrap_or(war_client::Error::Closed).into());
                }
                Update::Status(Status::Ready) | Update::Reset { .. } => true,
                Update::Status(status) => {
                    emit(connection(&status))?;
                    continue;
                }
                Update::Event(event) if event.activity.kind == ActivityKind::CommentAdded => {
                    continue;
                }
                Update::Event(event) => event
                    .changes
                    .iter()
                    .any(|c| matches!(c, Change::Identity(_) | Change::Member(_))),
            };
            notify.send_modify(|directory| *directory += u64::from(directory_changed));
        }
        Err(war_client::Error::Closed.into())
    };
    let result = tokio::select! {
        biased;
        result = listen => result,
        _ = tokio::signal::ctrl_c(), if interruptible => Ok(()),
        result = follow(&client, &place, changed, all, limit, count, listener.as_mut()) => result,
    };
    client.close().await;
    result
}

// Only idempotent reads are retried. Timeouts during an outage must not stop
// the listener. A closed or revoked session ends the other branch of select!.
pub(super) async fn read<T>(request: impl AsyncFn() -> Result<T>) -> Result<T> {
    loop {
        match request().await {
            Err(e) if e.code == Code::Unavailable => sleep(Duration::from_millis(500)).await,
            result => return result,
        }
    }
}

async fn follow(
    client: &Client,
    place: &Place,
    mut changed: watch::Receiver<u64>,
    all: bool,
    limit: Option<usize>,
    mut left: Option<u64>,
    mut listener: Option<&mut Listener>,
) -> Result<()> {
    let limit = limit.or(Some(limits::QUERY_LIMIT_MAX));
    let mut current = BTreeMap::new();
    let members = async || Session::new(client.clone(), place.clone()).await;
    let mut generation = *changed.borrow_and_update();
    let mut s = read(members).await?;
    let mut announce = true;
    loop {
        let updated = *changed.borrow_and_update();
        if updated != generation {
            s = read(members).await?;
            generation = updated;
            announce = true;
        }
        let mut seen = BTreeSet::new();
        let mut pending = Vec::new();
        let mut after = None;
        let mut first_seq = None;
        let mut refresh_at = None;
        let mut next_scan = Instant::now();
        let seq = loop {
            let page = read(async || page(client, all, limit, after.clone()).await).await?;
            if page.seq == 0 {
                return Err(Error::new(
                    Code::Internal,
                    "this server does not support inbox --wait",
                ));
            }
            next_scan += Duration::from_millis(250);
            first_seq.get_or_insert(page.seq);
            refresh_at = refresh_at.into_iter().chain(page.refresh_at).min();
            for item in page.items {
                if listener.is_some() {
                    pending.push(item);
                    continue;
                }
                seen.insert(item.id.clone());
                if current.get(&item.id) == Some(&item) {
                    continue;
                }
                emit(json!({"type": "item", "seq": page.seq, "item": present(&s, &item)}))?;
                current.insert(item.id.clone(), item);
                if let Some(n) = &mut left {
                    *n -= 1;
                    if *n == 0 {
                        return Ok(());
                    }
                }
            }
            after = page.next;
            if after.is_none() {
                break page.seq;
            }
        };
        // Never infer removals from pages on opposite sides of a write or lease expiry.
        if first_seq == Some(seq) && refresh_at.is_none_or(|at| at > client.server_now()) {
            for id in current.keys().filter(|id| !seen.contains(*id)) {
                emit(json!({"type": "removed", "seq": seq, "id": id}))?;
            }
            current.retain(|id, _| seen.contains(id));
            if let Some(wake) = listener.as_mut() {
                wake.begin(&s, &pending)?;
            }
            if announce {
                emit(json!({"type": "ready", "seq": seq}))?;
                announce = false;
            }
            if let Some(wake) = listener.as_mut() {
                // A write during paging can remove or redirect a request. Give
                // the runner one item at a time, then scan again from the top.
                if changed.has_changed().unwrap_or(true) {
                    sleep_until(next_scan).await;
                    continue;
                }
                match wake.step(&s, pending, seq, &changed).await? {
                    Next::Stop => return Ok(()),
                    Next::Rescan => {
                        sleep_until(next_scan).await;
                        continue;
                    }
                    Next::Wait => {}
                }
            }
            if let Some(at) = refresh_at {
                let delay = at.saturating_sub(client.server_now()).max(0) as u64;
                let _ = tokio::time::timeout(Duration::from_millis(delay), changed.changed()).await;
            } else {
                let _ = changed.changed().await;
            }
        }
        // Coalesce bursts within the Worker budget of five inbox queries per second.
        // No timer is needed for an idle workspace with no outstanding leases.
        sleep_until(next_scan).await;
    }
}
