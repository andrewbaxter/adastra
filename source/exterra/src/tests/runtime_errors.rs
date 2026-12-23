use {
    adastra::{
        InstanceId,
        InstanceView,
        NodeId,
        OpContext,
        OpError,
        ResourceType,
        Value,
    },
    crate::{
        Host,
        runtime::ExterraType,
        schema::ResourceDescription,
    },
    serde_json::json,
    std::path::Path,
};

fn ctx(dry: bool, provider_config: Value) -> OpContext {
    return OpContext {
        node: NodeId::new("db"),
        descriptor: String::new(),
        dry: dry,
        provider_config: provider_config,
    };
}

#[tokio::test]
async fn failures_carry_the_provider_output_logged_while_they_ran() {
    let text =
        std::fs::read_to_string(format!("{}/fixtures/fake_db_instance.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let desc: ResourceDescription = serde_json::from_str(&text).unwrap();
    let host = Host::new(None).unwrap();
    let t = ExterraType::new(host.clone(), Path::new("/nonexistent/provider"), desc).unwrap();
    let line = |engine: &str, level: exterra::LogLevel, message: &str| exterra::ProviderLog {
        engine: engine.to_string(),
        fields: serde_json::Map::new(),
        level: level,
        message: message.to_string(),
    };
    host.recent.lock().unwrap().record(&line("provider", exterra::LogLevel::Error, "from an earlier operation"));
    let failed = t.logged(async {
        let mut recent = host.recent.lock().unwrap();
        recent.record(&line("provider", exterra::LogLevel::Debug, "Authorization: Bearer secret"));
        recent.record(&line("provider", exterra::LogLevel::Warn, "quota is low"));
        recent.record(&line("other", exterra::LogLevel::Error, "another provider"));
        recent.record(&line("provider", exterra::LogLevel::Error, "panic: boom"));
        return Err::<(), _>(OpError::Failed("create failed".into()));
    }).await.unwrap_err();
    assert_eq!(failed.to_string(), "create failed\nprovider logged:\n  warn: quota is low\n  error: panic: boom");
    let quiet = t.logged(async {
        return Err::<(), _>(OpError::Failed("no output".into()));
    }).await.unwrap_err();
    assert_eq!(quiet.to_string(), "no output");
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
    let inputs = json!({
        "name": "x"
    });
    let unresolved = t.create(&ctx(false, Value::Unknown), &inputs).await.unwrap_err();
    assert!(unresolved.to_string().contains("provider configuration is not resolved"), "{unresolved}");
    let null_provider = t.create(&ctx(true, Value::Null), &inputs).await.unwrap_err();
    assert!(null_provider.to_string().contains("must be an object"), "{null_provider}");
    let no_plan_provider = t.create(&ctx(true, Value::Unknown), &inputs).await.unwrap_err();
    assert!(no_plan_provider.to_string().contains("provider configuration is not resolved"), "{no_plan_provider}");
    let predicted = t.plan(&ctx(true, Value::Unknown), None, &Value::from(inputs.clone())).await.unwrap();
    assert_eq!(predicted.provider_state, Value::Null, "a plan without a provider configuration predicts");
    assert_eq!(predicted.outputs["name"], Value::from("x"));
    assert_eq!(predicted.outputs["id"], Value::Unknown);
    let hidden = t.plan(&ctx(true, Value::Redacted(None)), None, &Value::from(inputs.clone())).await.unwrap();
    assert_eq!(hidden.outputs["name"], Value::from("x"), "a redacted provider configuration simulates");
    let mut secret = Value::from(inputs.clone());
    secret["name"] = Value::Redacted(None);
    let hidden = t.plan(&ctx(true, Value::object()), None, &secret).await.unwrap();
    assert_eq!(hidden.outputs["name"], Value::Redacted(None), "a redacted input simulates");
    let asked = t.plan(&ctx(true, Value::object()), None, &Value::from(inputs.clone())).await.unwrap_err();
    assert!(asked.to_string().contains("/nonexistent/provider"), "a plan asks the provider: {asked}");
    let view = InstanceView {
        id: InstanceId(1),
        inputs: inputs.clone(),
        outputs: json!({ }),
        provider_state: json!({
            "private": ""
        }),
    };
    let corrupt = t.delete(&ctx(false, Value::object()), &view, &json!({ })).await.unwrap_err();
    assert!(corrupt.to_string().contains("lacks integer `schema_version`"), "{corrupt}");
    let bare_id = t.import(&ctx(false, Value::object()), &json!("db-1")).await.unwrap_err();
    assert!(bare_id.to_string().contains("must be an object with `id` or `state`"), "{bare_id}");
    let no_import_provider = t.import(&ctx(false, Value::Unknown), &json!({
        "id": "db-1"
    })).await.unwrap_err();
    assert!(no_import_provider.to_string().contains("not resolved"), "{no_import_provider}");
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
    assert_eq!(ids, vec![adastra::TypeId::new("exterra:fake:fake_db_instance")]);
    let again = host.register_all(&mut reg, bin, vec![desc]).unwrap_err();
    assert!(again.to_string().contains("registered twice"), "{again}");
}
