mod common;

use {
    adastra::*,
    common::*,
    serde_json::json,
};

inputs!{
    #[derive(Clone, Debug)] struct FanoutInputs => FanoutFields {
        names: Vec < String >,
        size: i64,
    }
}

inputs!{
    #[derive(Clone, Debug)] struct GridInputs => GridFields {
        rows: Vec < String >,
        cols: Vec < String >,
    }
}

outputs!{
    #[derive(Clone, Debug)] struct FanoutOutputs => FanoutRefs {
        ids: std:: collections:: BTreeMap < String,
        String >,
    }
}

outputs!{
    #[derive(Clone, Debug)] struct GridOutputs => GridRefs {
        rows: std:: collections:: BTreeMap < String,
        FanoutOutputs >,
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
                    "snapshot",
                    "thing",
                    Expr::map([("of", Expr::lit("disk"))]),
                ).delete_after(EventRef::Node("ami".into())),
            )
            .root_node(NodeDef::new("ami", "thing", Expr::map([("from", Expr::weak("snapshot", "id"))])));
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(
        cloud.take_log(),
        vec![r#"create snapshot {"of":"disk"}"#, r#"create ami {"from":"snapshot-1"}"#, "delete snapshot-1"]
    );
    assert!(state.current(&"snapshot".into()).is_none());
    assert!(state.current(&"ami".into()).is_some());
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
            .root_node(NodeDef::new("dns", "thing", Expr::map([("record", Expr::lit("acme"))])))
            .root_node(
                NodeDef::new(
                    "cert",
                    "thing",
                    Expr::map([("validated_by", Expr::weak("dns", "id"))]),
                ).delete_after(EventRef::Delete("dns".into())),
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
            .node(NodeDef::new("cred", "cred", Expr::map([("scope", Expr::lit(scope))])))
            .root_node(NodeDef::new("vm", "thing", Expr::map([("who", Expr::weak("cred", "scope"))])));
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
    let graph =
        Graph::new().node(thing("net").descriptor("the network")).root_node(thing("vm").descriptor("a vm"));
    let graph = Graph {
        nodes: graph.nodes.into_iter().map(|mut n| {
            if n.id.to_string() == "vm" {
                n.inputs = Expr::map([("size", Expr::lit(1)), ("net", Expr::strong("net", "id"))]);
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
    assert_eq!(state.current(&"vm".into()).unwrap().inputs["net"], json!("net-1"));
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
            let n = NodeDef::new("vm", "thing", Expr::map([("image", Expr::lit(image))]));
            return Graph::new().root_node(if cbd {
                n.create_before_delete()
            } else {
                n.delete_before_create()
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
            .node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])).delete_before_create())
            .root_node(
                NodeDef::new(
                    "vm",
                    "thing",
                    Expr::map([("net", Expr::strong("net", "id"))]),
                ).create_before_delete(),
            );
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    let before = state.clone();
    let (r, events) = run_collect(&mk("b"), &mut state, &reg).await;
    let err = r.unwrap_err();
    assert!(matches!(err, ApplyError::Cycle(_)), "{err}");
    assert!(cloud.take_log().is_empty(), "nothing should have been touched");
    assert!(events.iter().any(|e| matches!(e, Event::Restored { .. })));
    assert_eq!(state, before);
}

#[tokio::test]
async fn descriptor_changes_are_free_and_recorded() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    run(&Graph::new().root_node(thing("vm").descriptor("old")), &mut state, &reg).await.unwrap();
    let (r, events) = run_collect(&Graph::new().root_node(thing("vm").descriptor("new")), &mut state, &reg).await;
    assert_eq!(r.unwrap(), Report::default());
    assert_eq!(state.node(&"vm".into()).unwrap().def.descriptor, "new");
    assert!(events.iter().any(|e| matches!(e, Event::Planned { descriptor, .. } if descriptor == "new")));
}

#[tokio::test]
async fn empty_graph_tears_down_in_reverse_holding_order() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph =
        Graph::new()
            .node(thing("a"))
            .node(NodeDef::new("b", "thing", Expr::map([("a", Expr::strong("a", "id"))])))
            .root_node(NodeDef::new("c", "thing", Expr::map([("b", Expr::strong("b", "id"))])));
    run(&graph, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let mut state = reload(&state);
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 3,
        forgotten: 3,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec!["delete c-3", "delete b-2", "delete a-1"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn expander_fans_out_into_children_and_reexpands_incrementally() {
    let cloud = Cloud::new();
    let reg = registry(&cloud).with_expand(Fanout { net: None }).unwrap();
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
    let p = state.current(&"pool".into()).unwrap();
    assert_eq!(p.outputs["ids"]["a"], json!("pool/a-1"));
    assert_eq!(p.expansion.as_ref().unwrap().roots, vec![NodeId::from("pool/a"), NodeId::from("pool/b")]);
    let mut state = reload(&state);
    assert_eq!(run(&pool(&["a", "b"], 1), &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    let lines: Vec<String> =
        plan(&pool(&["a", "b", "c"], 1), &state, &reg)
            .await
            .unwrap()
            .actions
            .iter()
            .map(|a| a.to_string())
            .collect();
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
        forgotten: 2,
    });
    let log = cloud.take_log();
    assert_eq!(log[0], r#"update pool/a {"size":2}"#, "{log:?}");
    assert!(log.contains(&"delete pool/b-2".to_string()) && log.contains(&"delete pool/c-4".to_string()), "{log:?}");
    assert!(state.node(&"pool/b".into()).is_none(), "children leave state with their instances");
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 2,
        forgotten: 3,
        ..Default::default()
    });
    let log = cloud.take_log();
    assert_eq!(log, vec!["delete lb-6", "delete pool/a-1"]);
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn expander_with_unknown_inputs_leaves_children_alone_in_plans() {
    let cloud = Cloud::new();
    let reg = registry(&cloud).with_expand(Fanout { net: None }).unwrap();
    let mut state = State::new();
    let mk = |image: &str| {
        let mut g = Graph::new().node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])));
        Fanout::build(&mut g, "pool", FanoutFields {
            names: Field::list([Field::<String>::strong("net", "id")]),
            size: 1.into(),
        });
        return g;
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create net {"image":"a"}"#, r#"create pool/net-1 {"size":1}"#]);
    let lines: Vec<String> =
        plan(&mk("b"), &state, &reg).await.unwrap().actions.iter().map(|a| a.to_string()).collect();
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
    let reg =
        registry(&cloud).with_expand(Fanout { net: Some("net".into()) }).unwrap().with_expand(Grid).unwrap();
    let mut state = State::new();
    let mut g = Graph::new().node(thing("net"));
    let grid = Grid::build(&mut g, "grid", GridFields {
        rows: Field::list(["r1", "r2"]),
        cols: Field::list(["c1"]),
    });
    g.add_root(
        NodeDef::new(
            "lb",
            "thing",
            Expr::default(),
        ).input::<String>("member", grid.rows().get("r2").ids().get("c1")),
    );
    let report = run(&g, &mut state, &reg).await.unwrap();
    assert_eq!(report.created, 4);
    let log = cloud.take_log();
    assert_eq!(log[0], r#"create net {"size":1}"#);
    assert!(log.contains(&r#"create grid/r1/c1 {"net":"net-1","size":1}"#.to_string()), "{log:?}");
    assert!(log.contains(&r#"create lb {"member":"grid/r2/c1-3"}"#.to_string()), "{log:?}");
    assert!(state.current(&"grid/r2".into()).unwrap().expansion.is_some());
    let report = run(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report.deleted, 4);
    let log = cloud.take_log();
    assert_eq!(log[0], "delete lb-4");
    assert_eq!(log.last().unwrap(), "delete net-1", "{log:?}");
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn expiring_outputs_are_refetched_not_reused() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |n: i64| {
        return Graph::new()
            .root_node(NodeDef::new("cred", "cred", Expr::map([("scope", Expr::lit("x"))])))
            .root_node(
                NodeDef::new(
                    "vm",
                    "thing",
                    Expr::map([("token", Expr::weak("cred", "token")), ("size", Expr::lit(n))]),
                ).policy("token", ChangePolicy::Inert),
            );
    };
    run(&mk(1), &mut state, &reg).await.unwrap();
    cloud.take_log();
    let mut state = reload(&state);
    run(&mk(2), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["fetch cred", r#"update vm {"size":2,"token":"tok-refetched-1"}"#]);
}

#[tokio::test]
async fn failed_create_leaves_consistent_state_and_resumes() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])))
            .root_node(NodeDef::new("vm", "thing", Expr::map([("net", Expr::strong("net", "id"))])));
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    cloud.fail_once("create vm");
    let (r, events) = run_collect(&mk("b"), &mut state, &reg).await;
    let err = r.unwrap_err();
    assert!(matches!(err, ApplyError::Op { action: Op::Create, .. }), "{err}");
    let net = state.node(&"net".into()).unwrap();
    assert_eq!(net.current.as_ref().unwrap().outputs["id"], json!("net-3"));
    assert_eq!(net.previous.len(), 1);
    let vm = state.node(&"vm".into()).unwrap();
    assert_eq!(vm.current.as_ref().unwrap().outputs["id"], json!("vm-2"));
    assert!(vm.previous.is_empty());
    assert!(events.iter().any(|e| matches!(e, Event::Restored { node, .. } if node.to_string() == "vm")));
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

struct Fanout {
    net: Option<NodeId>,
}

impl Expand for Fanout {
    const TYPE_ID: &'static str = "fanout";
    type Inputs = FanoutInputs;
    type Outputs = FanoutOutputs;

    async fn expand(
        &self,
        _ctx: &OpContext,
        inputs: FanoutInputs,
    ) -> Result<(Graph, Field<FanoutOutputs>), OpError> {
        let mut g = Graph::new();
        let mut ids = std::collections::BTreeMap::new();
        for name in &inputs.names {
            let mut def = NodeDef::new(name.as_str(), "thing", Expr::map([("size", Expr::lit(inputs.size))]));
            if let Some(net) = &self.net {
                def = def.input::<String>("net", Field::strong(net.clone(), "id"));
            }
            g.add_root(def);
            ids.insert(name.clone(), Field::<String>::strong(name.as_str(), "id"));
        }
        return Ok((g, Field::record().field("ids", Field::<String>::map(ids)).finish()));
    }
}
struct Grid;

impl Expand for Grid {
    const TYPE_ID: &'static str = "grid";
    type Inputs = GridInputs;
    type Outputs = GridOutputs;

    async fn expand(&self, _ctx: &OpContext, inputs: GridInputs) -> Result<(Graph, Field<GridOutputs>), OpError> {
        let mut g = Graph::new();
        let mut rows = std::collections::BTreeMap::new();
        for row in &inputs.rows {
            let refs = Fanout::build(&mut g, row.as_str(), FanoutFields {
                names: Field::list(inputs.cols.iter().map(|c| Field::<String>::lit(c))),
                size: 1.into(),
            });
            rows.insert(row.clone(), refs.all());
        }
        return Ok((g, Field::record().field("rows", Field::<FanoutOutputs>::map(rows)).finish()));
    }
}

#[tokio::test]
async fn in_place_update_does_not_hold_under_delete_before_create() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])).delete_before_create())
            .root_node(NodeDef::new("vm", "thing", Expr::map([("size", Expr::strong("net", "id"))])));
    };
    run(&mk("a"), &mut state, &reg).await.unwrap();
    cloud.take_log();
    run(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec!["delete net-1", r#"create net {"image":"b"}"#, r#"update vm {"size":"net-3"}"#]);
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
                "vm",
                "thing",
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
async fn overriding_policy_to_update_is_rejected() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let g = Graph::new().root_node(thing("vm").policy("size", ChangePolicy::Update));
    let err = run(&g, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err}");
}

fn pool(names: &[&str], size: i64) -> Graph {
    let mut g = Graph::new();
    let refs = Fanout::build(&mut g, "pool", FanoutFields {
        names: Field::list(names.iter().map(|n| Field::<String>::lit(n))),
        size: size.into(),
    });
    g.add_root(
        NodeDef::new(
            "lb",
            "thing",
            Expr::default(),
        ).input::<std::collections::BTreeMap<String, String>>("members", refs.ids().all()),
    );
    return g;
}

#[tokio::test]
async fn reference_cycles_are_rejected_before_anything_runs() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let graph =
        Graph::new()
            .root_node(NodeDef::new("a", "thing", Expr::map([("x", Expr::strong("b", "id"))])))
            .root_node(NodeDef::new("b", "thing", Expr::map([("x", Expr::weak("a", "id"))])));
    let err = run(&graph, &mut State::new(), &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::ReferenceCycle(_)), "{err}");
    assert!(cloud.take_log().is_empty());
    assert!(cloud.take_plans().is_empty());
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
        forgotten: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec!["delete b-2"]);
}

#[tokio::test]
async fn replacing_a_held_instance_replaces_holders_and_orders_deletes() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])))
            .root_node(
                NodeDef::new(
                    "vm",
                    "thing",
                    Expr::map([("net", Expr::strong("net", "id"))]),
                ).create_before_delete(),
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
                    id.as_str(),
                    "thing",
                    Expr::map([("image", Expr::lit(image))]),
                ).create_before_delete();
            if i > 0 {
                n = n.after(EventRef::PreviousDelete(format!("a{}", i - 1).into()));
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
            .node(NodeDef::new("cred", "cred", Expr::map([("scope", Expr::lit("x"))])))
            .root_node(
                NodeDef::new(
                    "vm",
                    "thing",
                    Expr::map([("token", Expr::weak("cred", "token")), ("size", Expr::lit(1))]),
                )
                    .policy("token", ChangePolicy::Inert)
                    .sensitive("size")
                    .delete_after(EventRef::Delete("cred".into())),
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
            .node(NodeDef::new("cred", "cred", Expr::map([("scope", Expr::lit("gke"))])).descriptor("gke token"))
            .root_node(
                NodeDef::new("vm", "thing", Expr::map([("token", Expr::weak("cred", "token"))]))
                    .policy("token", ChangePolicy::Inert)
                    .delete_params(Expr::map([("token", Expr::weak("cred", "token"))])),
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
    assert!(events.iter().any(|e| matches!(e, Event::Demanded { node, .. } if node.to_string() == "cred")));
    let cred = state.node(&"cred".into()).unwrap();
    assert!(cred.current.is_none());
    assert_eq!(cred.last_inputs, Some(json!({
        "scope": "gke"
    }).into()));
    let text = serde_json::to_string(&state.to_json()).unwrap();
    assert!(!text.contains("tok-"), "{text}");
    assert!(state.current(&"vm".into()).unwrap().inputs["token"].expired().is_some());
    let created_vm = events.iter().find_map(|e| match e {
        Event::Created { node, inputs, .. } if node.to_string() == "vm" => Some(inputs.clone()),
        _ => None,
    }).unwrap();
    assert_eq!(created_vm, json!({
        "token": "<redacted>"
    }));
    let mut state = reload(&state);
    assert_eq!(run(&graph, &mut state, &reg).await.unwrap(), Report::default());
    assert!(cloud.take_log().is_empty());
    let empty = Graph::new();
    let report = run(&empty, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 2,
        forgotten: 2,
        ..Default::default()
    });
    assert_eq!(
        cloud.take_log(),
        vec![r#"create cred {"scope":"gke"}"#, r#"delete vm-2 {"token":"tok-3-0"}"#, "delete cred-3"]
    );
    assert!(state.nodes.is_empty());
}

fn thing(id: &str) -> NodeDef {
    return NodeDef::new(id, "thing", Expr::map([("size", Expr::lit(1))]));
}

#[tokio::test]
async fn unwanted_but_defined_nodes_are_not_created() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let graph = Graph::new().node(thing("orphan")).root_node(thing("vm"));
    run(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(cloud.take_log(), vec![r#"create vm {"size":1}"#]);
    assert!(state.node(&"orphan".into()).is_none());
}

#[tokio::test]
async fn update_policy_on_reference_updates_instead_of_replacing() {
    let cloud = Cloud::new();
    let reg = registry(&cloud);
    let mut state = State::new();
    let mk = |image: &str| {
        return Graph::new()
            .node(NodeDef::new("net", "thing", Expr::map([("image", Expr::lit(image))])))
            .root_node(NodeDef::new("vm", "thing", Expr::map([("size", Expr::strong("net", "id"))])));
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
            NodeDef::new("vm", "thing", Expr::map([("size", Expr::lit(1)), ("image", Expr::lit("a"))])),
        );
    run(&g1, &mut state, &reg).await.unwrap();
    cloud.take_log();
    let g2 =
        Graph
        ::new().root_node(
            NodeDef::new("vm", "thing", Expr::map([("size", Expr::lit(2)), ("image", Expr::lit("a"))])),
        );
    let report = run(&g2, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(cloud.take_log(), vec![r#"update vm {"image":"a","size":2}"#]);
    assert_eq!(state.current(&"vm".into()).unwrap().outputs["id"], json!("vm-1"));
    let g3 =
        Graph
        ::new().root_node(
            NodeDef::new("vm", "thing", Expr::map([("size", Expr::lit(2)), ("image", Expr::lit("b"))])),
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
    let ns = state.node(&"vm".into()).unwrap();
    assert!(ns.previous.is_empty());
    assert_eq!(ns.current.as_ref().unwrap().outputs["id"], json!("vm-2"));
}
