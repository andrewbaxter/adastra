use {
    adastra::*,
    adastra_exterra_testgen::fake::{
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
        token: Field::strong("cred", "token"),
    };
    let db =
        FakeDbInstance::new("db", provider.clone())
            .name("main")
            .type_("postgres")
            .password(Field::<Option<String>>::strong("pw", "value").inert())
            .users(Field::list([FakeDbInstanceInputsUsersInputFields {
                login: "admin".into(),
                secret: "x".into(),
            }]))
            .with(|d| d.descriptor("main database").policy("name", ChangePolicy::Replace));
    assert_eq!(FakeDbInstance::TYPE_ID, "exterra:test/fake:fake_db_instance");
    let def: NodeDef = db.clone().into();
    let mut graph = Graph::new();
    let outputs = db.build(&mut graph);
    assert_eq!(graph.root, vec![NodeId::from("db")]);
    assert_eq!(graph.nodes, vec![def.clone()]);
    assert_eq!(def.id, NodeId::from("db"));
    assert_eq!(def.type_id, TypeId::from("exterra:test/fake:fake_db_instance"));
    assert_eq!(def.descriptor, "main database");
    let Expr::Map(m) = &def.inputs else {
        panic!()
    };
    assert_eq!(m["provider"], Expr::map([("region", Expr::lit("eu")), ("token", Expr::strong("cred", "token"))]));
    assert_eq!(m["name"], Expr::lit("main"));
    assert_eq!(m["type"], Expr::lit("postgres"));
    assert_eq!(m["password"], Expr::strong("pw", "value"));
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
    assert_eq!(outputs.endpoint().expr, Expr::strong("db", "endpoint"));
    assert_eq!(outputs.clone().weak().id().expr, Expr::weak("db", "id"));
    let login = Path::from("users").index(0).key("login");
    assert_eq!(outputs.users().get(0).login().expr, Expr::strong("db", login.clone()));
    assert_eq!(outputs.users().get(0).secret().expr, Expr::strong("db", Path::from("users").index(0).key("secret")));
    assert_eq!(outputs.users().all().expr, Expr::strong("db", "users"));
    assert_eq!(outputs.labels().get("env").expr, Expr::strong("db", Path::from("labels").key("env")));
    assert_eq!(FakeDbInstanceRefs::of("db").at::<String>(login.clone()).expr, Expr::strong("db", login));
    assert_eq!(outputs.generation().expr, Expr::generation("db"));
    let whole: Field<FakeDbInstanceOutputs> = outputs.all();
    assert_eq!(whole.expr, Expr::strong("db", Path::root()));
    let n: NodeDef =
        NullResource::new("n", NullResourceProviderFields {}).triggers(Field::map([("a", "1")])).into();
    assert_eq!(n.type_id, TypeId::from("exterra:test/fake:null_resource"));
    assert_eq!(n.inputs, Expr::map([("provider", Expr::default()), ("triggers", Expr::map([("a", Expr::lit("1"))]))]));
}

#[test]
fn migrated_terraform_configuration_compiles_to_the_same_nodes() {
    let graph = adastra_exterra_testgen::migrated::graph();
    let ids: Vec<String> = graph.nodes.iter().map(|n| n.id.to_string()).collect();
    assert_eq!(ids, vec!["db", "n"]);
    assert_eq!(
        adastra_exterra_testgen::migrated::TERRAFORM_ADDRESSES,
        &[("db", "fake_db_instance.db"), ("n", "null_resource.n"),]
    );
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
    assert!(db.edges.contains(&Edge::new(EventRef::PreviousDelete("db".into()), EventRef::Node("db".into()))));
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
                            ("endpoint", Expr::strong("db", "endpoint")),
                            ("login", Expr::strong("db", Path::from("users").index(1).key("login")))
                        ],
                    )
                )
            ],
        )
    );
    assert_eq!(n.edges, vec![Edge::new(EventRef::Node("n".into()), EventRef::Node("db".into()))]);
}
