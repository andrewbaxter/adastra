use {
    adastra::*,
    exterra_adastra_testgen::fake::{
        BuildFakeDbInstance,
        BuildFakeDbInstanceInputsUsers,
        BuildFakeDbInstanceProvider,
        BuildNullResource,
        BuildNullResourceProvider,
        FakeDbInstance,
        FakeDbInstanceOutputs,
        FakeDbInstanceRef,
    },
    std::collections::BTreeMap,
};

#[test]
fn generated_builders_produce_node_defs() {
    let db =
        BuildFakeDbInstance {
            id: NodeId::new("db"),
            descriptor: "main database".into(),
            provider: BuildFakeDbInstanceProvider { region: "eu".into() }
                .build()
                .set_token(Field::<String>::strong(NodeId::new("cred"), "token"))
                .into(),
            name: "main".into(),
        }
            .build()
            .set_type("postgres")
            .set_password(Field::<Option<String>>::strong(NodeId::new("pw"), "value").inert().to_ephemeral())
            .set_users(
                Field::list([BuildFakeDbInstanceInputsUsers { login: "admin".into() }.build().set_secret("x")]),
            )
            .policy("name", ChangePolicy::Replace);
    assert_eq!(FakeDbInstance::TYPE_ID, "exterra:fake:fake_db_instance");
    let def: NodeDef = db.clone().into();
    let mut graph = Graph::new();
    let outputs = db.add(&mut graph);
    assert_eq!(graph.root, vec![NodeId::new("db")]);
    assert_eq!(graph.nodes, vec![def.clone()]);
    assert_eq!(def.id, NodeId::new("db"));
    assert_eq!(def.type_id, TypeId::new("exterra:fake:fake_db_instance"));
    assert_eq!(def.descriptor, "main database");
    let Expr::Map(m) = &def.inputs else {
        panic!()
    };
    assert!(!m.contains_key("provider"), "the provider configuration is not an input");
    assert_eq!(
        def.provider_config,
        Expr::map([("region", Expr::lit("eu")), ("token", Expr::strong(NodeId::new("cred"), "token"))])
    );
    assert_eq!(m["name"], Expr::lit("main"));
    assert_eq!(m["type"], Expr::lit("postgres"));
    assert_eq!(m["password"], Expr::strong(NodeId::new("pw"), "value"));
    assert_eq!(m["users"], Expr::list(vec![Expr::map([("login", Expr::lit("admin")), ("secret", Expr::lit("x"))])]));
    assert_eq!(def.inputs.strong_ref_nodes().len(), 1);
    assert_eq!(def.provider_config.strong_ref_nodes().len(), 1);
    assert_eq!(def.overrides, vec![FieldOverride {
        path: Pattern::from("password"),
        policy: Some(ChangePolicy::Inert),
        sensitive: None,
    }, FieldOverride {
        path: Pattern::from("name"),
        policy: Some(ChangePolicy::Replace),
        sensitive: None,
    }]);
    assert_eq!(outputs.endpoint().expr, Expr::strong(NodeId::new("db"), "endpoint"));
    assert_eq!(outputs.id().weak().expr, Expr::weak(NodeId::new("db"), "id"));
    let endpoint: Field<String> = outputs.endpoint();
    let size: Field<i64> = outputs.size_gb();
    assert_eq!(
        (endpoint.expr, size.expr),
        (Expr::strong(NodeId::new("db"), "endpoint"), Expr::strong(NodeId::new("db"), "size_gb")),
        "computed attributes are always set after apply, so they are not optional"
    );
    let login = Path::from("users").index(0).key("login");
    assert_eq!(
        outputs.users().get(0).login().expr,
        Expr::strong(NodeId::new("db"), login),
        "a list block is always in state, so it can be navigated"
    );
    let labels: Field<Option<BTreeMap<String, String>>> = outputs.labels();
    assert_eq!(labels.expr, Expr::strong(NodeId::new("db"), "labels"));
    assert_eq!(FakeDbInstanceRef::of(NodeId::new("db")), outputs);
    let whole: Field<FakeDbInstanceOutputs> = outputs.into();
    assert_eq!(whole.expr, Expr::strong(NodeId::new("db"), Path::root()));
    let n: NodeDef = BuildNullResource {
        id: NodeId::new("n"),
        descriptor: "trigger holder".into(),
        provider: BuildNullResourceProvider {}.build().into(),
    }.build().set_triggers(Field::map([("a", "1")])).into();
    assert_eq!(n.type_id, TypeId::new("exterra:fake:null_resource"));
    assert_eq!(n.inputs, Expr::map([("triggers", Expr::map([("a", Expr::lit("1"))]))]));
    assert_eq!(n.provider_config, Expr::default());
}

#[test]
fn migrated_terraform_configuration_compiles_to_the_same_nodes() {
    let graph = exterra_adastra_testgen::migrated::graph();
    let addresses = exterra_adastra_testgen::migrated::terraform_addresses();
    let ids: Vec<NodeId> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    assert_eq!(ids, addresses.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
    assert_eq!(addresses.iter().map(|(_, a)| *a).collect::<Vec<_>>(), vec!["fake_db_instance.db", "null_resource.n"]);
    assert!(ids.iter().all(|id| id.segments().len() == 1 && id.to_string().len() == 36), "{ids:?}");
    let db = &graph.nodes[0];
    let Expr::Map(m) = &db.inputs else {
        panic!()
    };
    assert_eq!(db.provider_config, Expr::map([("region", Expr::lit("eu"))]));
    assert_eq!(m["name"], Expr::lit("main"));
    assert_eq!(m["size_gb"], Expr::lit(10));
    assert_eq!(
        m["users"],
        Expr::list(
            vec![
                Expr::map([("login", Expr::lit("admin"))]),
                Expr::map([("login", Expr::lit("main")), ("secret", Expr::lit("x"))])
            ],
        )
    );
    assert!(db.edges.contains(&Edge::new(EventRef::PreviousDelete(db.id.clone()), EventRef::Node(db.id.clone()))));
    assert!(db.overrides.iter().any(|o| o.path == Pattern::from("labels") && o.policy == Some(ChangePolicy::Inert)));
    let n = &graph.nodes[1];
    assert_eq!(
        n.inputs,
        Expr::map(
            [
                (
                    "triggers",
                    Expr::map(
                        [
                            ("endpoint", Expr::strong(db.id.clone(), "endpoint")),
                            ("login", Expr::strong(db.id.clone(), Path::from("users").index(1).key("login")))
                        ],
                    )
                )
            ],
        )
    );
    assert_eq!(n.edges, vec![Edge::new(EventRef::Node(n.id.clone()), EventRef::Node(db.id.clone()))]);
}
