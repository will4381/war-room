use super::*;

fn stage(peer: &mut Peer, file: &str, index: u32, bytes: &[u8]) -> Result<()> {
    peer.read();
    peer.say(&ClientMessage::StageFile {
        request_id: "part".into(),
        file_id: file.into(),
        index,
        data: files::encode(bytes),
    });
    match peer.read().remove(0) {
        ServerMessage::Reply { result, .. } if *result == QueryResult::Staged => Ok(()),
        ServerMessage::Error { error, .. } => Err(error),
        _ => panic!("unexpected file response"),
    }
}

fn attach(task: &str, data: &[u8]) -> Command {
    Command::AttachFile {
        task_id: task.into(),
        attachment: Attachment {
            name: "Design 1.png".into(),
            bytes: data.len() as u32,
            sha256: files::hash(data),
        },
    }
}

fn part(file: &str, index: u32) -> Query {
    Query::FilePart {
        file_id: file.into(),
        index,
    }
}

#[test]
fn parts_are_private_until_the_verified_comment_commits() {
    let world = World::new();
    let mut admin = world.found();
    let mut teammate = admin.admit();
    let task = admin.task("Design review");
    let file = world.op();
    let mut binary = vec![0xf3; files::PART_BYTES];
    binary.extend([0, 255, 1]);
    let cmd = attach(&task, &binary);
    stage(&mut admin, &file, 0, &binary[..files::PART_BYTES]).unwrap();
    stage(&mut admin, &file, 0, &binary[..files::PART_BYTES]).unwrap();
    assert_eq!(
        code(stage(&mut admin, &file, 0, b"changed")),
        ErrorCode::Conflict
    );
    assert_eq!(code(teammate.ask(part(&file, 0))), ErrorCode::NotFound);
    assert_eq!(code(admin.ask(part(&file, 0))), ErrorCode::NotFound);
    assert_eq!(code(admin.command(&file, cmd.clone())), ErrorCode::Invalid);
    stage(&mut admin, &file, 1, &binary[files::PART_BYTES..]).unwrap();
    // Knowing the ID gives another member no authority to publish our upload.
    assert_eq!(
        code(teammate.command(&file, cmd.clone())),
        ErrorCode::Invalid
    );
    let mut corrupt = binary.clone();
    corrupt[0] ^= 1;
    assert_eq!(
        code(admin.command(&file, attach(&task, &corrupt))),
        ErrorCode::Invalid
    );
    assert_eq!(admin.state.tasks[&task].comment_count, 0);
    let (event, duplicate) = admin.command(&file, cmd.clone()).unwrap();
    assert!(!duplicate);
    assert!(encode(&event).unwrap().len() < 4096);
    assert_eq!(admin.state.tasks[&task].comment_count, 1);
    let comment = &admin.state.comments[&file];
    assert_eq!(
        comment.attachment.as_ref().unwrap().sha256,
        files::hash(&binary)
    );
    assert_eq!(
        code(stage(&mut admin, &file, 0, b"edit")),
        ErrorCode::Conflict
    );
    stage(&mut admin, &file, 1, &binary[files::PART_BYTES..]).unwrap();
    assert!(admin.command(&file, cmd).unwrap().1);
    assert_eq!(admin.state.tasks[&task].comment_count, 1);
    let mut downloaded = vec![];
    for index in 0..2 {
        let QueryResult::FilePart { data, .. } = teammate.ask(part(&file, index)).unwrap() else {
            panic!()
        };
        downloaded.extend(files::decode(index, &data).unwrap());
    }
    assert_eq!(downloaded, binary);
    assert_eq!(code(teammate.ask(part(&file, 2))), ErrorCode::NotFound);
    assert_eq!(
        code(admin.ask(Query::Export {
            cursor: None,
            files: false
        })),
        ErrorCode::UnsupportedVersion
    );
    assert!(matches!(
        admin.ask(Query::Export {
            cursor: None,
            files: true
        }),
        Ok(QueryResult::Export(_))
    ));
}

#[test]
fn staging_checks_permissions_size_and_expiry() {
    let world = World::new();
    let mut admin = world.found();
    let key = agent();
    admin
        .run(Command::AuthorizeAgent {
            identity: key.public().clone(),
            label: "Reading".into(),
            capabilities: [Capability::Work].into(),
            expires_at: None,
        })
        .unwrap();
    let mut bot = world.login(&key, Sync::None);
    let file = world.op();
    let task = admin.task("File requests");
    assert_eq!(code(stage(&mut bot, &file, 0, b"x")), ErrorCode::Forbidden);
    assert_eq!(
        code(stage(&mut admin, &file, files::MAX_PARTS, b"x")),
        ErrorCode::Invalid
    );
    assert_eq!(
        code(stage(&mut admin, &file, 0, &vec![0; files::PART_BYTES + 1])),
        ErrorCode::Invalid
    );
    stage(&mut admin, &file, 0, b"x").unwrap();
    world.wait(3_601_000);
    assert_eq!(
        code(admin.command(&file, attach(&task, b"x"))),
        ErrorCode::Invalid
    );
    stage(&mut admin, &file, 0, b"new").unwrap();
    admin.command(&file, attach(&task, b"new")).unwrap();
    assert!(matches!(
        bot.ask(part(&file, 0)),
        Ok(QueryResult::FilePart { .. })
    ));
    admin
        .run(Command::RevokeIdentity {
            identity_id: key.public().id.clone(),
        })
        .unwrap();
    assert_eq!(bot.closed(), Some(close::REVOKED));
}

#[test]
fn opening_an_existing_workspace_migrates_files_without_rewriting_history() {
    let world = World::new();
    let mut admin = world.found();
    let task = admin.task("Original task");
    let note = admin
        .run(Command::AddComment {
            task_id: task.clone(),
            body: "Written before attachments".into(),
        })
        .unwrap()
        .op_id;
    let seq = admin.state.seq;
    // In-memory fixture only. The first migration used the same task and comment
    // records, with the optional attachment field absent.
    world
        .0
        .sqlite
        .execute_batch(
            "DROP TABLE file_parts;
                        DROP INDEX activity_timeline;
                        DROP TABLE operators;
                        DROP TABLE strategy;
                        DROP TABLE intelligence;
                        DROP TABLE sealed_contributions;
                        DELETE FROM schema_version WHERE version > 1;",
        )
        .unwrap();
    let mut reopened = world.login(&admin.key, Sync::Snapshot);
    assert_eq!(reopened.state.seq, seq);
    // Snapshots carry only the count. The task query reads the original JSON.
    let QueryResult::Task(page) = reopened.ask(Query::Task { task: task.clone() }).unwrap() else {
        panic!()
    };
    let [comment] = page.comments.as_slice() else {
        panic!()
    };
    assert_eq!(comment.id, note);
    assert_eq!(comment.body, "Written before attachments");
    assert!(comment.attachment.is_none());
    let file = world.op();
    stage(&mut reopened, &file, 0, b"Migration").unwrap();
    reopened
        .command(&file, attach(&task, b"Migration"))
        .unwrap();
    let mut again = world.login(&admin.key, Sync::Snapshot);
    assert_eq!(again.state.seq, seq + 1);
    assert_eq!(again.state.tasks[&task].comment_count, 2);
    assert!(again.state.activity.iter().any(|event| {
        event.subject_id == file && event.attachment_name.as_deref() == Some("Design 1.png")
    }));
    let QueryResult::FilePart { data, .. } = again.ask(part(&file, 0)).unwrap() else {
        panic!()
    };
    assert_eq!(files::decode(0, &data).unwrap(), b"Migration");
}
