mod common;

use {
    adastra::*,
    common::*,
    serde_json::json,
};

resource!{
    #[type_id = "fanout"] pub Fanout;
    registration {
        pub net: Option < NodeId >,
    }
    inputs {
        names: Vec < String >,
        size: i64,
    }
    outputs {
        ids: std:: collections:: BTreeMap < String,
        String >,
    }
    async fn expand(_ctx, inputs) {
        let mut g = Graph::new();
        let mut ids = std::collections::BTreeMap::new();
        for name in &inputs.names {
            let mut def =
                NodeDef::new(
                    NodeId::new(name.as_str()),
                    name.as_str(),
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(inputs.size))])
                );
            if let Some(net) = &self.net {
                def = def.input::<String>("net", Field::strong(net.clone(), "id"));
            }
            g.add_root(def);
            ids.insert(name.clone(), Field::<String>::strong(NodeId::new(name.as_str()), "id"));
        }
        return Ok((g, FanoutOutputFields { ids: Field::map(ids) }.into()));
    }
}

resource!{
    #[type_id = "grid"] pub Grid;
    inputs {
        rows: Vec < String >,
        cols: Vec < String >,
    }
    outputs {
        rows: std:: collections:: BTreeMap < String,
        FanoutOutputs >,
    }
    async fn expand(_ctx, inputs) {
        let mut g = Graph::new();
        let mut rows = std::collections::BTreeMap::new();
        for row in &inputs.rows {
            let refs = BuildFanout {
                id: NodeId::new(row.as_str()),
                descriptor: row.clone(),
                names: Field::list(inputs.cols.iter().map(|c| Field::<String>::lit(c))),
                size: 1.into(),
            }.build().add(&mut g);
            rows.insert(row.clone(), Field::<FanoutOutputs>::from(refs));
        }
        return Ok((g, GridOutputFields { rows: Field::map(rows) }.into()));
    }
}

#[tokio::test]
async fn ami_from_snapshot_collects_snapshot_after_ami_exists() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("snapshot"),
                    "snapshot",
                    TypeId::new("thing"),
                    Expr::map([("of", Expr::lit("disk"))]),
                ).delete_after(EventRef::Node(NodeId::new("ami"))),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("ami"),
                    "ami",
                    TypeId::new("thing"),
                    Expr::map([("from", Expr::weak(NodeId::new("snapshot"), "id"))]),
                ),
            );
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"create snapshot {"of":"disk"}"#, r#"create ami {"from":"snapshot-1"}"#, "delete snapshot-1"]
    );
    assert!(state.current(&NodeId::new("snapshot")).is_none());
    assert!(state.current(&NodeId::new("ami")).is_some());
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["delete ami-2"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn asymmetric_teardown_orders_dns_before_cert_both_ways() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .root_node(
                NodeDef::new(
                    NodeId::new("dns"),
                    "dns",
                    TypeId::new("thing"),
                    Expr::map([("record", Expr::lit("acme"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("cert"),
                    "cert",
                    TypeId::new("thing"),
                    Expr::map([("validated_by", Expr::weak(NodeId::new("dns"), "id"))]),
                ).delete_after(EventRef::Delete(NodeId::new("dns"))),
            );
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create dns {"record":"acme"}"#, r#"create cert {"validated_by":"dns-1"}"#]);
    let mut state = reload(&state);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["delete dns-1", "delete cert-2"]);
}

#[tokio::test]
async fn changed_delete_params_apply_to_the_current_instance() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |force: bool| {
        return Graph::new().root_node(thing("vm").delete_params(Expr::map([("force", Expr::lit(force))])));
    };
    run(&mk(false), &mut state, &reg).await.unwrap();
    run(&mk(true), &mut state, &reg).await.unwrap();
    cloud.take_log();
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"delete vm-1 {"force":true}"#]);
}

#[tokio::test]
async fn changed_temporary_definition_dirties_consumer_through_non_inert_field() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |scope: &str| {
        return Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("cred"),
                    "cred",
                    TypeId::new("cred"),
                    Expr::map([("scope", Expr::lit(scope))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("who", Expr::weak(NodeId::new("cred"), "scope"))]),
                ),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    assert_eq!(run(&mk("a"), &mut state, &reg).await.unwrap(), Report::default());
    let report = run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 2,
        deleted: 2,
        ..Default::default()
    });
    let log = cloud.take_log();
    let pos = |needle: &str| {
        return log.iter().position(|l| l == needle).unwrap_or_else(|| panic!("{needle} in {log:?}"));
    };
    assert!(pos(r#"create cred {"scope":"b"}"#) < pos(r#"create vm {"who":"b"}"#));
    assert!(pos(r#"create vm {"who":"b"}"#) < pos("delete cred-3"), "{log:?}");
}

#[tokio::test]
async fn creates_in_reference_order_and_is_idempotent() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let graph = Graph::new().node(NodeDef {
        descriptor: "the network".into(),
        ..thing("net")
    }).root_node(NodeDef {
        descriptor: "a vm".into(),
        ..thing("vm")
    });
    let graph = Graph {
        nodes: graph.nodes.into_iter().map(|mut n| {
            if n.id.to_string() == "vm" {
                n.inputs =
                    Expr::map([("size", Expr::lit(1)), ("net", Expr::strong(NodeId::new("net"), "id"))]);
            }
            return n;
        }).collect(),
        ..graph
    };
    let mut state = State::new();
    let report = run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 2,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"create net {"size":1}"#, r#"create vm {"net":"net-1","size":1}"#]);
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().inputs["net"], json!("net-1"));
    let mut state = reload(&state);
    let report = run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report::default());
    assert!(cloud.take_log().is_empty());
}

#[tokio::test]
async fn delete_before_create_and_create_before_delete() {
    for (
        cbd,
        expect,
    ) in [
        (false, vec!["delete vm-1", r#"create vm {"image":"b"}"#]),
        (true, vec![r#"create vm {"image":"b"}"#, "delete vm-1"]),
    ] {
        let cloud = Cloud::new();
        let reg = registry(&cloud);
        let mut state = State::new();
        let mk = |image: &str| {
            let n =
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                );
            return Graph::new().root_node(if cbd {
                n.previous_delete_after(EventRef::Node(NodeId::new("vm")))
            } else {
                n.after(EventRef::PreviousDelete(NodeId::new("vm")))
            });
        };
        run(&mk("a"), &mut state, &reg).await.unwrap();
        cloud.take_log();
        run(&mk("b"), &mut state, &reg).await.unwrap();
        assert_eq!(cloud.take_log(), expect, "create_before_delete={cbd}");
    }
}

#[tokio::test]
async fn delete_before_create_under_create_before_delete_dependent_is_a_cycle() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ).after(EventRef::PreviousDelete(NodeId::new("net"))),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("net"), "id"))]),
                ).previous_delete_after(EventRef::Node(NodeId::new("vm"))),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    let before = state.clone();
    let (r, events) = run_collect(&mk("b"), &mut state, &reg).await;
    let err = r.unwrap_err();
    assert!(matches!(err, ApplyError::Cycle(_)), "{err}");
    assert!(cloud.take_log().is_empty(), "nothing should have been touched");
    assert!(events.iter().any(|e| matches!(e, Event::Restored(_))));
    assert_eq!(state, before);
}

#[tokio::test]
async fn descriptor_changes_are_free_and_recorded() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(NodeDef {
        descriptor: "old".into(),
        ..thing("vm")
    }), &mut state, &reg).await.unwrap();
    let (r, events) = run_collect(&Graph::new().root_node(NodeDef {
        descriptor: "new".into(),
        ..thing("vm")
    }), &mut state, &reg).await;
    assert_eq!(r.unwrap(), Report::default());
    assert_eq!(state.node(&NodeId::new("vm")).unwrap().def.descriptor, "new");
    assert!(!events.iter().any(|e| matches!(e, Event::Planned(_))), "{events:?}");
}

#[tokio::test]
async fn empty_graph_tears_down_in_reverse_holding_order() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .node(thing("a"))
            .node(
                NodeDef::new(
                    NodeId::new("b"),
                    "b",
                    TypeId::new("thing"),
                    Expr::map([("a", Expr::strong(NodeId::new("a"), "id"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("c"),
                    "c",
                    TypeId::new("thing"),
                    Expr::map([("b", Expr::strong(NodeId::new("b"), "id"))]),
                ),
            );
    run(&graph, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let mut state = reload(&state);
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 3,
        forgotten: 0,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec!["delete c-3", "delete b-2", "delete a-1"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn env_fields_are_ephemeral_nodes_that_report_missing_variables_together() {
    unsafe {
        std::env::set_var("ADASTRA_TEST_ENV_STRING", "s3cret-one");
        std::env::set_var("ADASTRA_TEST_ENV_LIST", "[1, 2]");
    }
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register(Env::<String>::new()).unwrap();
    reg.register(Env::<Vec<i64>>::new()).unwrap();
    let mk_sized = |size: i64| {
        let mut g = Graph::new();
        let text = Field::<String>::env(&mut g, "ADASTRA_TEST_ENV_STRING");
        let list = Field::<Vec<i64>>::env(&mut g, "ADASTRA_TEST_ENV_LIST");
        g.add_root(
            NodeDef::new(NodeId::new("vm"), "vm", TypeId::new("thing"), Expr::map([("size", Expr::lit(size))]))
                .input::<String>("text", text)
                .input::<Vec<i64>>("list", list),
        );
        return g;
    };
    let mk = || mk_sized(1);
    if cfg!(feature = "redact-env") {
        let lines: Vec<String> =
            diff(&mk(), &State::new(), &reg).await.unwrap().actions.iter().map(compact).collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("create vm") && l.contains("\"$redacted\":true") && !l.contains("s3cret")),
            "{lines:?}"
        );
        return;
    }
    let mut state = State::new();
    let report = run(&mk(), &mut state, &reg).await.unwrap();
    assert_eq!(report.created, 3);
    assert_eq!(cloud.take_log(), vec![r#"create vm {"list":[1,2],"size":1,"text":"s3cret-one"}"#]);
    let inputs = serde_json::to_string(&state.current(&NodeId::new("vm")).unwrap().inputs).unwrap();
    assert!(
        !inputs.contains("s3cret") && inputs.contains("$ephemeral"),
        "the value is stored as a hash only: {inputs}"
    );
    assert_eq!(state.current(&NodeId::new("env").child("ADASTRA_TEST_ENV_STRING")).unwrap().outputs, json!({ }));
    assert!(diff(&mk(), &state, &reg).await.unwrap().is_empty());
    unsafe {
        std::env::set_var("ADASTRA_TEST_ENV_STRING", "s3cret-two");
    }
    assert!(diff(&mk(), &state, &reg).await.unwrap().is_empty(), "nothing rereads the variable unless a reader acts");
    let lines: Vec<String> = diff(&mk_sized(2), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l.starts_with("update env")), "an acting reader rereads the variable: {lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("replace vm")), "and picks up the rotated value: {lines:?}");
    unsafe {
        std::env::remove_var("ADASTRA_TEST_ENV_STRING");
        std::env::set_var("ADASTRA_TEST_ENV_LIST", "nonsense");
    }
    let err = diff(&mk_sized(2), &state, &reg).await.unwrap_err();
    let ApplyError::Failures(f) = &err else {
        panic!("{err}");
    };
    let text = err.to_string();
    assert!(text.contains("ADASTRA_TEST_ENV_STRING is not set"), "{text}");
    assert!(text.contains("ADASTRA_TEST_ENV_LIST is not JSON"), "{text}");
    assert_eq!(f.errors.len(), 2);
    assert_eq!(f.blocked, vec![NodeId::new("vm")]);
    let err = diff(&mk(), &State::new(), &reg).await.unwrap_err();
    let ApplyError::Failures(f) = &err else {
        panic!("{err}");
    };
    assert_eq!(f.errors.len(), 2, "fresh variables fail to plan on their own: {err}");
    assert_eq!(f.blocked, vec![NodeId::new("vm")]);
}

#[tokio::test]
async fn env_fields_are_reread_by_refreshes_and_deletes_without_the_graph() {
    unsafe {
        std::env::set_var("ADASTRA_TEST_ENV_CONFIG", "config-one");
    }
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    let unregistered = {
        let mut g = Graph::new();
        let config = Field::<String>::env(&mut g, "ADASTRA_TEST_ENV_CONFIG");
        g.add_root(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(1))]),
            ).provider_config::<String>(config),
        );
        g
    };
    let err = run(&unregistered, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::UnknownType(_)), "{err}");
    reg.register(Env::<String>::new()).unwrap();
    if cfg!(feature = "redact-env") {
        return;
    }
    let mut state = State::new();
    run(&unregistered, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let (state, result) = refresh(reload(&state), &reg).await.into_parts();
    result.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"refresh vm {"size":1}"#]);
    unsafe {
        std::env::remove_var("ADASTRA_TEST_ENV_CONFIG");
    }
    let (_, result) = refresh(reload(&state), &reg).await.into_parts();
    let text = result.unwrap_err().to_string();
    assert!(
        text.contains("ADASTRA_TEST_ENV_CONFIG is not set"),
        "the variable is reread, not taken from state: {text}"
    );
    unsafe {
        std::env::set_var("ADASTRA_TEST_ENV_CONFIG", "config-two");
    }
    let mut state = reload(&state);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["delete vm-1"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn ephemeral_inputs_are_stored_as_hashes_and_sent_only_when_first() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg
        .register_untyped(
            TypeId::new("secretive"),
            Mock::new(
                &cloud,
                Schema::new()
                    .input(Pattern::root(), ChangePolicy::Replace)
                    .input("password", ChangePolicy::Update)
                    .input("size", ChangePolicy::Update)
                    .ephemeral_input("password"),
            ),
        )
        .unwrap();
    let mk_sized = |password: &str, size: i64| {
        return Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("db"),
                "db",
                TypeId::new("secretive"),
                Expr::map([("size", Expr::lit(size)), ("password", Expr::lit(password))]),
            ),
        );
    };
    let mk = |password: &str| mk_sized(password, 1);
    let mut state = State::new();
    run(&mk("p1"), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create db {"password":"p1","size":1}"#]);
    let stored = &state.current(&NodeId::new("db")).unwrap().inputs;
    assert!(stored["password"].ephemeral().is_some(), "{stored:?}");
    assert!(diff(&mk("p1"), &state, &reg).await.unwrap().is_empty());
    let lines: Vec<String> = diff(&mk("p2"), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l.starts_with("update db")), "{lines:?}");
    run(&mk("p2"), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"update db {"password":"p2","size":1}"#]);
    let (state, result) = refresh(reload(&state), &reg).await.into_parts();
    result.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"refresh db {"password":{"$ephemeral":true},"size":1}"#],
        "the value no longer exists, so refresh sees it as not first"
    );
    assert!(state.current(&NodeId::new("db")).unwrap().inputs["password"].ephemeral().is_some());
    assert!(diff(&mk("p2"), &state, &reg).await.unwrap().is_empty(), "refreshing keeps the stored hash");
    let mut state = reload(&state);
    run(&mk_sized("p2", 2), &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"update db {"password":{"$ephemeral":true},"size":2}"#],
        "an unchanged ephemeral input is not sent again"
    );
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert!(cloud.take_log()[0].starts_with("delete db-"));
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn ephemeral_outputs_are_regenerated_only_for_a_first_use() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mk = |n: i64| {
        return Graph::new()
            .root_node(
                NodeDef::new(
                    NodeId::new("cred"),
                    "cred",
                    TypeId::new("cred"),
                    Expr::map([("scope", Expr::lit("x"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("keyed"),
                    Expr::map([("token", Expr::weak(NodeId::new("cred"), "token")), ("size", Expr::lit(n))]),
                ),
            );
    };
    let mut state = State::new();
    run(&mk(1), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create cred {"scope":"x"}"#, r#"create vm {"size":1,"token":"tok-1-0"}"#]);
    let mut state = reload(&state);
    run(&mk(2), &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"update vm {"size":2,"token":{"$ephemeral":true}}"#],
        "updating does not need the token again, so cred does not act"
    );
    let mut state = reload(&state);
    let replace = Options::default().log(Log::silent()).replace(NodeId::new("vm"));
    adastra::apply_with(&mk(2), std::mem::take(&mut state), &reg, &replace).await.store(&mut state).unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"update cred {"scope":"x"}"#, r#"create vm {"size":2,"token":"tok-3-u"}"#, "delete vm-2"],
        "a new vm needs the token first, so cred acts again to produce one"
    );
    let mut state = reload(&state);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    let mut deleted = cloud.take_log();
    deleted.sort();
    assert_eq!(deleted, vec!["delete cred-1", "delete vm-4"], "deleting does not need the token");
}

#[test]
fn ephemeral_patterns_cannot_nest() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    let nested = |outer: Pattern, inner: Pattern| {
        return Mock::new(
            &cloud,
            Schema::new()
                .input(Pattern::root(), ChangePolicy::Replace)
                .ephemeral_input(outer)
                .ephemeral_input(inner),
        );
    };
    let err =
        reg
            .register_untyped(TypeId::new("a"), nested(Pattern::from("creds"), Pattern::from(["creds", "token"])))
            .unwrap_err()
            .to_string();
    assert!(err.contains("`creds/token` is inside ephemeral input `creds`"), "{err}");
    assert!(
        reg.register_untyped(TypeId::new("b"), nested(Pattern::from("creds"), Pattern::from("keys"))).is_ok(),
        "siblings are fine"
    );
    let outputs =
        Mock::new(
            &cloud,
            Schema::new().ephemeral_output(Pattern::from("keys").any()).ephemeral_output(["keys", "main", "id"]),
        );
    assert!(reg.register_untyped(TypeId::new("c"), outputs).is_err(), "wildcards cover what they match");
}

#[tokio::test]
async fn expander_fans_out_into_children_and_reexpands_incrementally() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register(FanoutRegistration { net: None }).unwrap();
    let mut state = State::new();
    let report = run(&pool(&["a", "b"], 1), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 3,
        ..Default::default()
    });
    assert_eq!(
        cloud.take_log(),
        vec![
            r#"create pool/a {"size":1}"#,
            r#"create pool/b {"size":1}"#,
            r#"create lb {"members":{"a":"pool/a-1","b":"pool/b-2"}}"#,
        ]
    );
    let p = state.current(&NodeId::new("pool")).unwrap();
    assert_eq!(p.outputs["ids"]["a"], json!("pool/a-1"));
    assert_eq!(
        p.expansion.as_ref().unwrap().roots,
        vec![NodeId::new("pool").child("a"), NodeId::new("pool").child("b")]
    );
    let mut state = reload(&state);
    assert_eq!(run(&pool(&["a", "b"], 1), &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    let lines: Vec<String> =
        diff(&pool(&["a", "b", "c"], 1), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].starts_with("create pool/c"), "{lines:?}");
    assert!(lines[1].starts_with("replace lb"), "{lines:?}");
    let report = run(&pool(&["a", "b", "c"], 1), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 2,
        deleted: 1,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log[0], r#"create pool/c {"size":1}"#);
    assert_eq!(log.len(), 3, "{log:?}");
    let report = run(&pool(&["a"], 2), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        created: 1,
        deleted: 3,
        forgotten: 0,
    });
    let log = cloud.take_log();
    assert_eq!(log[0], r#"update pool/a {"size":2}"#, "{log:?}");
    assert!(log.contains(&"delete pool/b-2".to_string()) && log.contains(&"delete pool/c-4".to_string()), "{log:?}");
    assert!(state.node(&NodeId::new("pool").child("b")).is_none(), "children leave state with their instances");
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 2,
        forgotten: 0,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log, vec!["delete lb-6", "delete pool/a-1"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn expander_with_unknown_inputs_leaves_children_alone_in_diffs() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register(FanoutRegistration { net: None }).unwrap();
    let mut state = State::new();
    let mk = |image: &str| {
        let mut g =
            Graph
            ::new().node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ),
            );
        BuildFanout {
            id: NodeId::new("pool"),
            descriptor: "pool".into(),
            names: Field::list([Field::<String>::strong(NodeId::new("net"), "id")]),
            size: 1.into(),
        }.build().add(&mut g);
        return g;
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create net {"image":"a"}"#, r#"create pool/net-1 {"size":1}"#]);
    let lines: Vec<String> = diff(&mk("b"), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert_eq!(lines.len(), 2, "replace net and delete the old one; children unknown: {lines:?}");
    assert!(lines.iter().all(|l| !l.contains("pool/")), "{lines:?}");
    let report = run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!((report.created, report.deleted), (2, 2));
    let log = cloud.take_log();
    assert_eq!(log[0], r#"create net {"image":"b"}"#);
    assert!(log.contains(&r#"create pool/net-3 {"size":1}"#.to_string()), "{log:?}");
    assert!(log.contains(&"delete pool/net-1-2".to_string()), "{log:?}");
}

#[tokio::test]
async fn expanders_nest_and_children_may_reference_outer_nodes() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register(FanoutRegistration { net: Some(NodeId::new("net")) }).unwrap();
    reg.register(GridRegistration).unwrap();
    let mut state = State::new();
    let mut g = Graph::new().node(thing("net"));
    let grid = BuildGrid {
        id: NodeId::new("grid"),
        descriptor: "grid".into(),
        rows: Field::list(["r1", "r2"]),
        cols: Field::list(["c1"]),
    }.build().add(&mut g);
    g.add_root(
        NodeDef::new(
            NodeId::new("lb"),
            "lb",
            TypeId::new("thing"),
            Expr::default(),
        ).input::<String>("member", grid.rows().get("r2").ids().get("c1")),
    );
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report.created, 4);
    let log = cloud.take_log();
    assert_eq!(log[0], r#"create net {"size":1}"#);
    assert!(log.contains(&r#"create grid/r1/c1 {"net":"net-1","size":1}"#.to_string()), "{log:?}");
    assert!(log.contains(&r#"create lb {"member":"grid/r2/c1-3"}"#.to_string()), "{log:?}");
    assert!(state.current(&NodeId::new("grid").child("r2")).unwrap().expansion.is_some());
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report.deleted, 4);
    let log = cloud.take_log();
    assert_eq!(log[0], "delete lb-4");
    assert_eq!(log.last().unwrap(), "delete net-1", "{log:?}");
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn failed_create_leaves_consistent_state_and_resumes() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("net"), "id"))]),
                ),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.fail_once("create vm");
    let (r, events) = run_collect(&mk("b"), &mut state, &reg).await;
    let err = r.unwrap_err();
    assert!(matches!(err, ApplyError::Op(OpFailure { action: Op::Create, .. })), "{err}");
    let net = state.node(&NodeId::new("net")).unwrap();
    assert_eq!(net.current.as_ref().unwrap().outputs["id"], json!("net-3"));
    assert_eq!(net.previous.len(), 1);
    let vm = state.node(&NodeId::new("vm")).unwrap();
    assert_eq!(vm.current.as_ref().unwrap().outputs["id"], json!("vm-2"));
    assert!(vm.previous.is_empty());
    assert!(events.iter().any(|e| matches!(e, Event:: Restored(restored) if restored.node.to_string() == "vm")));
    cloud.take_log();
    let mut state = reload(&state);
    let report = run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 2,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"create vm {"net":"net-3"}"#, "delete vm-2", "delete net-1"]);
}

#[tokio::test]
async fn held_values_are_released_when_the_run_ends() {
    struct Lease(std::sync::Arc<Cloud>);

    impl ResourceType for Lease {
        async fn create(&self, ctx: &OpContext, _inputs: &Json) -> Result<Created, OpError> {
            if ctx.dry {
                return Ok(Created {
                    hold: None,
                    outputs: Value::Unknown,
                    provider_state: Value::Null,
                });
            }
            self.0.log.lock().unwrap().push(format!("open {}", ctx.node));
            return Ok(Created {
                hold: Some(json!({
                    "handle": "h-1"
                })),
                outputs: json!({
                    "secret": "s"
                }).into(),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            return Ok(());
        }

        async fn release(&self, _ctx: &OpContext, hold: &Json) -> Result<(), OpError> {
            self.0.log.lock().unwrap().push(format!("close {}", hold["handle"].as_str().unwrap()));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new().input(Pattern::root(), ChangePolicy::Update).ephemeral_output("secret");
        }

        async fn update(&self, ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
            return self.create(ctx, inputs).await;
        }
    }

    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register_untyped(TypeId::new("lease"), Lease(cloud.clone())).unwrap();
    let graph =
        Graph::new()
            .root_node(NodeDef::new(NodeId::new("lease"), "lease", TypeId::new("lease"), Expr::map([])))
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("token", Expr::weak(NodeId::new("lease"), "secret"))]),
                ),
            );
    diff(&graph, &State::new(), &reg).await.unwrap();
    assert!(cloud.take_log().is_empty(), "a diff opens nothing");
    let mut state = State::new();
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["open lease", r#"create vm {"token":"s"}"#, "close h-1"]);
    assert!(!serde_json::to_string(&state.to_json()).unwrap().contains("h-1"), "what is held is never stored");
    cloud.fail.lock().unwrap().push("create vm".to_string());
    let mut state = State::new();
    assert!(run(&graph, &mut state, &reg).await.is_err());
    assert_eq!(cloud.take_log(), vec!["open lease", "close h-1"], "released even when the run fails");
}

#[tokio::test]
async fn inert_override_ignores_changes_and_hydrates_stored_value() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |tag: &str, size: i64| {
        return Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("tag", Expr::lit(tag)), ("size", Expr::lit(size))]),
            ).policy("tag", ChangePolicy::Inert),
        );
    };
    run(&mk("x", 1), &mut state, &reg).await.unwrap();
    cloud.take_log();
    assert_eq!(run(&mk("y", 1), &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    run(&mk("y", 2), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"update vm {"size":2,"tag":"x"}"#]);
}

#[tokio::test]
async fn older_states_migrate_env_types_markers_and_creation_times() {
    fn downgrade(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                if m.len() == 1 && let Some(h) = m.remove("$ephemeral") {
                    m.insert("$expired".to_string(), h);
                }
                m.remove("created_at");
                m.remove("expire_after");
                m.values_mut().for_each(downgrade);
            },
            serde_json::Value::Array(items) => items.iter_mut().for_each(downgrade),
            _ => { },
        }
    }

    fn created_at_zero(state: &State) -> serde_json::Value {
        let mut state = state.clone();
        for ns in state.nodes.values_mut() {
            for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
                inst.created_at = 0;
            }
        }
        return state.to_json();
    }

    unsafe {
        std::env::set_var("ADASTRA_TEST_ENV_MIGRATE", "migrated");
    }
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg.register(Env::<String>::new()).unwrap();
    let mut g = Graph::new();
    let text = Field::<String>::env(&mut g, "ADASTRA_TEST_ENV_MIGRATE");
    g.add_root(
        NodeDef::new(
            NodeId::new("vm"),
            "vm",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1))]),
        ).input::<String>("name", text),
    );
    if cfg!(feature = "redact-env") {
        return;
    }
    let mut state = State::new();
    run(&g, &mut state, &reg).await.unwrap();
    let current = state.to_json();
    assert!(current.to_string().contains("$ephemeral"), "{current}");
    let mut five = current.clone();
    downgrade(&mut five);
    five["version"] = json!(5);
    let migrated = State::from_json(five.clone()).unwrap();
    assert!(migrated.current(&NodeId::new("vm")).unwrap().created_at > 0, "nothing expires on upgrade");
    assert_eq!(created_at_zero(&migrated), created_at_zero(&state));
    let mut four = five;
    four["version"] = json!(4);
    for path in [vec!["def"], vec!["current", "def"]] {
        let def = path.iter().fold(&mut four["nodes"]["env/ADASTRA_TEST_ENV_MIGRATE"], |v, k| &mut v[*k]);
        def["type_id"] = json!("adastra:env");
        def["inline"] = json!({
            "schema": {
            }
        });
    }
    assert_eq!(created_at_zero(&State::from_json(four).unwrap()), created_at_zero(&state));
}

#[tokio::test]
async fn overriding_policy_to_update_is_rejected() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let g = Graph::new().root_node(thing("vm").policy("size", ChangePolicy::Update));
    let err = run(&g, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err}");
}

fn pool(names: &[&str], size: i64) -> Graph {
    let mut g = Graph::new();
    let refs = BuildFanout {
        id: NodeId::new("pool"),
        descriptor: "pool".into(),
        names: Field::list(names.iter().map(|n| Field::<String>::lit(n))),
        size: size.into(),
    }.build().add(&mut g);
    g.add_root(
        NodeDef::new(
            NodeId::new("lb"),
            "lb",
            TypeId::new("thing"),
            Expr::default(),
        ).input::<std::collections::BTreeMap<String, String>>("members", Field::from(refs.ids())),
    );
    return g;
}

#[tokio::test]
async fn reference_cycles_are_rejected_before_anything_runs() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let graph =
        Graph::new()
            .root_node(
                NodeDef::new(
                    NodeId::new("a"),
                    "a",
                    TypeId::new("thing"),
                    Expr::map([("x", Expr::strong(NodeId::new("b"), "id"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("b"),
                    "b",
                    TypeId::new("thing"),
                    Expr::map([("x", Expr::weak(NodeId::new("a"), "id"))]),
                ),
            );
    let err = run(&graph, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::ReferenceCycle(_)), "{err}");
    assert!(cloud.take_log().is_empty());
    assert!(cloud.take_diffs().is_empty());
}

#[tokio::test]
async fn removing_a_node_from_the_graph_deletes_it() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("a")).root_node(thing("b")), &mut state, &reg).await.unwrap();
    cloud.take_log();
    let report = run(&Graph::new().root_node(thing("a")), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 1,
        forgotten: 0,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec!["delete b-2"]);
}

#[tokio::test]
async fn replacing_a_strongly_depended_on_instance_replaces_strong_dependents_and_orders_deletes() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("net"), "id"))]),
                ).previous_delete_after(EventRef::Node(NodeId::new("vm"))),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"create net {"image":"b"}"#, r#"create vm {"net":"net-3"}"#, "delete vm-2", "delete net-1",]
    );
}

#[tokio::test]
async fn rolling_replacement_replaces_one_member_at_a_time() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        let mut g = Graph::new();
        for i in 0 .. 3 {
            let id = format!("a{i}");
            let mut n =
                NodeDef::new(
                    NodeId::new(id.as_str()),
                    id.as_str(),
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ).previous_delete_after(EventRef::Node(NodeId::new(id.as_str())));
            if i > 0 {
                n = n.after(EventRef::PreviousDelete(NodeId::new(format!("a{}", i - 1))));
            }
            g = g.root_node(n);
        }
        return g;
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![
            r#"create a0 {"image":"b"}"#,
            "delete a0-1",
            r#"create a1 {"image":"b"}"#,
            "delete a1-2",
            r#"create a2 {"image":"b"}"#,
            "delete a2-3",
        ]
    );
}

#[tokio::test]
async fn state_round_trips_through_json() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("cred"),
                    "cred",
                    TypeId::new("cred"),
                    Expr::map([("scope", Expr::lit("x"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("token", Expr::weak(NodeId::new("cred"), "token")), ("size", Expr::lit(1))]),
                )
                    .policy("token", ChangePolicy::Inert)
                    .sensitive("size")
                    .delete_after(EventRef::Delete(NodeId::new("cred"))),
            );
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(reload(&state), state);
}

#[tokio::test]
async fn temporary_credential_is_collected_and_recreated_for_delete() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("cred"),
                    "gke token",
                    TypeId::new("cred"),
                    Expr::map([("scope", Expr::lit("gke"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("token", Expr::weak(NodeId::new("cred"), "token"))]),
                )
                    .policy("token", ChangePolicy::Inert)
                    .delete_params(Expr::map([("token", Expr::weak(NodeId::new("cred"), "token"))])),
            );
    let (r, events) = run_collect(&graph, &mut state, &reg).await;
    assert_eq!(r.unwrap(), Report {
        created: 2,
        deleted: 1,
        ..Default::default()
    });
    assert_eq!(
        cloud.take_log(),
        vec![r#"create cred {"scope":"gke"}"#, r#"create vm {"token":"tok-1-0"}"#, "delete cred-1"]
    );
    assert!(events.iter().any(|e| matches!(e, Event:: Demanded(demanded) if demanded.node.to_string() == "cred")));
    let cred = state.node(&NodeId::new("cred")).unwrap();
    assert!(cred.current.is_none());
    assert_eq!(cred.last_inputs, Some(json!({
        "scope": "gke"
    }).into()));
    let text = serde_json::to_string(&state.to_json()).unwrap();
    assert!(!text.contains("tok-"), "{text}");
    assert!(state.current(&NodeId::new("vm")).unwrap().inputs["token"].ephemeral().is_some());
    let created_vm = events.iter().find_map(|e| match e {
        Event::Created(created) if created.node.to_string() == "vm" => Some(created.inputs.clone()),
        _ => None,
    }).unwrap();
    assert_eq!(created_vm, Value::Object([("token".to_string(), Value::Redacted(None))].into()));
    let mut state = reload(&state);
    assert_eq!(run(&graph, &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    let empty = Graph::new();
    let report = run(&empty, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 2,
        forgotten: 0,
        ..Default::default()
    });
    assert_eq!(
        cloud.take_log(),
        vec![r#"create cred {"scope":"gke"}"#, r#"delete vm-2 {"token":"tok-3-0"}"#, "delete cred-3"]
    );
    assert!(state.nodes.is_empty());
}

fn thing(id: &str) -> NodeDef {
    return NodeDef::new(NodeId::new(id), id, TypeId::new("thing"), Expr::map([("size", Expr::lit(1))]));
}

#[tokio::test]
async fn unordered_inputs_ignore_element_order() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    reg
        .register_untyped(
            TypeId::new("tagged"),
            Mock::new(&cloud, Schema::new().input(Pattern::root(), ChangePolicy::Update).unordered_input("tags")),
        )
        .unwrap();
    let mk = |tags: &[&str]| {
        let tags = Expr::list(tags.iter().map(|t| Expr::lit(*t)).collect());
        return Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("vm"), "vm", TypeId::new("tagged"), Expr::map([("tags", tags)])),
        );
    };
    let mut state = State::new();
    run(&mk(&["a", "b"]), &mut state, &reg).await.unwrap();
    assert!(diff(&mk(&["b", "a"]), &state, &reg).await.unwrap().is_empty(), "a reordered set is the same set");
    assert!(!diff(&mk(&["a", "c"]), &state, &reg).await.unwrap().is_empty(), "different elements are a change");
    assert!(!diff(&mk(&["a", "b", "b"]), &state, &reg).await.unwrap().is_empty(), "so are different counts");
}

#[tokio::test]
async fn unwanted_but_defined_nodes_are_not_created() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph = Graph::new().node(thing("orphan")).root_node(thing("vm"));
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create vm {"size":1}"#]);
    assert!(state.node(&NodeId::new("orphan")).is_none());
}

#[tokio::test]
async fn update_policy_on_reference_updates_instead_of_replacing() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::strong(NodeId::new("net"), "id"))]),
                ),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    run(&mk("b"), &mut state, &reg).await.unwrap();
    let log = cloud.take_log();
    assert_eq!(log[0], r#"create net {"image":"b"}"#);
    assert!(log.contains(&r#"update vm {"size":"net-3"}"#.to_string()));
    assert!(log.contains(&"delete net-1".to_string()));
    assert_eq!(log.len(), 3);
}

#[tokio::test]
async fn update_policy_updates_in_place_and_replace_policy_replaces() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(1)), ("image", Expr::lit("a"))]),
            ),
        );
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let g2 =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(2)), ("image", Expr::lit("a"))]),
            ),
        );
    let report = run(&g2, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"update vm {"image":"a","size":2}"#]);
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().outputs["id"], json!("vm-1"));
    let g3 =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(2)), ("image", Expr::lit("b"))]),
            ),
        );
    let report = run(&g3, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 1,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log.len(), 2);
    assert!(log.contains(&r#"create vm {"image":"b","size":2}"#.to_string()));
    assert!(log.contains(&"delete vm-1".to_string()));
    let ns = state.node(&NodeId::new("vm")).unwrap();
    assert!(ns.previous.is_empty());
    assert_eq!(ns.current.as_ref().unwrap().outputs["id"], json!("vm-2"));
}
