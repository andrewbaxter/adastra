use adastra::*;
use adastra_exterra_testgen::fake_db_instance::{
    FakeDbInstance,
    FakeDbInstanceOutputs,
};
use adastra_exterra_testgen::null_resource::NullResource;
use serde_json::json;

#[test]
fn generated_builders_produce_node_defs() {
    let provider = Expr::map([("region", Expr::lit("eu")), ("token", Expr::strong("cred", "token"))]);
    let db =
        FakeDbInstance::new("db", provider.clone())
            .name("main")
            .type_("postgres")
            .password(Expr::strong("pw", "value"))
            .users(Expr::list(vec![Expr::map([("login", Expr::lit("admin")), ("secret", Expr::lit("x"))])]))
            .with(|d| d.descriptor("main database").policy("name", ChangePolicy::Replace));
    assert_eq!(FakeDbInstance::TYPE_ID, "test:fake_db_instance");
    let outputs = db.outputs();
    let def: NodeDef = db.build();
    assert_eq!(def.id, NodeId::from("db"));
    assert_eq!(def.type_id, "test:fake_db_instance");
    assert_eq!(def.descriptor, "main database");
    let Expr::Map(m) = &def.inputs else {
        panic!()
    };
    assert_eq!(m["provider"], provider);
    assert_eq!(m["name"], Expr::lit("main"));
    assert_eq!(m["type"], Expr::lit("postgres"));
    assert_eq!(m["password"], Expr::strong("pw", "value"));
    assert_eq!(def.inputs.strong_ref_nodes().len(), 2);
    assert_eq!(outputs.endpoint(), Expr::strong("db", "endpoint"));
    assert_eq!(outputs.clone().weak().id(), Expr::weak("db", "id"));
    assert_eq!(FakeDbInstanceOutputs::of("db").at("users/0/login"), Expr::strong("db", "users/0/login"));
    let n: NodeDef = NullResource::new("n", Expr::lit(json!({ }))).triggers(Expr::lit(json!({
        "a": "1"
    }))).into();
    assert_eq!(n.type_id, "test:null_resource");
}
