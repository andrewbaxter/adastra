use {
    adastra::*,
    exterra_adastra_testgen::fake::{
        fake_db_instance::{
            FakeDbInstance,
            FakeDbInstanceInputsUsersInputFields,
            FakeDbInstanceOutputs,
            FakeDbInstanceProviderFields,
            FakeDbInstanceRefs,
        },
        null_resource::{
            NullResource,
            NullResourceProviderFields,
        },
    },
};

#[test]
fn generated_builders_produce_node_defs() {
    let provider = FakeDbInstanceProviderFields {
        region: "eu".into(),
        token: Field::strong(NodeId::new("cred"), "token"),
    };
    let db =
        FakeDbInstance::new(NodeId::new("db"), "main database", provider.clone())
            .name("main")
            .type_("postgres")
            .password(Field::<Option<String>>::strong(NodeId::new("pw"), "value").inert())
            .users(Field::list([FakeDbInstanceInputsUsersInputFields {
                login: "admin".into(),
                secret: "x".into(),
            }]))
            .with(|d| d.policy("name", ChangePolicy::Replace));
    assert_eq!(FakeDbInstance::TYPE_ID, "exterra:fake:fake_db_instance");
    let def: NodeDef = db.clone().into();
    let mut graph = Graph::new();
    let outputs = db.build(&mut graph);
    assert_eq!(graph.root, vec![NodeId::new("db")]);
    assert_eq!(graph.nodes, vec![def.clone()]);
    assert_eq!(def.id, NodeId::new("db"));
    assert_eq!(def.type_id, TypeId::new("exterra:fake:fake_db_instance"));
    assert_eq!(def.descriptor, "main database");
    let Expr::Map(m) = &def.inputs else {
        panic!()
    };
    assert_eq!(
        m["provider"],
        Expr::map([("region", Expr::lit("eu")), ("token", Expr::strong(NodeId::new("cred"), "token"))])
    );
    assert_eq!(m["name"], Expr::lit("main"));
    assert_eq!(m["type"], Expr::lit("postgres"));
    assert_eq!(m["password"], Expr::strong(NodeId::new("pw"), "value"));
    assert_eq!(m["users"], Expr::list(vec![Expr::map([("login", Expr::lit("admin")), ("secret", Expr::lit("x"))])]));
    assert_eq!(def.inputs.strong_ref_nodes().len(), 2);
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
    assert_eq!(outputs.clone().weak().id().expr, Expr::weak(NodeId::new("db"), "id"));
    let login = Path::from("users").index(0).key("login");
    assert_eq!(outputs.users().get(0).login().expr, Expr::strong(NodeId::new("db"), login.clone()));
    assert_eq!(
        outputs.users().get(0).secret().expr,
        Expr::strong(NodeId::new("db"), Path::from("users").index(0).key("secret"))
    );
    assert_eq!(outputs.users().all().expr, Expr::strong(NodeId::new("db"), "users"));
    assert_eq!(outputs.labels().get("env").expr, Expr::strong(NodeId::new("db"), Path::from("labels").key("env")));
    assert_eq!(
        FakeDbInstanceRefs::of(NodeId::new("db")).at::<String>(login.clone()).expr,
        Expr::strong(NodeId::new("db"), login)
    );
    assert_eq!(outputs.generation().expr, Expr::generation(NodeId::new("db")));
    let whole: Field<FakeDbInstanceOutputs> = outputs.all();
    assert_eq!(whole.expr, Expr::strong(NodeId::new("db"), Path::root()));
    let n: NodeDef =
        NullResource::new(NodeId::new("n"), "trigger holder", NullResourceProviderFields {})
            .triggers(Field::map([("a", "1")]))
            .into();
    assert_eq!(n.type_id, TypeId::new("exterra:fake:null_resource"));
    assert_eq!(n.inputs, Expr::map([("provider", Expr::default()), ("triggers", Expr::map([("a", Expr::lit("1"))]))]));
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
    assert_eq!(m["provider"], Expr::map([("region", Expr::lit("eu"))]));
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
                ("provider", Expr::default()),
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
