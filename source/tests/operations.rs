mod common;

use {
    adastra::*,
    common::*,
    serde_json::json,
};

#[tokio::test]
async fn a_failure_in_a_parallel_batch_commits_the_rest_and_reports_the_error() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let g = Graph::new().root_node(thing("a", 1)).root_node(thing("b", 1)).root_node(thing("c", 1));
    cloud.fail_once("create b");
    let mut state = State::new();
    let err = apply_with(&g, &mut state, &reg, &Options::default().parallelism(3)).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(OpFailure { action: Op::Create, .. })), "{err}");
    assert!(state.current(&NodeId::new("a")).is_some());
    assert!(state.current(&NodeId::new("b")).is_none());
    assert!(state.current(&NodeId::new("c")).is_some());
    cloud.take_log();
    let report = apply_with(&g, &mut state, &reg, &Options::default().parallelism(3)).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
}

#[tokio::test]
async fn an_input_change_no_policy_covers_is_an_error() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(TypeId::new("bare"), Mock::new(&cloud, Schema::new().input("size", ChangePolicy::Update)))
        .unwrap();
    let mk =
        |name: &str| Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("b"),
                "b",
                TypeId::new("bare"),
                Expr::map([("size", Expr::lit(1)), ("name", Expr::lit(name))]),
            ),
        );
    let mut state = State::new();
    run(&mk("a"), &mut state, &reg).await.unwrap();
    let err = run(&mk("b"), &mut state, &reg).await.unwrap_err();
    assert!(
        matches!(&err, ApplyError:: NoPolicy(e) if e.node == NodeId:: new("b") && e.path == Path:: from("name")),
        "{err}"
    );
}

async fn apply_with(graph: &Graph, state: &mut State, reg: &Registry, opts: &Options) -> Result<Report, ApplyError> {
    return adastra::apply_with(graph, std::mem::take(state), reg, opts).await.store(state);
}

#[test]
fn change_policies_order_by_strength() {
    assert!(ChangePolicy::Inert < ChangePolicy::Update);
    assert!(ChangePolicy::Update < ChangePolicy::Replace);
}

#[tokio::test]
async fn checkpoints_follow_each_operation_but_not_a_diff() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
    let options = Options::default().log(Log::silent()).checkpoint({
        let seen = seen.clone();
        Checkpoint::new(move |state| {
            let current = state.instances().map(|(n, _)| n.to_string()).collect();
            seen.lock().unwrap().push(current);
        })
    });
    diff_with(&g, &State::new(), &reg, &options).await.unwrap();
    assert!(seen.lock().unwrap().is_empty(), "a diff saves nothing");
    let mut state = State::new();
    apply_with(&g, &mut state, &reg, &options).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![vec!["net".to_string()], vec!["net".to_string(), "vm".to_string()]]);
}

#[tokio::test]
async fn delete_parameters_may_read_a_reader_without_a_static_cycle() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g =
        Graph::new()
            .node(thing("b", 1).delete_params(Expr::map([("owner", Expr::weak(NodeId::new("a"), "id"))])))
            .root_node(
                NodeDef::new(
                    NodeId::new("a"),
                    "a",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("b"), "id"))]),
                ),
            );
    let err = run(&g, &mut state, &reg).await.unwrap_err();
    assert!(
        matches!(err, ApplyError::ReferenceCycle(_)),
        "a strongly depends on b, so b's delete can never see an a: {err}"
    );
    let g =
        Graph::new()
            .root_node(thing("b", 1).delete_params(Expr::map([("owner", Expr::weak(NodeId::new("a"), "id"))])))
            .root_node(
                NodeDef::new(
                    NodeId::new("a"),
                    "a",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::weak(NodeId::new("b"), "id"))]),
                ),
            );
    run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create b {"size":1}"#, r#"create a {"net":"b-1"}"#]);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"delete b-1 {"owner":"a-2"}"#, "delete a-2"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn diff_asks_the_type_whether_an_update_is_really_a_replacement() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.force_replace.lock().unwrap().push("vm".into());
    let g2 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 2, "a"));
    let lines = diff_lines(&g2, &state, &reg).await;
    assert_eq!(
        lines,
        vec![r#"replace vm (vm)#2 {"image":"a","net":"net-1","size":2}; changed: size: 1 -> 2"#, "delete vm (vm)#2"]
    );
    assert!(cloud.take_log().is_empty());
    assert!(cloud.take_diffs().iter().any(|l| l.starts_with("diff-update vm")));
    let g3 =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(1)), ("cidr", Expr::lit("x"))]),
                ),
            )
            .root_node(vm_on("net", 1, "a").policy("net", ChangePolicy::Inert));
    let lines = diff_lines(&g3, &state, &reg).await;
    assert!(lines.iter().any(|l| l.starts_with("replace net")), "{lines:?}");
    assert!(!cloud.take_diffs().iter().any(|l| l.starts_with("diff-update vm")));
}

#[tokio::test]
async fn diff_changes_carry_typed_nested_paths_with_before_and_after() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("db"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Update).sensitive_input(["auth", "password"]),
            ),
        )
        .unwrap();
    let db = |spec: serde_json::Value, pw: &str| {
        return NodeDef::new(
            NodeId::new("db"),
            "db",
            TypeId::new("db"),
            Expr::map([("spec", Expr::lit(spec)), ("auth", Expr::map([("password", Expr::lit(pw))]))]),
        );
    };
    let mut state = State::new();
    run(&Graph::new().root_node(db(json!({
        "tags":["a", "b"],
        "labels": {
            "x": "1",
            "gone": "y"
        }
    }), "hunter2")), &mut state, &reg).await.unwrap();
    let report = diff(&Graph::new().root_node(db(json!({
        "tags":["a", "c"],
        "labels": {
            "x": "1",
            "new": "z"
        }
    }), "hunter3")), &state, &reg).await.unwrap();
    let [Action::Update(update)] = report.actions.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(&update.changes, &vec![Change {
        path: Path::from(["auth", "password"]),
        before: Some(Value::Redacted(None)),
        after: Some(Value::Redacted(None)),
        sensitive: true,
    }, Change {
        path: Path::from(["spec", "labels", "new"]),
        before: None,
        after: Some(json!("z").into()),
        sensitive: false,
    }, Change {
        path: Path::from(["spec", "labels", "gone"]),
        before: Some(json!("y").into()),
        after: None,
        sensitive: false,
    }, Change {
        path: Path::from(["spec", "tags"]).index(1),
        before: Some(json!("b").into()),
        after: Some(json!("c").into()),
        sensitive: false,
    }]);
}

#[tokio::test]
async fn diff_fails_on_a_reference_to_an_output_that_does_not_exist() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("net", 1)), &mut state, &reg).await.unwrap();
    let g =
        Graph::new()
            .node(thing("net", 1))
            .root_node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("net"), "no_such_output"))]),
                ),
            );
    let res = diff(&g, &state, &reg).await;
    assert!(
        matches!(
            &res,
            Err(
                ApplyError::OutputMissing(e)
            ) if e.node == NodeId:: new("net") && e.path == Path:: from("no_such_output")
        ),
        "{res:?}"
    );
}

async fn diff_lines(graph: &Graph, state: &State, reg: &Registry) -> Vec<String> {
    return diff(graph, state, reg).await.unwrap().actions.iter().map(compact).collect();
}

#[tokio::test]
async fn diff_matches_apply_for_update_replace_and_delete() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 = Graph::new().node(thing("net", 1)).node(thing("old", 1)).root_node(vm_on("net", 1, "a"));
    let g1 = Graph {
        root: vec![NodeId::new("vm"), NodeId::new("old")],
        ..g1
    };
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    assert!(diff(&g1, &state, &reg).await.unwrap().is_empty());
    let g2 =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(1)), ("cidr", Expr::lit("10/8"))]),
                ),
            )
            .root_node(vm_on("net", 2, "a"));
    let lines = diff_lines(&g2, &state, &reg).await;
    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        vec![
            "delete net (net)#1",
            "delete old (old)#2",
            "delete vm (vm)#3",
            r#"replace net (net)#1 {"cidr":"10/8","size":1}; changed: cidr: (none) -> "10/8""#,
            r#"replace vm (vm)#3 {"image":"a","net":{"$unknown":true},"size":2}; changed: net: "net-1" -> {"$unknown":true}, size: 1 -> 2"#,
        ]
    );
    let pos = |s: &str| lines.iter().position(|l| l.starts_with(s)).unwrap();
    assert!(pos("replace net") < pos("replace vm"));
    assert!(pos("replace vm") < pos("delete vm"));
    assert!(pos("delete vm") < pos("delete net"), "the old vm is a strong dependent of net");
    assert!(!lines.iter().any(|l| l.starts_with("forget")), "a deleted node is not also listed as forgotten");
    let before = state.clone();
    let report = run(&g2, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 2,
        deleted: 3,
        forgotten: 0,
        ..Default::default()
    });
    assert_eq!(cloud.take_log().len(), 5);
    assert_eq!(diff(&g2, &before, &reg).await.unwrap().actions.len(), 5);
}

#[tokio::test]
async fn diff_of_fresh_graph_lists_creates_in_order_and_touches_no_provider() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let graph = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    let state = State::new();
    let lines = diff_lines(&graph, &state, &reg).await;
    assert_eq!(
        lines,
        vec![r#"create net (net) {"size":1}"#, r#"create vm (vm) {"image":"a","net":{"$unknown":true},"size":1}"#,]
    );
    assert!(cloud.take_log().is_empty());
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn diff_takes_outputs_from_the_type_in_dry_mode() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("bucket"),
            Mock::new(&cloud, Schema::new().input(Pattern::root(), ChangePolicy::Update)),
        )
        .unwrap();
    reg
        .register_untyped(
            TypeId::new("thing"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).input("size", ChangePolicy::Update),
            ),
        )
        .unwrap();
    let bucket =
        |name: &str| NodeDef::new(
            NodeId::new("b"),
            "b",
            TypeId::new("bucket"),
            Expr::map([("name", Expr::lit(name))]),
        );
    let reader = |field: &str| {
        return NodeDef::new(
            NodeId::new("r"),
            "r",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1)), ("ref", Expr::strong(NodeId::new("b"), field))]),
        );
    };
    let state = State::new();
    let g = Graph::new().node(bucket("photos")).root_node(reader("name"));
    let lines = diff_lines(&g, &state, &reg).await;
    assert_eq!(lines[1], r#"create r (r) {"ref":"photos","size":1}"#);
    let g = Graph::new().node(bucket("photos")).root_node(reader("id"));
    let lines = diff_lines(&g, &state, &reg).await;
    assert_eq!(lines[1], r#"create r (r) {"ref":{"$unknown":true},"size":1}"#);
    assert!(cloud.take_log().is_empty(), "dry runs perform nothing");
    let mut state = State::new();
    let g = Graph::new().node(bucket("photos")).root_node(reader("id"));
    run(&g, &mut state, &reg).await.unwrap();
    assert!(diff(&g, &state, &reg).await.unwrap().is_empty());
    let g2 =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("b"),
                    "b",
                    TypeId::new("bucket"),
                    Expr::map([("name", Expr::lit("photos")), ("versioning", Expr::lit(true))]),
                ),
            )
            .root_node(reader("id"));
    let lines = diff_lines(&g2, &state, &reg).await;
    assert_eq!(lines.len(), 1, "the type says id survives the update: {lines:?}");
    assert!(lines[0].starts_with("update b (b)#1"), "{lines:?}");
}

#[tokio::test]
async fn diff_with_delete_before_create_cycle_reports_cycle() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g1, &mut state, &reg).await.unwrap();
    let g2 =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(9))]),
                ).after(EventRef::PreviousDelete(NodeId::new("net"))),
            )
            .root_node(vm_on("net", 1, "a").previous_delete_after(EventRef::Node(NodeId::new("vm"))));
    let g2 = Graph {
        nodes: g2.nodes.into_iter().map(|mut n| {
            if n.id.to_string() == "net" {
                n.inputs = Expr::map([("size", Expr::lit(1)), ("x", Expr::lit(1))]);
            }
            return n;
        }).collect(),
        ..g2
    };
    assert!(matches!(diff(&g2, &state, &reg).await, Err(ApplyError::Cycle(_))));
}

#[tokio::test]
async fn dry_run_waits_for_ordered_completions_before_launching_more() {
    struct Gate {
        observed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        started: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ResourceType for Gate {
        async fn create(&self, ctx: &OpContext, _inputs: &Json) -> Result<Created, OpError> {
            self.started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if ctx.node == NodeId::new("a") {
                while self.started.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                self
                    .observed
                    .store(
                        self.started.load(std::sync::atomic::Ordering::SeqCst),
                        std::sync::atomic::Ordering::SeqCst,
                    );
            }
            return Ok(Created {
                hold: None,
                outputs: json!({
                    "id": ctx.node.to_string()
                }).into(),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new().input(Pattern::root(), ChangePolicy::Replace);
        }

        async fn update(
            &self,
            _ctx: &OpContext,
            _instance: &InstanceView,
            _inputs: &Json,
        ) -> Result<Created, OpError> {
            unreachable!()
        }
    }

    let gate = Gate {
        observed: std::sync::Arc::default(),
        started: std::sync::Arc::default(),
    };
    let observed = gate.observed.clone();
    let mut reg = Registry::new();
    reg.register_untyped(TypeId::new("gated"), gate).unwrap();
    let mut graph = Graph::new();
    for name in ["a", "b", "c", "d", "e", "f"] {
        graph =
            graph.root_node(
                NodeDef::new(
                    NodeId::new(name),
                    name,
                    TypeId::new("gated"),
                    Expr::map([("name", Expr::lit(name))]),
                ),
            );
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        diff_with(&graph, &State::new(), &reg, &Options::default().parallelism(2).log(Log::silent())),
    )
        .await
        .expect("the dry run stalled")
        .unwrap();
    assert_eq!(observed.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn escalated_replacement_respects_create_before_delete_and_cascades_to_readers() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let app =
        NodeDef::new(
            NodeId::new("app"),
            "app",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1)), ("vm", Expr::strong(NodeId::new("vm"), "id"))]),
        );
    let g1 =
        Graph::new()
            .node(thing("net", 1))
            .node(vm_on("net", 1, "a").previous_delete_after(EventRef::Node(NodeId::new("vm"))))
            .root_node(app.clone());
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.force_replace.lock().unwrap().push("vm".into());
    let g2 =
        Graph::new()
            .node(thing("net", 1))
            .node(vm_on("net", 2, "a").previous_delete_after(EventRef::Node(NodeId::new("vm"))))
            .root_node(app);
    let report = run(&g2, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 2,
        deleted: 2,
        ..Default::default()
    });
    let log = cloud.take_log();
    let pos = |s: &str| {
        return log.iter().position(|l| l.starts_with(s)).unwrap_or_else(|| panic!("{s} in {log:?}"));
    };
    assert!(pos("refuse-update vm") < pos("create vm"));
    assert!(pos("create vm") < pos("delete vm-2"));
    assert!(pos("delete app-3") < pos("delete vm-2"));
}

#[tokio::test]
async fn export_and_merge_move_nodes_between_states() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut a = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut a, &reg).await.unwrap();
    cloud.take_log();
    let moved = a.export_nodes(&[NodeId::new("vm")]).unwrap();
    assert!(a.node(&NodeId::new("vm")).is_none());
    assert!(moved.current(&NodeId::new("vm")).is_some());
    assert!(moved.node(&NodeId::new("net")).is_some_and(|n| !n.has_instances()));
    let mut b = State::new();
    run(&Graph::new().root_node(thing("other", 1)), &mut b, &reg).await.unwrap();
    run(&Graph::new().root_node(thing("other", 2)), &mut b, &reg).await.unwrap();
    cloud.take_log();
    b.merge(moved).unwrap();
    let vm = b.current(&NodeId::new("vm")).unwrap();
    assert_ne!(vm.id, InstanceId(2), "renumbered past b's own ids");
    assert_eq!(vm.refs[0].node, NodeId::new("net"));
    let lines = diff_lines(&g, &b, &reg).await;
    assert!(lines[0].starts_with("create net"), "{lines:?}");
    assert_eq!(run(&Graph::new().root_node(thing("net", 1)), &mut a, &reg).await.unwrap(), Report::default());
}

#[tokio::test]
async fn forced_replace_replaces_an_unchanged_node_and_cascades_by_policy() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let opts = Options::default().replace(NodeId::new("net"));
    let lines: Vec<String> =
        diff_with(&g, &state, &reg, &opts).await.unwrap().actions.iter().map(compact).collect();
    assert_eq!(lines[0], r#"replace net (net)#1 {"size":1}; changed:  (forced)"#);
    assert!(lines[1].starts_with("replace vm (vm)#2"), "vm holds net's id with replace policy: {lines:?}");
    assert_eq!(lines.len(), 4);
    let (res, events) = {
        let c = Collect::default();
        let r = apply_with(&g, &mut state, &reg, &opts.clone().log(c.log())).await;
        (r, c.events())
    };
    assert_eq!(res.unwrap(), Report {
        created: 2,
        deleted: 2,
        ..Default::default()
    });
    assert!(
        events
            .iter()
            .any(
                |e| matches!(
                    e,
                    Event:: Planned(
                        planned
                    ) if planned.node.to_string() == "net" && planned.plan == Intent:: Replace(ReplaceIntent {
                        forced: true,
                        reason: None
                    })
                )
            )
    );
    assert_eq!(state.current(&NodeId::new("net")).unwrap().outputs["id"], json!("net-3"));
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().inputs["net"], json!("net-3"));
    assert!(
        matches!(
            diff_with(&g, &state, &reg, &Options::default().replace(NodeId::new("nope"))).await,
            Err(ApplyError::Invalid(_))
        )
    );
    state.forget_instances(&NodeId::new("vm")).unwrap();
    let lines: Vec<String> =
        diff_with(&g, &state, &reg, &Options::default().replace(NodeId::new("vm")))
            .await
            .unwrap()
            .actions
            .iter()
            .map(compact)
            .collect();
    assert!(lines[0].starts_with("create vm"), "{lines:?}");
}

#[tokio::test]
async fn forget_leaves_the_resource_alone_and_apply_recreates() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let forgotten = state.forget_instances(&NodeId::new("vm")).unwrap();
    assert_eq!(forgotten.len(), 1);
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"create vm {"image":"a","net":"net-1","size":1}"#]);
    state.forget_instances(&NodeId::new("vm")).unwrap();
    let g2 = Graph::new().root_node(thing("net", 1));
    let report = run(&g2, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        forgotten: 1,
        ..Default::default()
    });
    assert!(cloud.take_log().is_empty());
}

#[tokio::test]
async fn ids_are_structural_and_states_migrate_from_version_two() {
    let ab = NodeId::new("a").child("b");
    assert_eq!(ab.segments(), ["a", "b"]);
    assert_ne!(NodeId::new("a/b"), ab, "a string is one segment, never parsed");
    assert!(ab.starts_with(&NodeId::new("a")));
    assert!(!NodeId::new("ab").starts_with(&NodeId::new("a")));
    assert_eq!(serde_json::to_value(&ab).unwrap(), json!("a/b"));
    assert_eq!(serde_json::from_value::<NodeId>(json!("a/b")).unwrap(), ab);
    assert!(serde_json::from_value::<NodeId>(json!("a//b")).is_err());
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let bad = Graph::new().root_node(thing("a/b", 1));
    assert!(matches!(run(&bad, &mut State::new(), &reg).await, Err(ApplyError::Invalid(_))));
    let mut state = State::new();
    run(&Graph::new().root_node(thing("vm", 1)), &mut state, &reg).await.unwrap();
    let mut older = state.to_json();
    older["version"] = json!(3);
    assert!(
        matches!(State::from_json(older), Err(ApplyError::Version(VersionError { supported: STATE_VERSION, .. })))
    );
}

async fn import(
    graph: &Graph,
    state: &mut State,
    reg: &Registry,
    node: &NodeId,
    id: &Json,
) -> Result<InstanceId, ApplyError> {
    return adastra::import(graph, std::mem::take(state), reg, node, id).await.store(state).map(Option::unwrap);
}

#[tokio::test]
async fn import_adopts_a_resource_and_apply_reconciles_it() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&Graph::new().root_node(thing("net", 1)), &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.drift.lock().unwrap().push(("vm-77".into(), json!({
        "size": 3,
        "image": "a",
        "net": "net-1"
    })));
    let events = Collect::default();
    let iid =
        import_with(
            &g,
            &mut state,
            &reg,
            &NodeId::new("vm"),
            &json!("vm-77"),
            &Options::default().log(events.log()),
        )
            .await
            .unwrap();
    assert_eq!(cloud.take_log(), vec![r#"import vm "vm-77""#]);
    let vm = state.current(&NodeId::new("vm")).unwrap();
    assert_eq!(vm.id, iid);
    assert_eq!(vm.outputs["id"], json!("vm-77"));
    assert_eq!(vm.refs, vec![InstanceRef {
        node: NodeId::new("net"),
        instance: Some(InstanceId(1)),
        strong: true
    }]);
    let entries = events.entries();
    assert_eq!(entries.len(), 2);
    assert!(matches!(entries[0], (Event::Started(StartedEvent { action: Op::Import, .. }), 1)));
    assert!(matches!(entries[1], (Event::Imported(_), 0)));
    assert_eq!(
        diff_lines(&g, &state, &reg).await,
        vec![r#"update vm (vm)#2 {"image":"a","net":"net-1","size":1}; changed: size: 3 -> 1"#]
    );
    cloud.take_log();
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"update vm {"image":"a","net":"net-1","size":1}"#]);
    assert!(
        matches!(import(&g, &mut state, &reg, &NodeId::new("vm"), &json!("x")).await, Err(ApplyError::Invalid(_)))
    );
}

async fn import_with(
    graph: &Graph,
    state: &mut State,
    reg: &Registry,
    node: &NodeId,
    id: &Json,
    opts: &Options,
) -> Result<InstanceId, ApplyError> {
    return adastra::import_with(graph, std::mem::take(state), reg, node, id, opts)
        .await
        .store(state)
        .map(Option::unwrap);
}

#[tokio::test]
async fn independent_operations_run_in_parallel_up_to_the_limit() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    *cloud.latency.lock().unwrap() = std::time::Duration::from_millis(40);
    let mut g = Graph::new();
    for i in 0 .. 6 {
        g = g.root_node(thing(&format!("t{i}"), 1));
    }
    let mut state = State::new();
    let started = std::time::Instant::now();
    let report = apply_with(&g, &mut state, &reg, &Options::default().parallelism(3)).await.unwrap();
    let took = started.elapsed();
    assert_eq!(report, Report {
        created: 6,
        ..Default::default()
    });
    assert_eq!(cloud.max_in_flight.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(took < std::time::Duration::from_millis(6 * 40), "{took:?}");
    assert_eq!(state.nodes.len(), 6);
    let mut ids: Vec<u64> = state.instances().map(|(_, i)| i.id.0).collect();
    ids.sort();
    assert_eq!(ids, (1 ..= 6).collect::<Vec<_>>());
    cloud.max_in_flight.store(0, std::sync::atomic::Ordering::SeqCst);
    apply_with(&Graph::new(), &mut state, &reg, &Options::default().parallelism(8)).await.unwrap();
    assert_eq!(cloud.max_in_flight.load(std::sync::atomic::Ordering::SeqCst), 6);
    cloud.max_in_flight.store(0, std::sync::atomic::Ordering::SeqCst);
    let chain = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    apply_with(&chain, &mut state, &reg, &Options::default().parallelism(8)).await.unwrap();
    assert_eq!(cloud.max_in_flight.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn integral_floats_and_integers_are_the_same_number() {
    assert_eq!(Value::from(json!(2048.0)), Value::from(json!(2048)));
    assert_ne!(Value::from(json!(2048.5)), Value::from(json!(2048)));
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("a", 2048)), &mut state, &reg).await.unwrap();
    let as_float =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("a"), "a", TypeId::new("thing"), Expr::map([("size", Expr::lit(2048.0))])),
        );
    assert!(diff(&as_float, &reload(&state), &reg).await.unwrap().is_empty());
}

#[tokio::test]
async fn merging_a_differently_defined_node_is_an_error() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut a = State::new();
    run(&Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a")), &mut a, &reg).await.unwrap();
    let moved = a.export_nodes(&[NodeId::new("vm")]).unwrap();
    let mut b = State::new();
    run(&Graph::new().root_node(thing("net", 2)), &mut b, &reg).await.unwrap();
    assert!(matches!(b.merge(moved), Err(ApplyError::Invalid(m)) if m.contains("define it differently")));
}

#[tokio::test]
async fn nodes_without_a_descriptor_are_invalid() {
    let cloud = Cloud::new();
    let g =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("vm"), " ", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))])),
        );
    let err = diff(&g, &State::new(), &registry(&cloud)).await.unwrap_err();
    assert!(matches!(&err, ApplyError:: Invalid(m) if m.contains("needs a descriptor")), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operations_run_on_spawned_tasks_of_a_threaded_runtime() {
    let cloud = Cloud::new();
    let reg = std::sync::Arc::new(registry(&cloud));
    let graph = Graph::new().root_node(thing("a", 1)).root_node(thing("b", 1));
    let lines = tokio::spawn({
        let (graph, reg) = (graph.clone(), reg.clone());
        async move {
            return diff_lines(&graph, &State::new(), &reg).await;
        }
    }).await.unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let options = Options::default().parallelism(2).log(Log::silent());
    let report = tokio::spawn(async move {
        let mut state = State::new();
        return apply_with(&graph, &mut state, &reg, &options).await;
    }).await.unwrap().unwrap();
    assert_eq!(report.created, 2);
}

#[tokio::test]
async fn partial_create_is_recorded_and_replaced_next_time() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().root_node(thing("vm", 1));
    cloud.fail_once("partial create vm");
    let err = run(&g, &mut state, &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(OpFailure {
        action: Op::Create,
        source: OpError::Failed(_),
        ..
    })), "{err}");
    let cur = state.current(&NodeId::new("vm")).unwrap();
    assert!(cur.partial);
    assert_eq!(cur.outputs["id"], json!("vm-1"));
    cloud.take_log();
    let lines = diff_lines(&g, &state, &reg).await;
    assert!(lines[0].starts_with("replace vm (vm)#1"), "{lines:?}");
    assert!(lines[0].contains("partially created"), "{lines:?}");
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"create vm {"size":1}"#, "delete vm-1"]);
    assert!(!state.current(&NodeId::new("vm")).unwrap().partial);
}

#[tokio::test]
async fn partial_update_keeps_old_inputs_and_retries() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("vm", 1)), &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.fail_once("partial update vm");
    let g = Graph::new().root_node(thing("vm", 2));
    assert!(run(&g, &mut state, &reg).await.is_err());
    let cur = state.current(&NodeId::new("vm")).unwrap();
    assert!(!cur.partial);
    assert_eq!(cur.inputs["size"], json!(1), "inputs stay at the last complete update");
    assert_eq!(cur.outputs["size"], json!(2), "outputs hold what the provider reported");
    assert_eq!(cur.generation, 2);
    cloud.take_log();
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"update vm {"size":2}"#]);
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().inputs["size"], json!(2));
}

#[tokio::test]
async fn redacted_inputs_plan_as_unchanged() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("db"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).sensitive_input("password"),
            ),
        )
        .unwrap();
    let db = |name: &str, pw: Expr| {
        return NodeDef::new(
            NodeId::new("db"),
            "db",
            TypeId::new("db"),
            Expr::map([("name", Expr::lit(name)), ("password", pw)]),
        );
    };
    let mut state = State::new();
    run(&Graph::new().root_node(db("main", Expr::lit("hunter2"))), &mut state, &reg).await.unwrap();
    let hidden = Graph::new().root_node(db("main", Expr::redacted()));
    assert!(diff(&hidden, &state, &reg).await.unwrap().is_empty());
    let public = sanitize(&state, &reg).unwrap();
    assert!(diff(&hidden, &public, &reg).await.unwrap().is_empty());
    let renamed = Graph::new().root_node(db("other", Expr::redacted()));
    let lines = diff_lines(&renamed, &public, &reg).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("replace db (db)#1 "), "{}", lines[0]);
    assert!(lines[0].contains(r#""password":{"$redacted":true}"#), "{}", lines[0]);
    assert!(lines[0].contains("name: \"main\" -> \"other\"") && !lines[0].contains("password:"), "{}", lines[0]);
    let fresh = diff(&hidden, &State::new(), &reg).await.unwrap();
    assert!(
        matches!(&fresh.actions[0], Action:: Create(create) if create.inputs["password"] == Value:: Redacted(None)),
        "{fresh:?}"
    );
    assert_eq!(run(&hidden, &mut state, &reg).await.unwrap(), Report::default());
    let err = run(&hidden, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(_)), "{err:?}");
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

#[tokio::test]
async fn refresh_drops_vanished_instances_and_apply_recreates_them() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.gone.lock().unwrap().push("vm-2".into());
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report, RefreshReport {
        refreshed: 1,
        vanished: 1,
        forgotten: 0,
        ..Default::default()
    });
    assert!(state.node(&NodeId::new("vm")).is_none());
    cloud.take_log();
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"create vm {"image":"a","net":"net-1","size":1}"#]);
}

#[tokio::test]
async fn refresh_records_drift_and_the_next_apply_reconciles_by_policy() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report, RefreshReport {
        refreshed: 2,
        ..Default::default()
    });
    assert_eq!(cloud.take_log().len(), 2);
    assert!(diff(&g, &state, &reg).await.unwrap().is_empty());
    cloud.drift.lock().unwrap().push(("vm-2".into(), json!({
        "size": 5
    })));
    let (res, events) = {
        let c = Collect::default();
        let r = refresh_with(&mut state, &reg, &Options::default().log(c.log())).await;
        (r, c.events())
    };
    assert_eq!(res.unwrap(), RefreshReport {
        refreshed: 2,
        drifted: 1,
        ..Default::default()
    });
    assert!(events.contains(&Event::Refreshed(RefreshedEvent {
        node: NodeId::new("vm"),
        descriptor: "vm".into(),
        type_id: TypeId::new("thing"),
        instance: InstanceId(2),
        drifted: true
    })));
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().inputs["size"], json!(5));
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().outputs["size"], json!(5));
    cloud.take_log();
    assert_eq!(
        diff_lines(&g, &state, &reg).await,
        vec![r#"update vm (vm)#2 {"image":"a","net":"net-1","size":1}; changed: size: 5 -> 1"#]
    );
    cloud.take_log();
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"update vm {"image":"a","net":"net-1","size":1}"#]);
}

#[tokio::test]
async fn refresh_recreates_and_collects_a_temporary_needed_to_read() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let cred =
        NodeDef::new(
            NodeId::new("cred"),
            "cred",
            TypeId::new("cred"),
            Expr::map([("user", Expr::lit("bob"))]),
        );
    let vm =
        NodeDef::new(
            NodeId::new("vm"),
            "vm",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1)), ("token", Expr::weak(NodeId::new("cred"), "token"))]),
        );
    let g = Graph::new().node(cred).root_node(vm);
    run(&g, &mut state, &reg).await.unwrap();
    assert!(state.current(&NodeId::new("cred")).is_none());
    cloud.take_log();
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report, RefreshReport {
        refreshed: 1,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log[0].starts_with("create cred"));
    assert!(log[1].starts_with("refresh vm"));
    assert!(log[1].contains("tok-"), "refresh sees the live token: {}", log[1]);
    assert!(log[2].starts_with("delete cred-"));
    assert!(state.current(&NodeId::new("cred")).is_none());
    assert!(state.current(&NodeId::new("vm")).unwrap().inputs["token"].ephemeral().is_some());
}

#[tokio::test]
async fn refresh_stores_changed_outputs_without_calling_them_drift() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g, &mut state, &reg).await.unwrap();
    cloud.drift.lock().unwrap().push(("vm-2".into(), json!({
        "users":["lb-1"]
    })));
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report, RefreshReport {
        refreshed: 2,
        ..Default::default()
    });
    let vm = state.current(&NodeId::new("vm")).unwrap();
    assert_eq!(vm.outputs["users"], json!(["lb-1"]));
    assert!(vm.inputs.get("users").is_none());
}

async fn refresh_with(state: &mut State, reg: &Registry, opts: &Options) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh_with(std::mem::take(state), reg, opts).await.store(state);
}

#[test]
fn registering_a_type_twice_is_an_error() {
    let cloud = Cloud::new();
    let mut reg = registry(&cloud);
    let res =
        reg.register_untyped(
            TypeId::new("thing"),
            Mock::new(&cloud, Schema::new().input(Pattern::root(), ChangePolicy::Replace)),
        );
    assert!(matches!(res, Err(ApplyError::DuplicateType(t)) if t == TypeId:: new("thing")));
}

#[tokio::test]
async fn rename_keeps_the_resource_and_rewrites_references() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    state.rename(&NodeId::new("net"), &NodeId::new("network")).unwrap();
    assert!(state.node(&NodeId::new("net")).is_none());
    let vm = state.current(&NodeId::new("vm")).unwrap();
    assert_eq!(vm.refs[0].node, NodeId::new("network"));
    assert_eq!(vm.def.inputs.ref_nodes().into_iter().collect::<Vec<_>>(), vec![NodeId::new("network")]);
    let g2 = Graph::new().node(thing("network", 1)).root_node(vm_on("network", 1, "a"));
    assert!(diff(&g2, &state, &reg).await.unwrap().is_empty());
    assert_eq!(run(&g2, &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    assert!(matches!(state.rename(&NodeId::new("vm"), &NodeId::new("network")), Err(ApplyError::Invalid(_))));
}

#[test]
fn reports_read_as_counts_in_a_fixed_order() {
    let report = Report {
        created: 2,
        updated: 1,
        deleted: 3,
        forgotten: 0,
    };
    assert_eq!(report.to_string(), "created 2, updated 1, deleted 3");
    assert_eq!(Report::default().to_string(), "no changes");
    let refreshed = RefreshReport {
        refreshed: 5,
        drifted: 1,
        vanished: 1,
        forgotten: 1,
    };
    assert_eq!(refreshed.to_string(), "refreshed 5, drifted 1, vanished 1, forgot 1");
    assert_eq!(RefreshReport::default().to_string(), "no changes");
}

#[tokio::test]
async fn sanitize_redacts_values_read_from_sensitive_outputs() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("secret"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).sensitive_output("value"),
            ),
        )
        .unwrap();
    reg
        .register_untyped(
            TypeId::new("thing"),
            Mock::new(&cloud, Schema::new().input(Pattern::root(), ChangePolicy::Replace).sensitive_output("key")),
        )
        .unwrap();
    let mut state = State::new();
    let g =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("s"),
                    "s",
                    TypeId::new("secret"),
                    Expr::map([("value", Expr::lit("s3cret"))]),
                ).sensitive("value"),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("app"),
                    "app",
                    TypeId::new("thing"),
                    Expr::map([("key", Expr::strong(NodeId::new("s"), "value"))]),
                ),
            );
    run(&g, &mut state, &reg).await.unwrap();
    let public = sanitize(&state, &reg).unwrap();
    let text = serde_json::to_string(&public.to_json()).unwrap();
    assert!(!text.contains("s3cret"), "{text}");
    assert!(public.current(&NodeId::new("app")).unwrap().inputs["key"].redacted().is_some());
    assert!(diff(&g, &public, &reg).await.unwrap().is_empty());
}

#[tokio::test]
async fn sanitized_state_hides_secrets_but_still_diffs() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("db"),
            Mock::new(
                &cloud,
                Schema::new()
                    .input(Pattern::root(), ChangePolicy::Replace)
                    .sensitive_input("password")
                    .sensitive_output("password"),
            ),
        )
        .unwrap();
    let mut state = State::new();
    let db = |pw: &str| {
        return NodeDef::new(
            NodeId::new("db"),
            "db",
            TypeId::new("db"),
            Expr::map([("name", Expr::lit("main")), ("password", Expr::lit(pw))]),
        );
    };
    run(&Graph::new().root_node(db("hunter2")), &mut state, &reg).await.unwrap();
    let public = sanitize(&state, &reg).unwrap();
    assert!(public.is_sanitized());
    let text = serde_json::to_string(&public.to_json()).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("main"));
    let inst = public.current(&NodeId::new("db")).unwrap();
    assert!(inst.inputs["password"].redacted().is_some());
    assert!(inst.outputs["password"].redacted().is_some());
    assert!(inst.provider_state.redacted().is_some());
    assert!(
        matches!(
            run(&Graph::new().root_node(db("hunter2")), &mut public.clone(), &reg).await,
            Err(ApplyError::Sanitized)
        )
    );
    assert!(matches!(refresh(&mut public.clone(), &reg).await, Err(ApplyError::Sanitized)));
    assert!(diff(&Graph::new().root_node(db("hunter2")), &public, &reg).await.unwrap().is_empty());
    let lines = diff_lines(&Graph::new().root_node(db("hunter3")), &public, &reg).await;
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0],
        r#"replace db (db)#1 {"name":"main","password":{"$redacted":true}}; changed: password: {"$redacted":true} -> {"$redacted":true}"#
    );
    assert!(cloud.take_log().len() == 1, "only the initial create");
    let again = reload(&public);
    assert_eq!(again, public);
    assert_eq!(sanitize(&public, &reg).unwrap(), public);
}

#[test]
#[should_panic(expected = "inputs that are not a map")]
fn setting_an_input_on_non_map_inputs_panics() {
    let _ =
        NodeDef::new::<Json>(
            NodeId::new("x"),
            "x",
            TypeId::new("thing"),
            Expr::lit(1),
        ).input::<i64>("size", Field::lit(1));
}

#[tokio::test]
async fn state_missing_a_field_is_corrupt_not_empty() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("net", 1)), &mut state, &reg).await.unwrap();
    assert_eq!(reload(&state), state);
    let mut truncated = state.to_json();
    truncated["nodes"]["net"].as_object_mut().unwrap().remove("current");
    assert!(matches!(State::from_json(truncated), Err(ApplyError::Corrupt(_))));
    let mut unversioned = state.to_json();
    unversioned.as_object_mut().unwrap().remove("version");
    assert!(matches!(State::from_json(unversioned), Err(ApplyError::Corrupt(_))));
}

#[tokio::test]
async fn the_log_sees_each_completion_as_it_happens_with_in_progress_counts() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let g = Graph::new().root_node(thing("a", 1)).root_node(thing("b", 1)).root_node(thing("c", 1));
    let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    *cloud.hold.lock().unwrap() = Some(("b".into(), release.clone()));
    cloud.fail_once("create c");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, usize)>::new()));
    let log = {
        let seen = seen.clone();
        Log::new(move |e, n| {
            let kind = match e {
                Event::Started(_) => "start",
                Event::Created(_) => "done",
                Event::Failed(_) => "fail",
                _ => return,
            };
            let mut seen = seen.lock().unwrap();
            seen.push((format!("{kind} {}", e.node()), n));
            let names: Vec<&str> = seen.iter().map(|(s, _)| s.as_str()).collect();
            if names.contains(&"done a") && names.contains(&"fail c") {
                release.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        })
    };
    let err =
        apply_with(&g, &mut State::new(), &reg, &Options::default().parallelism(3).log(log)).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(OpFailure { action: Op::Create, .. })), "{err}");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[..3], [("start a".to_string(), 1), ("start b".to_string(), 2), ("start c".to_string(), 3)]);
    let mut middle: Vec<&str> = seen[3 .. 5].iter().map(|(s, _)| s.as_str()).collect();
    middle.sort();
    assert_eq!(middle, ["done a", "fail c"]);
    assert_eq!(seen[3 .. 5].iter().map(|(_, n)| *n).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(seen[5..], [("done b".to_string(), 0)]);
}

fn thing(id: &str, size: i64) -> NodeDef {
    return NodeDef::new(NodeId::new(id), id, TypeId::new("thing"), Expr::map([("size", Expr::lit(size))]));
}

#[tokio::test]
async fn update_refused_by_provider_escalates_to_replacement() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g1 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 1, "a"));
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.force_replace.lock().unwrap().push("vm".into());
    let g2 = Graph::new().node(thing("net", 1)).root_node(vm_on("net", 2, "a"));
    let (res, events) = run_collect(&g2, &mut state, &reg).await;
    let report = res.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 1,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log[0], "refuse-update vm");
    assert!(log.contains(&r#"create vm {"image":"a","net":"net-1","size":2}"#.to_string()));
    assert!(log.contains(&"delete vm-2".to_string()));
    assert!(
        events
            .iter()
            .any(
                |e| matches!(
                    e,
                    Event:: Planned(
                        PlannedEvent { plan: Intent::Replace(ReplaceIntent { reason: Some(r), .. }), .. }
                    ) if r.starts_with("provider")
                )
            )
    );
    let ns = state.node(&NodeId::new("vm")).unwrap();
    assert!(ns.previous.is_empty());
    assert_eq!(ns.current.as_ref().unwrap().outputs["id"], json!("vm-3"));
    assert_eq!(ns.current.as_ref().unwrap().inputs["size"], json!(2));
}

fn vm_on(net: &str, size: i64, image: &str) -> NodeDef {
    return NodeDef::new(
        NodeId::new("vm"),
        "vm",
        TypeId::new("thing"),
        Expr::map(
            [
                ("size", Expr::lit(size)),
                ("image", Expr::lit(image)),
                ("net", Expr::strong(NodeId::new(net), "id")),
            ],
        ),
    );
}
