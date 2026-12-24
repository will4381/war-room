//! Private keys are never overwritten, lost or shown.
#![cfg(not(target_family = "wasm"))]

mod common;

use common::{TestStore, profile};
use keyring_core::{Error as KeyringError, mock};
use war_core::ActorKind;
use war_identity::{IdentityStore, ProfileName, RecoveryError, StoreError};

const PASSWORD: &str = "correct horse battery staple";

#[test]
fn profiles_are_separate_and_never_overwritten() {
    let store = TestStore::new();
    let (me, bot) = (profile("default"), profile("ci-bot"));
    assert!(matches!(
        store.load(&me),
        Err(StoreError::ProfileNotFound(_))
    ));

    let mine = store.create(&me, ActorKind::Human).unwrap();
    let agent = store.create(&bot, ActorKind::Agent).unwrap();
    assert_ne!(mine.public(), agent.public());
    assert_eq!(store.list().unwrap(), [bot.clone(), me.clone()]);

    let again = store.create(&me, ActorKind::Agent);
    assert!(matches!(again, Err(StoreError::ProfileExists(_))));
    let loaded = store.load(&me).unwrap();
    assert_eq!(
        (loaded.public(), loaded.kind()),
        (mine.public(), ActorKind::Human)
    );
    assert_eq!(store.load(&bot).unwrap().kind(), ActorKind::Agent);

    // Deleting needs the key's own identity.
    let wrong = store.delete(&me, agent.public());
    assert!(matches!(wrong, Err(StoreError::KeyMismatch(_))));
    store.delete(&me, mine.public()).unwrap();
    assert!(matches!(
        store.load(&me),
        Err(StoreError::ProfileNotFound(_))
    ));
    assert_eq!(store.load(&bot).unwrap().public(), agent.public());
}

#[test]
fn concurrent_creation_makes_exactly_one_key() {
    let store = TestStore::new();
    let lock = store.directory.join("state/lock");
    let created: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                // A separate store, as in a separate process.
                let store = IdentityStore::with_backend(store.backend.clone(), &lock);
                scope.spawn(move || store.create(&profile("default"), ActorKind::Human))
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|t| t.join().unwrap().ok())
            .collect()
    });
    assert_eq!(created.len(), 1);
    assert_eq!(
        store.load(&profile("default")).unwrap().public(),
        created[0].public()
    );
}

#[test]
fn damaged_or_unreadable_keys_are_not_replaced() {
    let store = TestStore::new();
    let name = profile("default");
    let entry = store
        .backend
        .build("war-room.identity", "default", None)
        .unwrap();

    for bytes in [
        vec![],
        vec![1; 10],
        vec![2; 34],
        vec![1; 35],
        [vec![1, 3], vec![0; 32]].concat(),
    ] {
        entry.set_secret(&bytes).unwrap();
        let error = store.create(&name, ActorKind::Human).unwrap_err();
        assert!(matches!(error, StoreError::DamagedKey(_)));
        assert_eq!(entry.get_secret().unwrap(), bytes);
    }

    // The store fails while holding the raw secret. The error must not repeat it.
    let mock: &mock::Cred = entry.as_any().downcast_ref().unwrap();
    mock.set_error(KeyringError::BadEncoding(b"SECRET".to_vec()));
    let error = store.create(&name, ActorKind::Human).unwrap_err();
    assert!(matches!(error, StoreError::Unavailable(_)));
    let shown = format!("{error} {error:?}");
    assert!(
        !shown.contains("SECRET") && !shown.contains("83, 69"),
        "{shown}"
    );
}

#[test]
fn rotation_survives_interruption() {
    let store = TestStore::new();
    let name = profile("default");
    let old = store.create(&name, ActorKind::Agent).unwrap();

    let rotation = store.begin_rotation(&name).unwrap();
    assert_eq!(rotation.current.public(), old.public());
    assert_ne!(rotation.next.public(), old.public());
    assert_eq!(rotation.next.kind(), ActorKind::Agent);
    // Until it is committed the old key is in use, and beginning again resumes.
    assert_eq!(store.load(&name).unwrap().public(), old.public());
    assert_eq!(
        store.begin_rotation(&name).unwrap().next.public(),
        rotation.next.public()
    );
    for refused in [
        store.delete(&name, old.public()).unwrap_err(),
        store.export_recovery(&name, PASSWORD).unwrap_err(),
    ] {
        assert!(matches!(refused, StoreError::RotationPending(_)));
    }
    let wrong = store.commit_rotation(&name, old.public());
    assert!(matches!(wrong, Err(StoreError::KeyMismatch(_))));

    let next = rotation.next.public();
    for _ in 0..2 {
        assert_eq!(store.commit_rotation(&name, next).unwrap().public(), next);
    }
    assert_eq!(store.load(&name).unwrap().public(), next);

    // Cancelling keeps the current key.
    assert!(matches!(
        store.cancel_rotation(&name),
        Err(StoreError::NoRotation(_))
    ));
    let abandoned = store.begin_rotation(&name).unwrap().next;
    store.cancel_rotation(&name).unwrap();
    assert_eq!(store.load(&name).unwrap().public(), next);
    let gone = store.commit_rotation(&name, abandoned.public());
    assert!(matches!(gone, Err(StoreError::NoRotation(_))));
}

#[test]
fn recovery_restores_the_same_key_and_rejects_anything_else() {
    let store = TestStore::new();
    let (source, target) = (profile("source"), profile("target"));
    let original = store.create(&source, ActorKind::Agent).unwrap();
    let code = store.export_recovery(&source, PASSWORD).unwrap();
    assert!(code.starts_with("warrecovery1."));
    // Fresh salt and nonce every time
    assert_ne!(code, store.export_recovery(&source, PASSWORD).unwrap());

    let restore = |code: &str, password: &str| match store.import_recovery(&target, code, password)
    {
        Err(StoreError::Recovery(error)) => error,
        other => panic!("unexpected {other:?}"),
    };
    let unreadable = RecoveryError::WrongPasswordOrDamaged;
    assert_eq!(restore(&code, "correct horse battery stable"), unreadable);
    // One changed character in the salt, the nonce, the ciphertext and the tag
    for position in [14, 40, 75, 125] {
        let mut damaged = code.clone();
        let replacement = if &code[position..=position] == "A" {
            "B"
        } else {
            "A"
        };
        damaged.replace_range(position..=position, replacement);
        assert_eq!(restore(&damaged, PASSWORD), unreadable, "at {position}");
    }
    for malformed in [
        "",
        "warrecovery1.",
        &code[..code.len() - 1],
        &format!("{code}A"),
        &code.replace("warrecovery1", "warrecovery2"),
        &format!("{}!", &code[..code.len() - 1]),
        &"A".repeat(1_000_000),
    ] {
        assert_eq!(restore(malformed, PASSWORD), RecoveryError::Malformed);
    }
    assert_eq!(
        restore(&code, &"x".repeat(2000)),
        RecoveryError::PasswordTooLong
    );
    let short = store.export_recovery(&source, "elevenchars");
    assert!(matches!(
        short,
        Err(StoreError::Recovery(RecoveryError::PasswordTooShort))
    ));

    let restored = store
        .import_recovery(&target, &format!("{code}\n"), PASSWORD)
        .unwrap();
    assert_eq!(
        (restored.public(), restored.kind()),
        (original.public(), ActorKind::Agent)
    );
    let again = store.import_recovery(&target, &code, PASSWORD);
    assert!(matches!(again, Err(StoreError::ProfileExists(_))));
}

#[test]
fn secrets_are_neither_printed_nor_written_to_disk() {
    let store = TestStore::new();
    let name = profile("default");
    let key = store.create(&name, ActorKind::Human).unwrap();
    let entry = store
        .backend
        .build("war-room.identity", "default", None)
        .unwrap();
    let seed = &entry.get_secret().unwrap()[2..];

    let shown = format!("{key:?} {:?}", store.begin_rotation(&name).unwrap());
    let decimal = format!("{seed:?}");
    assert!(!shown.contains(decimal.trim_matches(['[', ']'])), "{shown}");
    assert!(shown.contains(&key.public().id));

    let files: Vec<_> = std::fs::read_dir(store.directory.join("state"))
        .unwrap()
        .collect();
    assert_eq!(files.len(), 1);
    assert_eq!(
        std::fs::read(store.directory.join("state/lock")).unwrap(),
        b""
    );
}

#[test]
fn profile_names_are_strict() {
    for good in ["default", "a", "0", "ci-bot.v2_x", &"a".repeat(64)] {
        assert_eq!(good.parse::<ProfileName>().unwrap().as_str(), good);
    }
    for bad in [
        "",
        "-a",
        ".a",
        "A",
        "a b",
        "a/b",
        "ü",
        "a\n",
        &"a".repeat(65),
    ] {
        assert!(bad.parse::<ProfileName>().is_err(), "{bad:?}");
    }
}

/// Uses the real OS credential store with a throwaway profile, and removes it again.
/// Run it by hand: `cargo test -p war-identity --test store -- --ignored`
#[test]
#[ignore = "writes to the login Keychain or Secret Service"]
fn os_credential_store_round_trip() {
    let store = IdentityStore::open().unwrap();
    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let name = profile(&format!("selftest-{:x}", u64::from_ne_bytes(random)));

    let created = store.create(&name, ActorKind::Human).unwrap();
    let checks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_eq!(store.load(&name).unwrap().public(), created.public());
        assert!(store.list().unwrap().contains(&name));
        let again = store.create(&name, ActorKind::Human);
        assert!(matches!(again, Err(StoreError::ProfileExists(_))));
        let next = store.begin_rotation(&name).unwrap().next;
        store.commit_rotation(&name, next.public()).unwrap();
    }));
    let current = store.load(&name).unwrap();
    store.delete(&name, current.public()).unwrap();
    checks.unwrap();
    assert!(matches!(
        store.load(&name),
        Err(StoreError::ProfileNotFound(_))
    ));
}
