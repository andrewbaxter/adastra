mod common;

use {
    adastra::*,
    common::*,
    serde_json::json,
    std::sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

async fn apply_with(graph: &Graph, state: &mut State, reg: &Registry, opts: &Options) -> Result<Report, ApplyError> {
    return adastra::apply_with(graph, std::mem::take(state), reg, opts).await.store(state);
}

#[tokio::test]
async fn deposed_instance_is_deleted_after_updating_strong_dependents_or_they_are_replaced_when_updating_would_cycle() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    for (
        dbc,
        expect,
    ) in [
        (false, vec![r#"create net {"image":"b"}"#, r#"update vm {"size":"net-3"}"#, "delete net-1"]),
        (true, vec!["delete vm-5", "delete net-4", r#"create net {"image":"b"}"#, r#"create vm {"size":"net-6"}"#]),
    ] {
        let mut state = State::new();
        let mk = |image: &str| {
            let net =
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit(image))]),
                );
            return Graph::new()
                .node(if dbc {
                    net.after(EventRef::PreviousDelete(NodeId::new("net")))
                } else {
                    net
                })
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
        assert_eq!(cloud.take_log(), expect, "delete_before_create={dbc}");
    }
}

#[tokio::test]
async fn dry_runs_gather_failures_and_report_what_they_blocked() {
    let cloud = Cloud::new();
    resource!{
        #[type_id = "test:failing"]
        #[stateless]
        Failing;
        inputs {
            name: String,
            x: i64,
        }
        outputs { y: i64, }
        async fn create(_ctx, inputs) {
            return Err(OpError::Failed(format!("{} cannot compute {}", inputs.name, inputs.x)));
        }
    }
    let mut reg = registry(&cloud);
    reg.register(FailingRegistration).unwrap();
    let mut g = Graph::new();
    let mut failing = |id: &str, x: i64| {
        g.add(BuildFailing {
            id: NodeId::new(id),
            descriptor: id.into(),
            name: id.into(),
            x: x.into(),
        }.build());
        return FailingRef::of(NodeId::new(id));
    };
    let a = failing("a", 1);
    let b = failing("b", 2);
    g.add_root(
        NodeDef::new(NodeId::new("reader"), "reader", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))]))
            .input::<i64>("a", a.y())
            .input::<i64>("b", b.y()),
    );
    g.add_root(
        NodeDef::new(NodeId::new("alone"), "alone", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))])),
    );
    let err = diff(&g, &State::new(), &reg).await.unwrap_err();
    let ApplyError::Failures(f) = &err else {
        panic!("{err}");
    };
    let text = err.to_string();
    assert!(text.contains("a cannot compute 1") && text.contains("b cannot compute 2"), "{text}");
    assert_eq!(f.errors.len(), 2);
    assert_eq!(f.blocked, vec![NodeId::new("reader")]);
    let diffs = cloud.take_diffs();
    assert!(diffs.iter().any(|l| l.starts_with("diff-create alone")), "independent work is still planned: {diffs:?}");
    assert!(!diffs.iter().any(|l| l.starts_with("diff-create reader")), "{diffs:?}");
    let mut state = State::new();
    let err = run(&g, &mut state, &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(_)), "applies still halt at the first failure: {err}");
}

#[tokio::test]
async fn ephemeral_stateless_outputs_are_recomputed_when_a_reader_acts() {
    static COUNTER: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
    let cloud = Cloud::new();
    resource!{
        #[type_id = "test:tick"]
        #[stateless]
        Tick;
        inputs { base: i64, }
        outputs {
            now: Ephemeral < i64 >,
        }
        async fn create(_ctx, inputs) {
            return Ok(
                TypedCreated::new(TickOutputFields { now: Field::lit(inputs.base + COUNTER.load(Ordering::SeqCst)) })
            );
        }
    }
    let mut reg = registry(&cloud);
    reg.register(TickRegistration).unwrap();
    let mk_sized = |size: i64| {
        let mut g = Graph::new();
        g.add(BuildTick {
            id: NodeId::new("tick"),
            descriptor: "tick".into(),
            base: 10.into(),
        }.build());
        let tick = TickRef::of(NodeId::new("tick"));
        g.add_root(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(size))]),
            ).input::<i64>("now", tick.now().to_non_ephemeral()),
        );
        return g;
    };
    let mk = || mk_sized(1);
    let mut state = State::new();
    run(&mk(), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create vm {"now":11,"size":1}"#]);
    assert!(
        state.current(&NodeId::new("tick")).unwrap().outputs.get("now").is_none(),
        "ephemeral outputs are not stored"
    );
    assert!(diff(&mk(), &state, &reg).await.unwrap().is_empty());
    COUNTER.store(2, Ordering::SeqCst);
    assert!(diff(&mk(), &state, &reg).await.unwrap().is_empty(), "nothing reruns tick unless a reader acts");
    let lines: Vec<String> = diff(&mk_sized(2), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l.starts_with("update tick")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("replace vm")), "{lines:?}");
    run(&mk_sized(2), &mut state, &reg).await.unwrap();
    assert!(cloud.take_log().iter().any(|l| l == r#"create vm {"now":12,"size":2}"#));
    let (state, result) = refresh(reload(&state), &reg).await.into_parts();
    result.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"refresh vm {"now":12,"size":2}"#], "refreshing needs no graph");
    let mut state = reload(&state);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert!(state.nodes.is_empty(), "deleting needs no graph");
}

#[tokio::test]
async fn expired_nodes_are_replaced_and_updates_keep_the_creation_time() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let start = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    let at = |secs: u64| {
        return Options::default().log(Log::silent()).now(start + std::time::Duration::from_secs(secs));
    };
    let mk = |size: i64| {
        return Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("thing"),
                Expr::map([("size", Expr::lit(size))]),
            ).expire_after(std::time::Duration::from_secs(100)),
        );
    };
    let mut state = State::new();
    apply_with(&mk(1), &mut state, &reg, &at(0)).await.unwrap();
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().created_at, 1_000_000);
    cloud.take_log();
    assert!(diff_with(&mk(1), &state, &reg, &at(99)).await.unwrap().is_empty());
    apply_with(&mk(2), &mut state, &reg, &at(50)).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"update vm {"size":2}"#]);
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().created_at, 1_000_000, "updating is not creating");
    let report = diff_with(&mk(2), &state, &reg, &at(100)).await.unwrap();
    let lines: Vec<String> = report.actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l.starts_with("replace vm") && l.contains("expired after 100s")), "{lines:?}");
    let (r, events) = {
        let collect = Collect::default();
        let r = apply_with(&mk(2), &mut state, &reg, &at(100).log(collect.log())).await;
        (r, collect.events())
    };
    r.unwrap();
    assert!(
        events
            .iter()
            .any(
                |e| matches!(
                    e,
                    Event:: Planned(
                        PlannedEvent { plan: Intent::Replace(ReplaceIntent { reason: Some(r), .. }), .. }
                    ) if r == "expired"
                )
            ),
        "{events:?}"
    );
    let log = cloud.take_log();
    assert!(log[0].starts_with("create vm") && log[1].starts_with("delete vm-"), "{log:?}");
    assert_eq!(state.current(&NodeId::new("vm")).unwrap().created_at, 1_000_100);
    assert!(diff_with(&mk(2), &state, &reg, &at(199)).await.unwrap().is_empty());
}

#[tokio::test]
async fn generation_pseudo_output_triggers_replacement_on_any_change() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |size: i64| {
        return Graph::new()
            .root_node(
                NodeDef::new(
                    NodeId::new("cfg"),
                    "cfg",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(size))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("worker"),
                    "worker",
                    TypeId::new("thing"),
                    Expr::map([("image", Expr::lit("x")), ("restart_on", Expr::Ref(Reference {
                        node: NodeId::new("cfg"),
                        target: Target::Generation,
                        weak: true,
                    }))]),
                ),
            );
    };
    run(&mk(1), &mut state, &reg).await.unwrap();
    assert_eq!(state.current(&NodeId::new("cfg")).unwrap().generation, 1);
    assert_eq!(state.current(&NodeId::new("worker")).unwrap().inputs["restart_on"], json!(1));
    cloud.take_log();
    assert!(diff(&mk(1), &state, &reg).await.unwrap().is_empty());
    let report = run(&mk(2), &mut state, &reg).await.unwrap();
    assert_eq!((report.updated, report.created, report.deleted), (1, 1, 1));
    assert_eq!(state.current(&NodeId::new("cfg")).unwrap().generation, 2);
    let log = cloud.take_log();
    assert_eq!(log[0], r#"update cfg {"size":2}"#);
    assert!(log.contains(&r#"create worker {"image":"x","restart_on":2}"#.to_string()), "{log:?}");
}

#[tokio::test]
async fn list_insertions_report_one_change_at_the_inserted_index() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("fw"),
            Mock::new(
                &cloud,
                Schema::new()
                    .input(Pattern::root(), ChangePolicy::Update)
                    .input(Pattern::from("rules").any().key("port"), ChangePolicy::Replace),
            ),
        )
        .unwrap();
    let mut state = State::new();
    let mk =
        |rules: serde_json::Value| NodeDef::new(
            NodeId::new("fw"),
            "fw",
            TypeId::new("fw"),
            Expr::map([("rules", Expr::lit(rules))]),
        );
    run(&Graph::new().root_node(mk(json!([{
        "port": 22
    }, {
        "port": 443
    }]))), &mut state, &reg).await.unwrap();
    let report = diff(&Graph::new().root_node(mk(json!([{
        "port": 22
    }, {
        "port": 80
    }, {
        "port": 443
    }]))), &state, &reg).await.unwrap();
    let [Action::Update(update)] = report.actions.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(update.changes, vec![Change {
        path: Path::from("rules").index(1),
        before: None,
        after: Some(json!({
            "port": 80
        }).into()),
        sensitive: false,
    }]);
    let report = diff(&Graph::new().root_node(mk(json!([{
        "port": 22
    }]))), &state, &reg).await.unwrap();
    let [Action::Update(update)] = report.actions.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(update.changes.len(), 1);
    assert_eq!(update.changes[0].path, Path::from("rules").index(1));
    assert!(update.changes[0].after.is_none());
    let report = diff(&Graph::new().root_node(mk(json!([{
        "port": 22
    }, {
        "port": 8443
    }]))), &state, &reg).await.unwrap();
    let Some(Action::Create(create)) = report.actions.first() else {
        panic!("positional edit of a port replaces: {report:?}");
    };
    assert_eq!(create.changes[0].path, Path::from("rules").index(1).key("port"));
}

fn named_registry(cloud: &Arc<Cloud>) -> Registry {
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("named"),
            Mock::new(cloud, Schema::new().input(Pattern::root(), ChangePolicy::Replace)),
        )
        .unwrap();
    return reg;
}

fn net_and_reader(net: &str, vm: &str, image: &str, weak: bool) -> Graph {
    let name = if weak {
        Expr::weak(NodeId::new(net), "name")
    } else {
        Expr::strong(NodeId::new(net), "name")
    };
    return Graph::new()
        .root_node(
            NodeDef::new(
                NodeId::new(net),
                net,
                TypeId::new("named"),
                Expr::map([("name", Expr::lit("core")), ("image", Expr::lit(image))]),
            ),
        )
        .root_node(NodeDef::new(NodeId::new(vm), vm, TypeId::new("named"), Expr::map([("net_name", name)])));
}

#[tokio::test]
async fn new_ephemeral_values_dirty_readers_by_policy() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mk = |inert: bool, scope: &str| {
        let vm =
            NodeDef::new(
                NodeId::new("vm"),
                "vm",
                TypeId::new("keyed"),
                Expr::map([("token", Expr::weak(NodeId::new("cred"), "token")), ("size", Expr::lit(1))]),
            );
        return Graph::new()
            .root_node(
                NodeDef::new(
                    NodeId::new("cred"),
                    "cred",
                    TypeId::new("cred"),
                    Expr::map([("scope", Expr::lit(scope))]),
                ),
            )
            .root_node(if inert {
                vm.policy("token", ChangePolicy::Inert)
            } else {
                vm
            });
    };
    let mut state = State::new();
    run(&mk(true, "x"), &mut state, &reg).await.unwrap();
    let state = reload(&state);
    cloud.take_log();
    assert!(diff(&mk(true, "x"), &state, &reg).await.unwrap().is_empty());
    assert!(
        diff(&mk(false, "x"), &state, &reg).await.unwrap().is_empty(),
        "a producer that has not acted still has the token its readers hold"
    );
    let lines = async |inert: bool| -> Vec<String> {
        return diff(&mk(inert, "y"), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    };
    let inert = lines(true).await;
    assert!(inert.iter().any(|l| l.starts_with("replace cred")), "{inert:?}");
    assert!(!inert.iter().any(|l| l.contains(" vm ")), "an inert reader ignores the new token: {inert:?}");
    let replaced = lines(false).await;
    assert!(replaced.iter().any(|l| l.starts_with("replace vm")), "the new token dirties the reader: {replaced:?}");
    let acted = cloud.take_log();
    assert!(acted.is_empty(), "diffs do not act: {acted:?}");
    let text = serde_json::to_string(&state.to_json()).unwrap();
    assert!(!text.contains("tok-"), "{text}");
}

#[tokio::test]
async fn protect_refuses_deletes_before_any_provider_call() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("db"), "db", TypeId::new("thing"), Expr::map([("image", Expr::lit("a"))])),
        );
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let g2 =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("db"), "db", TypeId::new("thing"), Expr::map([("image", Expr::lit("b"))])),
        );
    let opts = Options::default().log(Log::silent()).protect(NodeId::new("db"));
    assert!(
        matches!(diff_with(&g2, &state, &reg, &opts).await, Err(ApplyError::Protected(n)) if n.to_string() == "db")
    );
    let before = reload(&state);
    assert!(matches!(apply_with(&g2, &mut state, &reg, &opts).await, Err(ApplyError::Protected(_))));
    assert!(cloud.take_log().is_empty());
    assert_eq!(state, before);
    assert!(matches!(apply_with(&Graph::new(), &mut state, &reg, &opts).await, Err(ApplyError::Protected(_))));
    assert!(
        matches!(
            apply_with(&g, &mut state, &reg, &Options::default().protect(NodeId::new("nope"))).await,
            Err(ApplyError::Invalid(_))
        )
    );
    assert!(apply_with(&g, &mut state, &reg, &opts).await.is_ok());
}

#[tokio::test]
async fn reader_of_replaced_node_it_holds_is_classified_without_waiting() {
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
    let lines: Vec<String> = diff(&mk("b"), &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l.starts_with("replace vm") && l.contains(r#"{"$unknown":true}"#)), "{lines:?}");
}

#[tokio::test]
async fn reader_outcome_does_not_depend_on_id_order_or_parallelism() {
    for (weak, expect) in [(false, (4, 2, 2, true)), (true, (2, 1, 1, false))] {
        let mut outcomes = Vec::new();
        for (net, vm) in [("net", "vm"), ("z_net", "a_vm")] {
            for par in [1usize, 4] {
                let cloud = Cloud::new();
                let reg = named_registry(&cloud);
                let mut state = State::new();
                run(&net_and_reader(net, vm, "a", weak), &mut state, &reg).await.unwrap();
                cloud.take_log();
                let opts = Options::default().log(Log::silent()).parallelism(par);
                let p = diff_with(&net_and_reader(net, vm, "b", weak), &state, &reg, &opts).await.unwrap();
                let r = apply_with(&net_and_reader(net, vm, "b", weak), &mut state, &reg, &opts).await.unwrap();
                let touched_reader = cloud.take_log().iter().any(|l| l.contains(vm));
                outcomes.push((p.actions.len(), r.created, r.deleted, touched_reader));
            }
        }
        assert!(outcomes.iter().all(|o| *o == outcomes[0]), "weak={weak}: {outcomes:?}");
        assert_eq!(
            outcomes[0],
            expect,
            "weak={weak}: a strong dependent sees unknown, a weak reader waits and compares"
        );
    }
}

#[tokio::test]
async fn refresh_can_be_scoped_to_a_subgraph() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g =
        Graph::new()
            .node(
                NodeDef::new(
                    NodeId::new("net"),
                    "net",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(1))]),
                ),
            )
            .node(
                NodeDef::new(
                    NodeId::new("vm"),
                    "vm",
                    TypeId::new("thing"),
                    Expr::map([("net", Expr::strong(NodeId::new("net"), "id"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("app"),
                    "app",
                    TypeId::new("thing"),
                    Expr::map([("vm", Expr::strong(NodeId::new("vm"), "id"))]),
                ),
            )
            .root_node(
                NodeDef::new(
                    NodeId::new("other"),
                    "other",
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(1))]),
                ),
            );
    run(&g, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let refreshed = async |opts: Options, cloud: &Cloud| -> Vec<String> {
        refresh_with(&mut state.clone(), &reg, &opts).await.unwrap();
        let mut out: Vec<String> =
            cloud
                .take_log()
                .iter()
                .filter_map(|l| l.strip_prefix("refresh "))
                .map(|l| l.split(' ').next().unwrap().to_string())
                .collect();
        out.sort();
        return out;
    };
    assert_eq!(
        refreshed(Options::default().log(Log::silent()).scope(Scope::exact([NodeId::new("vm")])), &cloud).await,
        vec!["vm"]
    );
    assert_eq!(
        refreshed(Options::default().log(Log::silent()).scope(Scope::dependents([NodeId::new("vm")])), &cloud).await,
        vec!["app", "vm"]
    );
    assert_eq!(
        refreshed(Options::default().log(Log::silent()).scope(Scope::dependencies([NodeId::new("vm")])), &cloud).await,
        vec!["net", "vm"]
    );
    assert_eq!(refreshed(Options::default().log(Log::silent()), &cloud).await, vec!["app", "net", "other", "vm"]);
    let r =
        refresh_with(
            &mut state,
            &reg,
            &Options::default().log(Log::silent()).scope(Scope::exact([NodeId::new("vm")])),
        )
            .await
            .unwrap();
    assert_eq!(r.refreshed, 1);
    assert!(
        matches!(
            refresh_with(&mut state, &reg, &Options::default().scope(Scope::exact([NodeId::new("nope")]))).await,
            Err(ApplyError::Invalid(_))
        )
    );
}

async fn refresh_with(state: &mut State, reg: &Registry, opts: &Options) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh_with(std::mem::take(state), reg, opts).await.store(state);
}

#[tokio::test]
async fn sanitize_redacts_sensitive_delete_parameters() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let g =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("vm"), "vm", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))]))
                .delete_params(Expr::map([("admin_password", Expr::lit("hunter2")), ("force", Expr::lit(true))]))
                .sensitive_delete_param("admin_password"),
        );
    run(&g, &mut state, &reg).await.unwrap();
    let public = sanitize(&state, &reg).unwrap();
    let text = serde_json::to_string(&public.to_json()).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains(r#""force""#));
    assert!(diff(&g, &public, &reg).await.unwrap().is_empty());
}

#[tokio::test]
async fn scheduling_is_near_linear() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let opts = Options::default().log(Log::silent());
    let mut g = Graph::new();
    for i in 0 .. 800 {
        g =
            g.root_node(
                NodeDef::new(
                    NodeId::new(format!("n{i:05}")),
                    format!("n{i:05}"),
                    TypeId::new("thing"),
                    Expr::map([("size", Expr::lit(1))]),
                ),
            );
    }
    let mut state = State::new();
    let t = std::time::Instant::now();
    apply_with(&g, &mut state, &reg, &opts).await.unwrap();
    assert!(diff_with(&g, &state, &reg, &opts).await.unwrap().is_empty());
    apply_with(&Graph::new(), &mut state, &reg, &opts).await.unwrap();
    let independent = t.elapsed();
    let mut g = Graph::new();
    for i in 0 .. 400 {
        let mut inputs = vec![("size".to_string(), Expr::lit(1))];
        if i > 0 {
            inputs.push(("prev".to_string(), Expr::strong(NodeId::new(format!("n{:05}", i - 1)), "id")));
        }
        let def =
            NodeDef::new(
                NodeId::new(format!("n{i:05}")),
                format!("n{i:05}"),
                TypeId::new("thing"),
                Expr::Map(inputs.into_iter().collect()),
            );
        g = if i == 399 {
            g.root_node(def)
        } else {
            g.node(def)
        };
    }
    let mut state = State::new();
    let t = std::time::Instant::now();
    apply_with(&g, &mut state, &reg, &opts).await.unwrap();
    apply_with(&Graph::new(), &mut state, &reg, &opts).await.unwrap();
    let chain = t.elapsed();
    assert!(state.nodes.is_empty());
    let budget = std::time::Duration::from_secs(3);
    assert!(independent < budget && chain < budget, "independent {independent:?} chain {chain:?}");
}

#[tokio::test]
async fn state_version_and_cancellation() {
    let state = State::new();
    assert_eq!(state.version, STATE_VERSION);
    let mut newer = state.to_json();
    newer["version"] = json!(STATE_VERSION + 1);
    assert!(matches!(State::from_json(newer), Err(ApplyError::Version(_))));
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let flag = Arc::new(AtomicBool::new(true));
    let g =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("a"), "a", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))])),
        );
    let mut state = State::new();
    let err =
        apply_with(&g, &mut state, &reg, &Options::default().log(Log::silent()).cancel(flag.clone()))
            .await
            .unwrap_err();
    assert!(matches!(err, ApplyError::Cancelled));
    assert!(cloud.take_log().is_empty());
    flag.store(false, Ordering::SeqCst);
    apply_with(&g, &mut state, &reg, &Options::default().log(Log::silent()).cancel(flag)).await.unwrap();
    assert!(state.current(&NodeId::new("a")).is_some());
    cloud.fail_once("update a");
    let g2 =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("a"), "a", TypeId::new("thing"), Expr::map([("size", Expr::lit(2))])),
        );
    let (r, events) = run_collect(&g2, &mut state, &reg).await;
    assert!(matches!(r, Err(ApplyError::Op(OpFailure { action: Op::Update, .. }))));
    assert!(events.iter().any(|e| matches!(e, Event::Failed(FailedEvent { action: Op::Update, .. }))));
}

#[tokio::test]
async fn stateless_resources_compute_in_diffs_and_applies() {
    let cloud = Cloud::new();
    resource!{
        #[type_id = "test:join"]
        #[stateless]
        Join;
        inputs {
            parts: Vec < String >,
        }
        outputs { value: String, }
        async fn create(_ctx, inputs) {
            return Ok(TypedCreated::new(JoinOutputFields { value: Field::lit(inputs.parts.join("-")) }));
        }
    }
    resource!{
        #[type_id = "test:upper"]
        #[stateless]
        Upper;
        inputs {
            #[sensitive]
            value: String,
        }
        outputs {
            #[sensitive]
            upper: String,
        }
        async fn create(_ctx, inputs) {
            return Ok(TypedCreated::new(UpperOutputFields { upper: Field::lit(inputs.value.to_uppercase()) }));
        }
    }
    let mut reg = registry(&cloud);
    reg.register(JoinRegistration).unwrap();
    reg.register(UpperRegistration).unwrap();
    let mut g =
        Graph
        ::new().node(
            NodeDef::new(NodeId::new("net"), "net", TypeId::new("thing"), Expr::map([("size", Expr::lit(1))])),
        );
    g.add(BuildJoin {
        id: NodeId::new("name"),
        descriptor: "name".into(),
        parts: Field::list(["vm", "prod"]),
    }.build());
    let name = JoinRef::of(NodeId::new("name"));
    g.add_root(
        NodeDef::new(
            NodeId::new("vm"),
            "vm",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1))]),
        ).input::<String>("name", name.value()),
    );
    let state = State::new();
    let lines: Vec<String> = diff(&g, &state, &reg).await.unwrap().actions.iter().map(compact).collect();
    assert!(lines.iter().any(|l| l == r#"create vm (vm) {"name":"vm-prod","size":1}"#), "{lines:?}");
    assert!(cloud.take_diffs().iter().any(|l| l.starts_with("diff-create vm")));
    let mut state = State::new();
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report.created, 2, "net is not wanted; the inline node and vm are");
    assert_eq!(cloud.take_log(), vec![r#"create vm {"name":"vm-prod","size":1}"#]);
    assert!(diff(&g, &state, &reg).await.unwrap().is_empty());
    let mut state = reload(&state);
    run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert!(state.nodes.is_empty(), "stateless nodes delete through their registered type");
    let mut g = Graph::new();
    g.add(BuildUpper {
        id: NodeId::new("u"),
        descriptor: "u".into(),
        value: "abc".into(),
    }.build());
    let u = UpperRef::of(NodeId::new("u"));
    g.add_root(
        NodeDef::new(
            NodeId::new("vm"),
            "vm",
            TypeId::new("thing"),
            Expr::map([("size", Expr::lit(1))]),
        ).input::<String>("name", u.upper()),
    );
    let mut state = State::new();
    let (r, events) = run_collect(&g, &mut state, &reg).await;
    r.unwrap();
    assert_eq!(state.current(&NodeId::new("u")).unwrap().outputs, json!({
        "upper": "ABC"
    }));
    let created_vm = events.iter().find_map(|e| match e {
        Event::Created(created) if created.node.to_string() == "vm" => Some(created.inputs.clone()),
        _ => None,
    }).unwrap();
    assert_eq!(created_vm["name"], Value::Redacted(None), "declared sensitive outputs redact their readers");
    let public = sanitize(&reload(&state), &reg).unwrap();
    assert!(public.current(&NodeId::new("u")).unwrap().outputs["upper"].redacted().is_some());
    assert!(public.current(&NodeId::new("u")).unwrap().inputs["value"].redacted().is_some());
}

#[tokio::test]
async fn type_change_diff_redacts_sensitive_inputs() {
    let cloud = Cloud::new();
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("t1"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).sensitive_input("password"),
            ),
        )
        .unwrap();
    reg
        .register_untyped(
            TypeId::new("t2"),
            Mock::new(
                &cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).sensitive_input("password"),
            ),
        )
        .unwrap();
    let mut state = State::new();
    let g1 =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("db"),
                "db",
                TypeId::new("t1"),
                Expr::map([("password", Expr::lit("hunter2"))]),
            ),
        );
    run(&g1, &mut state, &reg).await.unwrap();
    let g2 =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("db"),
                "db",
                TypeId::new("t2"),
                Expr::map([("password", Expr::lit("hunter3"))]),
            ),
        );
    let shown = render::Lines::diff(&diff(&g2, &state, &reg).await.unwrap()).text(false);
    assert!(!shown.contains("hunter"), "{shown}");
    assert!(shown.contains("password: (sensitive)"), "{shown}");
}
