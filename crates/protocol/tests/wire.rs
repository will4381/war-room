use serde_json::json;
use war_core::*;
use war_protocol::*;

fn actor() -> Actor {
    Actor {
        member_id: "m".into(),
        identity_id: "i".into(),
        kind: ActorKind::Human,
    }
}

fn comment(n: usize, bytes: usize) -> Comment {
    Comment {
        id: format!("c{n:04}"),
        task_id: "t".into(),
        author: actor(),
        attachment: None,
        body: "x".repeat(bytes),
        created_at: (n / 2) as i64, // pairs share a timestamp
    }
}

fn task() -> Task {
    serde_json::from_value(json!({
        "id": "t", "number": 1, "project_id": null, "title": "T", "body": "", "priority": "normal",
        "status": "open", "creator": actor(), "assignee": null, "assigned_by": null,
        "assigned_at": null, "claim": null, "worker": null, "latest_version": 0,
        "submitted_at": null, "blocking_questions": 0, "question_count": 0, "comment_count": 0,
        "created_at": 0, "updated_at": 0, "closed_by": null, "closed_at": null, "resolution": null,
    }))
    .unwrap()
}

/// The JSON shapes other implementations and old clients rely on.
#[test]
fn wire_format_is_frozen() {
    let cases: Vec<(ClientMessage, serde_json::Value)> = vec![
        (
            ClientMessage::Command {
                op_id: "op-1".into(),
                command: Command::ClaimTask {
                    task_id: "t".into(),
                    lease_ms: None,
                },
            },
            json!({"command": {"op_id": "op-1", "command": {"claim_task": {"task_id": "t", "lease_ms": null}}}}),
        ),
        (
            ClientMessage::Query {
                request_id: "r".into(),
                query: Query::Status,
            },
            json!({"query": {"request_id": "r", "query": "status"}}),
        ),
        (
            ClientMessage::Resync {
                sync: Sync::Since(7),
            },
            json!({"resync": {"sync": {"since": 7}}}),
        ),
        (
            ClientMessage::Presence(PresenceUpdate::default()),
            json!({"presence": {"status": "online", "task_id": null}}),
        ),
    ];
    for (message, value) in cases {
        assert_eq!(serde_json::to_value(&message).unwrap(), value);
        assert_eq!(
            decode::<ClientMessage>(&encode(&message).unwrap()).unwrap(),
            message
        );
    }

    // Optional fields may be omitted.
    let message = r##"{"command":{"op_id":"o","command":{"submit_work":{"task_id":"t","body":"# Hi","reviewers":[null]}}}}"##;
    let ClientMessage::Command {
        command:
            Command::SubmitWork {
                reviewers,
                claim_id,
                ..
            },
        ..
    } = decode(message).unwrap()
    else {
        panic!()
    };
    assert_eq!((reviewers, claim_id), (vec![None], None));

    // Codes added later still parse.
    let error = r#"{"error":{"error":{"code":"added_later","message":"m"}}}"#;
    let ServerMessage::Error {
        reply_to: None,
        error,
    } = decode(error).unwrap()
    else {
        panic!()
    };
    assert_eq!(error.code, ErrorCode::Unknown);
}

#[test]
fn releases_on_the_wire() {
    let query = |value| serde_json::from_value::<Query>(value).unwrap();
    let target = "macos-aarch64".to_owned();
    assert_eq!(
        query(json!({"release": {"target": "macos-aarch64"}})),
        Query::Release {
            target: target.clone()
        }
    );
    let part = json!({"release_part": {"target": "macos-aarch64", "version": "1.2.3", "index": 7}});
    let version = "1.2.3".to_owned();
    assert_eq!(
        query(part),
        Query::ReleasePart {
            target: target.clone(),
            version: version.clone(),
            index: 7
        }
    );
    for index in [json!(-1), json!(1.5), json!(1u64 << 32)] {
        let part = json!({"release_part": {"target": "t", "version": "v", "index": index}});
        assert!(serde_json::from_value::<Query>(part).is_err());
    }

    let release = Release {
        target,
        version,
        bytes: 9,
        signature: "s".into(),
    };
    for (result, value) in [
        (QueryResult::Release(None), json!({"release": null})),
        (
            QueryResult::Release(Some(release)),
            json!({"release": {"target": "macos-aarch64", "version": "1.2.3", "bytes": 9, "signature": "s"}}),
        ),
        (
            QueryResult::ReleasePart("AAAA".into()),
            json!({"release_part": "AAAA"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&result).unwrap(), value);
        assert_eq!(
            serde_json::from_value::<QueryResult>(value).unwrap(),
            result
        );
    }

    // A full part fits one message.
    let full = "A".repeat(RELEASE_PART_BYTES.div_ceil(3) * 4);
    let reply = ServerMessage::Reply {
        request_id: "r".repeat(limits::ID_MAX),
        result: Box::new(QueryResult::ReleasePart(full)),
    };
    assert!(encode(&reply).unwrap().len() < MAX_MESSAGE_BYTES);
}

#[test]
fn hostile_frames_are_rejected_with_structured_errors() {
    for bad in [
        "",
        "ping",
        "{}",
        r#"{"nope":{}}"#,
        r#"{"command":{"op_id":1}}"#,
    ] {
        assert_eq!(
            decode::<ClientMessage>(bad).unwrap_err().code,
            ErrorCode::Invalid
        );
    }
    let algorithm = r#"{"authenticate":{"proof":{"identity":{"id":"i","algorithm":"none","public_key":"k"},"signature":"s"}}}"#;
    assert_eq!(
        decode::<ClientMessage>(algorithm).unwrap_err().code,
        ErrorCode::Invalid
    );
    let deep = "[".repeat(200_000);
    assert_eq!(
        decode::<ClientMessage>(&deep).unwrap_err().code,
        ErrorCode::Invalid
    );
    let large = " ".repeat(MAX_MESSAGE_BYTES + 1);
    assert_eq!(
        decode::<ClientMessage>(&large).unwrap_err().code,
        ErrorCode::LimitExceeded
    );
}

#[test]
fn snapshots_split_into_bounded_ordered_pages() {
    let one = snapshot_pages(3, [], vec![]);
    assert_eq!(
        (one.len(), one[0].first, one[0].last, one[0].seq),
        (1, true, true, 3)
    );

    let changes = (0..1_200).map(|n| Change::Comment(comment(n, if n < 100 { 16_000 } else { 1 })));
    let pages = snapshot_pages(3, changes, vec![]);
    assert!(pages.len() > 4);
    assert!(pages.iter().all(|p| p.changes.len() <= PAGE_RECORDS));
    assert!(
        pages
            .iter()
            .all(|p| encode(p).unwrap().len() < PAGE_BYTES + 16 * 1024)
    );
    assert_eq!(pages.iter().filter(|p| p.first).count(), 1);
    assert_eq!(pages.iter().filter(|p| p.last).count(), 1);
    let mut state = State::default();
    let finished: Vec<bool> = pages.into_iter().map(|p| state.load_page(p)).collect();
    assert!(finished.iter().rev().skip(1).all(|done| !done) && finished[finished.len() - 1]);
    assert_eq!(state.comments.len(), 1_200);
}

#[test]
fn task_history_pages_cover_everything_once() {
    let detail = TaskDetail {
        investigation: None,
        task: task(),
        submissions: vec![],
        reviews: vec![],
        questions: vec![],
        comments: (0..101).map(|n| comment(n, 15_000)).collect(),
        older: None,
    };
    let mut cursor: Option<String> = None;
    let mut seen = vec![];
    loop {
        let page = page_task_detail(detail.clone(), cursor.as_deref()).unwrap();
        assert!(encode(&page).unwrap().len() < PAGE_BYTES + 16 * 1024);
        assert!(
            page.comments
                .is_sorted_by_key(|c| (c.created_at, c.id.clone()))
        );
        seen.splice(0..0, page.comments.iter().map(|c| c.id.clone()));
        cursor = page.older;
        if cursor.is_none() {
            break;
        }
    }
    let all: Vec<_> = detail.comments.iter().map(|c| c.id.clone()).collect();
    assert_eq!(seen, all);
    assert!(page_task_detail(detail, Some("junk")).is_err());
}

#[test]
fn backups_become_bounded_parent_first_commands() {
    let submission = |n: usize| Submission {
        id: format!("s{n}"),
        task_id: "t".into(),
        version: n as u32,
        author: actor(),
        title: "T".into(),
        body_bytes: 200_000,
        created_at: 0,
    };
    let export = WorkspaceExport {
        format: WorkspaceExport::FORMAT,
        files: Default::default(),
        exported_at: 0,
        seq: 9,
        changes: (1..=6)
            .map(|n| Change::Submission(submission(n)))
            .chain([Change::Task(task())])
            .collect(),
        bodies: (1..=6)
            .map(|n| SubmissionBody {
                submission_id: format!("s{n}"),
                markdown: "x".repeat(200_000),
            })
            .collect(),
        activity: vec![],
    };
    let commands = restore_commands(export.clone()).unwrap();
    assert_eq!(commands.last(), Some(&Command::FinishRestore));
    let mut order = vec![];
    for command in &commands {
        assert!(encode(command).unwrap().len() < MAX_MESSAGE_BYTES);
        if let Command::Restore { changes, bodies } = command {
            order.extend(changes.iter().map(Change::rank));
            let submissions = changes
                .iter()
                .filter(|c| matches!(c, Change::Submission(_)));
            assert_eq!(submissions.count(), bodies.len());
        }
    }
    assert!(commands.len() > 3 && order.is_sorted());

    let missing = WorkspaceExport {
        bodies: vec![],
        ..export.clone()
    };
    assert_eq!(
        restore_commands(missing).unwrap_err().code,
        ErrorCode::Invalid
    );
    let future = WorkspaceExport {
        format: 2,
        ..export
    };
    assert_eq!(
        restore_commands(future).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );
}

/// Removing somebody must work whatever they hold: `limits` promise that even
/// the largest revocation fits one stored row and one message.
#[test]
fn the_largest_revocation_fits_a_row_and_a_message() {
    const ROW_MAX: usize = 2_000_000;
    let long = |tag: &str, n: usize| format!("{tag}{n:0>width$}", width = limits::ID_MAX - 1);
    let fp = |n: usize| format!("{n:0>width$}", width = limits::FINGERPRINT_LEN);
    // JSON writes this control character with six bytes, and a quote with two.
    let text = "\u{1}".repeat(limits::TEXT_MAX);
    let quotes = |n| "\"".repeat(n);
    let at = i64::MAX / 2;
    let mut state = State::default();
    let member = |id: &str| Member {
        id: id.into(),
        name: quotes(limits::NAME_MAX),
        role: Role::Admin,
        joined_at: at,
        revoked_at: None,
    };
    let (admin, victim) = (long("a", 0), long("v", 0));
    state.put(Change::Workspace(Workspace {
        id: "w".into(),
        name: "W".into(),
        created_at: 0,
        restoring: false,
    }));
    state.put(Change::Member(member(&admin)));
    state.put(Change::Member(member(&victim)));
    let identity = |n: usize, member_id: &str, kind| Identity {
        public: PublicIdentity {
            id: fp(n),
            algorithm: Algorithm::Ed25519,
            public_key: "k".repeat(43),
        },
        member_id: member_id.into(),
        kind,
        label: quotes(limits::NAME_MAX),
        capabilities: Capability::all(),
        authorized_by: "i".repeat(limits::ID_MAX),
        created_at: at,
        expires_at: Some(i64::MAX),
        revoked_at: None,
    };
    state.put(Change::Identity(identity(0, &admin, ActorKind::Human)));
    for n in 1..=limits::KEYS_PER_MEMBER {
        state.put(Change::Identity(identity(n, &victim, ActorKind::Agent)));
    }
    let holder = state.identities[&fp(1)].actor();
    let target = Some(holder.as_target());
    let command = |state: &mut State, by: &str, n: usize, command| {
        let op = Op {
            op_id: format!("{n:0>width$}", width = limits::OP_ID_MAX),
            identity_id: by.into(),
            seq: state.seq + 1,
            now: at,
        };
        let event = decide(state, &op, command)?.event;
        state.apply(&event);
        Ok::<_, DomainError>(event)
    };

    let mut claims = 0;
    for n in 0..=limits::CLAIMS_PER_MEMBER {
        let work = Task {
            id: long("t", n),
            number: limits::TASKS_MAX,
            title: quotes(limits::TITLE_MAX),
            body: text.clone(),
            creator: holder.clone(),
            assignee: target.clone(),
            assigned_by: Some(holder.clone()),
            assigned_at: Some(at),
            worker: Some(holder.clone()),
            latest_version: 1,
            submitted_at: Some(at),
            comment_count: limits::COMMENTS_PER_TASK,
            created_at: at,
            closed_by: Some(holder.clone()),
            closed_at: Some(at),
            ..task()
        };
        let review = Review {
            id: long("r", n),
            task_id: work.id.clone(),
            submission_id: long("s", n),
            submission_version: 1,
            author: state.identities[&fp(0)].actor(),
            requested_by: holder.clone(),
            reviewer: target.clone(),
            instructions: text.clone(),
            status: ReviewStatus::Pending,
            claim: None,
            outcome: None,
            created_at: at,
        };
        let next = match n % 2 {
            0 => Command::ClaimTask {
                task_id: work.id.clone(),
                lease_ms: Some(limits::LEASE_MAX_MS),
            },
            _ => Command::ClaimReview {
                review_id: review.id.clone(),
                lease_ms: Some(limits::LEASE_MAX_MS),
            },
        };
        state.put(Change::Task(work));
        state.put(Change::Review(review));
        match command(&mut state, &fp(1), n, next) {
            Ok(_) => claims += 1,
            Err(e) => assert_eq!(e.code, ErrorCode::LimitExceeded),
        }
    }
    assert_eq!(claims, limits::CLAIMS_PER_MEMBER);

    let everything = 1 + limits::KEYS_PER_MEMBER + claims;
    let revoke = Command::RevokeMember { member_id: victim };
    let event = command(&mut state, &fp(0), 99, revoke).unwrap();
    assert_eq!(event.changes.len(), everything);
    let ack = ServerMessage::Ack {
        event: event.clone(),
        duplicate: false,
    };
    let bytes = encode(&ack).unwrap().len();
    println!("largest revocation: {bytes} bytes");
    assert!(bytes > ROW_MAX / 2, "the records are not at their largest");
    assert!(bytes < ROW_MAX.min(MAX_MESSAGE_BYTES), "{bytes} bytes");
    let events = ServerMessage::Events {
        events: vec![event],
    };
    decode::<ServerMessage>(&encode(&events).unwrap()).unwrap();
}
