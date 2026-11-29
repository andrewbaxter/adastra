#![cfg(feature = "runtime")]

use {
    adastra::{
        InstanceId,
        InstanceView,
        OpContext,
        ResourceType,
    },
    adastra_exterra::{
        ExterraType,
        Host,
        ResourceDescription,
    },
    serde_json::json,
    std::path::Path,
};

fn ctx(dry: bool) -> OpContext {
    return OpContext {
        node: "db".into(),
        descriptor: String::new(),
        dry: dry,
    };
}

fn fake_db() -> ExterraType {
    let text =
        std::fs::read_to_string(format!("{}/fixtures/fake_db_instance.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let desc: ResourceDescription = serde_json::from_str(&text).unwrap();
    return ExterraType::new(Host::new(None).unwrap(), Path::new("/nonexistent/provider"), desc).unwrap();
}

#[tokio::test]
async fn local_problems_are_reported_before_any_provider_runs() {
    let t = fake_db();
    let no_provider = t.create(&ctx(true), &json!({
        "name": "x"
    })).await.unwrap_err();
    assert!(no_provider.to_string().contains("no `provider` configuration"), "{no_provider}");
    let null_provider = t.create(&ctx(true), &json!({
        "name": "x",
        "provider": null
    })).await.unwrap_err();
    assert!(null_provider.to_string().contains("must be an object"), "{null_provider}");
    let view = InstanceView {
        id: InstanceId(1),
        inputs: json!({
            "name": "x",
            "provider": {
            }
        }),
        outputs: json!({ }),
        provider_state: json!({
            "private": ""
        }),
    };
    let corrupt = t.delete(&ctx(false), &view, &json!({ })).await.unwrap_err();
    assert!(corrupt.to_string().contains("lacks integer `schema_version`"), "{corrupt}");
    let bare_id = t.import(&ctx(false), &json!("db-1")).await.unwrap_err();
    assert!(bare_id.to_string().contains("must be an object with `provider` and `id` or `state`"), "{bare_id}");
    let no_import_provider = t.import(&ctx(false), &json!({
        "id": "db-1"
    })).await.unwrap_err();
    assert!(no_import_provider.to_string().contains("needs an object `provider`"), "{no_import_provider}");
}

#[test]
fn registering_a_type_twice_through_the_host_is_an_error() {
    let text =
        std::fs::read_to_string(format!("{}/fixtures/fake_db_instance.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let desc: ResourceDescription = serde_json::from_str(&text).unwrap();
    let host = Host::new(None).unwrap();
    let mut reg = adastra::Registry::new();
    let bin = Path::new("/nonexistent/provider");
    let ids = host.register_all(&mut reg, bin, vec![desc.clone()]).unwrap();
    assert_eq!(ids, vec![adastra::TypeId::from("exterra:test/fake:fake_db_instance")]);
    let again = host.register_all(&mut reg, bin, vec![desc]).unwrap_err();
    assert!(again.to_string().contains("registered twice"), "{again}");
}
