#![cfg(feature = "s3")]

use adastra::{
    s3::{
        S3Config,
        S3Store,
    },
    *,
};

#[test]
fn key_parts_are_checked() {
    let config = S3Config {
        access_key_id: "id".into(),
        secret_access_key: "secret".into(),
        session_token: None,
        endpoint: Some("https://storage.googleapis.com".into()),
        region: "auto".into(),
    };
    assert!(S3Store::new(config.clone(), "b", ["env", "prod"]).is_ok());
    for bad in [vec![], vec!["a/b"], vec![""], vec![".."]] {
        assert!(S3Store::new(config.clone(), "b", bad.clone()).is_err(), "{bad:?}");
    }
    assert!(S3Store::new(config, "a/b", ["env"]).is_err());
}

#[tokio::test]
async fn state_round_trips_with_locking_and_conflicts() {
    let Ok(bucket) = std::env::var("ADASTRA_TEST_S3_BUCKET") else {
        eprintln!("skipped: set ADASTRA_TEST_S3_BUCKET and the AWS_* variables to test against a real service");
        return;
    };
    let run = format!("{}-{}", std::process::id(), getrandom::u64().unwrap());
    let store = S3Store::from_env(&bucket, ["adastra-test", run.as_str(), "state"]).unwrap();
    let (state, empty) = store.load().await.unwrap();
    assert_eq!(empty, Revision(None));
    assert!(state.nodes.is_empty());
    let mut state = State::new();
    state.salt();
    let first = store.save(&state, &empty).await.unwrap();
    assert!(matches!(store.save(&state, &empty).await, Err(StoreError::Conflict)), "creating over existing state");
    let (loaded, revision) = store.load().await.unwrap();
    assert_eq!(revision, first);
    assert_eq!(loaded.to_json(), state.to_json());
    let second = store.save(&loaded, &revision).await.unwrap();
    assert!(matches!(store.save(&loaded, &first).await, Err(StoreError::Conflict)), "saving over a newer state");
    store.lock("first").await.unwrap();
    let held = store.lock("second").await.unwrap_err();
    assert!(matches!(held, StoreError:: Locked(ref h) if h.contains("first")), "{held}");
    store.unlock().await.unwrap();
    store.lock("third").await.unwrap();
    store.unlock().await.unwrap();
    store.unlock().await.unwrap();
    assert_eq!(store.load().await.unwrap().1, second);
    store.delete().await.unwrap();
    assert_eq!(store.load().await.unwrap().1, Revision(None));
}
