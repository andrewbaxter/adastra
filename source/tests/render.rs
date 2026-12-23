use {
    adastra::{
        render::Lines,
        *,
    },
    serde_json::json,
};

#[test]
fn diffs_render_as_signed_trees() {
    let report = DiffReport { actions: vec![Action::Create(CreateAction {
        node: NodeId::new("net"),
        descriptor: "vpc network".into(),
        inputs: Value::Object(
            [
                ("cidr".to_string(), Value::from(json!("10.0.0.0/16"))),
                ("disks".to_string(), Value::from(json!([{
                    "gb": 10
                }, []]))),
                ("owner".to_string(), Value::Unknown),
                ("tags".to_string(), Value::from(json!({ }))),
            ].into(),
        ),
        changes: vec![],
        replaces: None,
        forced: false,
    }), Action::Update(UpdateAction {
        node: NodeId::new("vm"),
        descriptor: "compute instance".into(),
        instance: InstanceId(2),
        inputs: Value::Null,
        changes: vec![Change {
            path: Path::from(["template", "removed"]),
            before: Some(true.into()),
            after: None,
            sensitive: false,
        }, Change {
            path: Path::from(["template", "image"]),
            before: Some("old".into()),
            after: Some("new".into()),
            sensitive: false,
        }, Change {
            path: Path::from(["size"]),
            before: Some(1.into()),
            after: Some(2.into()),
            sensitive: false,
        }, Change {
            path: Path::from(["template", "env", "token"]),
            before: Some(Value::Redacted(None)),
            after: Some(Value::Redacted(None)),
            sensitive: true,
        }],
    }), Action::Create(CreateAction {
        node: NodeId::new("w"),
        descriptor: "worker".into(),
        inputs: Value::Null,
        changes: vec![Change {
            path: Path::root(),
            before: None,
            after: Some(Value::from(json!({
                "size": 2
            }))),
            sensitive: false,
        }],
        replaces: Some(InstanceId(3)),
        forced: true,
    }), Action::Delete(DeleteAction {
        node: NodeId::new("disk"),
        descriptor: String::new(),
        instance: InstanceId(4),
    }), Action::Forget(ForgetAction {
        node: NodeId::new("old"),
        descriptor: "old thing".into(),
    })] };
    let expected = r#"+ vpc network (net): create
+     cidr: "10.0.0.0/16"
+     disks:
+       0:
+         gb: 10
+       1: []
+     owner: (known after apply)
+     tags: {}

~ compute instance (vm #2): update
-     size: 1
+     size: 2
      template:
        env:
-         token: (sensitive)
+         token: (sensitive)
-       image: "old"
+       image: "new"
-       removed: true

± worker (w #3): replace (forced)
+     size: 2

- disk #4: delete

  old thing (old): forget
"#;
    let lines = Lines::diff(&report);
    assert_eq!(lines.text(false), expected);
    let markdown =
        expected
            .replace("~ compute instance (vm #2): update", "! compute instance (vm #2): update")
            .replace("± worker (w #3): replace (forced)", "! worker (w #3): replace (forced)");
    assert_eq!(lines.markdown(), format!("```diff\n{markdown}```\n"));
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(serde_json::from_str::<DiffReport>(&json).unwrap(), report, "plans round-trip through json");
    assert_eq!(serde_json::to_value(&report).unwrap()["actions"][3], json!({
        "action": "delete",
        "descriptor": "",
        "instance": 4,
        "node": "disk",
    }));
    assert!(lines.text(true).contains("\x1b[33m~ compute instance (vm #2): update\x1b[0m"), "{}", lines.text(true));
    assert!(lines.text(true).contains("\n      template:\n"), "context lines are not coloured");
    assert_eq!(Lines::diff(&DiffReport::default()).text(false), "  no changes\n");
}

#[test]
fn markdown_fences_outlast_backticks_in_values() {
    let report = DiffReport { actions: vec![Action::Create(CreateAction {
        node: NodeId::new("doc"),
        descriptor: String::new(),
        inputs: Value::Object([("body".to_string(), Value::from("```oops````"))].into()),
        changes: vec![],
        replaces: None,
        forced: false,
    })] };
    let md = Lines::diff(&report).markdown();
    assert!(md.starts_with("`````diff\n"), "{md}");
    assert!(md.ends_with("\n`````\n"), "{md}");
}
