//! Run the same download path as the installed app, without executing a downloaded file.

use super::harness::Team;
use std::{env, fs, path::PathBuf};
use war_client::release;
use war_core::ErrorCode;
use war_protocol::Query;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_release_is_private_and_leaves_the_workspace_unchanged() {
    let team = Team::assemble().await;
    let member = &team.alex.client;
    let before = member.state().seq;
    let target = release::target();
    let part = |version: &str| Query::ReleasePart {
        target: target.clone(),
        version: version.into(),
        index: 0,
    };
    for query in [
        Query::Release {
            target: target.clone(),
        },
        part("0.1.0"),
    ] {
        let error = team.alexs_agent.client.query(query).await.unwrap_err();
        assert_eq!(error.code(), Some(ErrorCode::Forbidden));
    }
    let invalid = member.query(part("../latest")).await.unwrap_err();
    assert_eq!(invalid.code(), Some(ErrorCode::Invalid));
    let expected = env::var_os("WAR_TEST_BUNDLE").map(PathBuf::from);
    let newest = release::latest(member).await.unwrap();
    if let Some(release) = newest {
        assert_eq!(release.target, target);
        assert!(
            release::download(member, &release.version)
                .await
                .unwrap()
                .is_none()
        );
        let candidate = release::download(member, "0.0.0").await.unwrap().unwrap();
        let path = candidate.path().to_owned();
        let signature = path.with_extension("warroom.sig");
        assert_eq!(candidate.version(), release.version);
        assert_eq!(fs::metadata(&path).unwrap().len(), release.bytes);
        assert_eq!(fs::read_to_string(&signature).unwrap(), release.signature);
        if let Some(original) = expected {
            assert_eq!(path.file_name(), original.file_name());
            assert!(fs::read(&path).unwrap() == fs::read(&original).unwrap());
            assert!(
                fs::read(&signature).unwrap()
                    == fs::read(original.with_extension("warroom.sig")).unwrap()
            );
        }
        drop(candidate);
        assert!(!path.exists() && !signature.exists());
    } else {
        assert!(expected.is_none(), "expected a staged release for {target}");
    }
    assert_eq!(member.state().seq, before);
}
