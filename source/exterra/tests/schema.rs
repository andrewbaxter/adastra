use adastra::{
    ChangePolicy,
    Path,
};
use adastra_exterra::codegen;
use adastra_exterra::schema::{
    ProviderSource,
    ResourceDescription,
    fields,
};
use serde_json::json;

fn fixture(name: &str) -> ResourceDescription {
    let text = std::fs::read_to_string(format!("{}/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    return serde_json::from_str(&text).unwrap();
}

#[test]
fn schema_marks_sensitive_and_write_only_paths_including_nested_ones() {
    let d = fixture("fake_db");
    let s = d.schema().unwrap();
    assert_eq!(s.default_policy, ChangePolicy::Update);
    let no_over: Vec<adastra::FieldOverride> = Vec::new();
    assert!(s.input_sensitive(&Path::from(["provider", "token"]), &no_over));
    assert!(!s.input_sensitive(&Path::from(["provider", "region"]), &no_over));
    assert!(s.input_sensitive(&Path::from("password"), &no_over), "write-only is sensitive");
    assert!(s.input_sensitive(&Path::from("users").index(3).key("secret"), &no_over));
    assert!(!s.input_sensitive(&Path::from("users").index(3).key("login"), &no_over));
    assert!(s.output_sensitive(&Path::from("admin_password")));
    assert!(s.output_sensitive(&Path::from("users").index(0).key("secret")));
    assert!(s.output_sensitive(&Path::from("users")), "container holding a sensitive leaf");
    assert!(!s.output_sensitive(&Path::from("endpoint")));
    assert!(!s.has_expiring_outputs());
}

#[test]
fn fields_expose_flags_and_descriptions() {
    let d = fixture("fake_db");
    let fs = fields(&d.params, "params").unwrap();
    let f = |n: &str| fs.iter().find(|f| f.name == n).unwrap();
    assert!(!f("name").optional);
    assert!(f("size_gb").optional && f("size_gb").computed);
    assert!(f("password").sensitive && f("password").write_only);
    assert_eq!(f("type").description, Some("Engine type; a Rust keyword as a field name."));
    assert!(fields(&d.provider, "provider").unwrap().iter().any(|f| f.name == "token" && f.sensitive));
}

#[test]
fn codegen_escapes_keywords_and_reserved_names() {
    let d = fixture("fake_db");
    let code = codegen::generate(&d, "x:fake_db_instance", None).unwrap();
    assert!(code.contains("pub struct FakeDbInstance {"));
    assert!(code.contains("pub fn type_(self, value: impl Into<::adastra::Field<Option<String>>>) -> Self"));
    assert!(code.contains("pub fn name(self, value: impl Into<::adastra::Field<String>>) -> Self"));
    assert!(code.contains("/// Flags: optional, sensitive, write-only."));
    assert!(code.contains("pub struct FakeDbInstanceOutputs {"));
    assert!(code.contains("    #[serde(rename = \"type\")]\n    pub type_: Option<String>,"));
    assert!(
        code.contains(
            "pub fn type_(&self) -> ::adastra::Field<Option<String>> {\n        self.base.field::<Option<String>>(\"type\")"
        )
    );
    assert!(code.contains("pub fn users(&self) -> ::adastra::ListRef<FakeDbInstanceOutputsUsersOutput> {"));
    assert!(code.contains("pub fn labels(&self) -> ::adastra::MapRef<String> {"));
    assert!(code.contains("impl ::adastra::Referable for FakeDbInstanceOutputsUsersOutput {"));
    assert!(code.contains("pub struct FakeDbInstanceInputsUsersInputFields {"));
    assert!(code.contains("pub users: ::adastra::Field<Option<Vec<FakeDbInstanceInputsUsersInput>>>,"));
    assert!(
        code.contains(
            "        let path = prefix.clone().key(\"password\");\n        schema.inputs.push((path.clone(), ::adastra::InputAttrs { policy: None, sensitive: true }));\n        <Option<String> as ::adastra::Shape>::input_schema(&path, schema);"
        )
    );
    assert!(
        code.contains(
            "        let path = prefix.clone().key(\"admin_password\");\n        schema.outputs.push((path.clone(), ::adastra::OutputAttrs { expiring: false, sensitive: true }));"
        )
    );
    assert!(code.contains("            .field(\"type\", f.type_)"));
    assert!(code.contains("pub fn build(self, graph: &mut ::adastra::Graph) -> FakeDbInstanceRefs {"));
    assert!(!code.contains("outputs!"), "generated code is plain Rust");
    assert_eq!(
        code.matches("pub struct FakeDbInstanceOutputsUsersOutput {").count(),
        1,
        "nested records emitted once"
    );
    assert_eq!(codegen::ident("id", &["id"]), "id_");
    assert_eq!(codegen::ident("9lives", &[]), "_9lives");
    assert_eq!(codegen::camel("data.google_compute_image"), "DataGoogleComputeImage");
    let all = codegen::generate_all(&[fixture("null_resource"), d.clone()], "p", &source(), &json!({ })).unwrap();
    assert!(all.contains("pub mod null_resource {"));
    assert!(all.contains("pub const TYPE_ID: &'static str = \"p:null_resource\";"));
    assert!(!all.contains("PProvider"), "providers differ, so each module keeps its own");
    assert!(
        all.contains("#[derive(Clone, Debug, PartialEq, Default)]\n    pub struct NullResourceProviderFields {"),
        "no required fields"
    );
    let mut replica = d.clone();
    replica.resource_type = "fake_db_replica".to_string();
    let mut state = serde_json::to_value(&replica.state).unwrap();
    state["record"]["fields"]["generation"] = json!({
        "maskoid": {
            "int": {
            }
        }
    });
    replica.state = serde_json::from_value(state).unwrap();
    let shared = codegen::generate_all(&[d.clone(), replica.clone()], "test", &source(), &json!({ })).unwrap();
    assert!(shared.contains("pub struct TestProvider {"));
    assert!(shared.contains("pub struct TestProviderFields {"));
    assert!(shared.contains("impl TestProviderFields {"));
    assert!(shared.contains("pub fn new(region: impl Into<::adastra::Field<String>>) -> Self {"));
    assert!(shared.contains("            token: ::adastra::Field::null(),"));
    assert!(!shared.contains("FakeDbInstanceProvider "));
    assert!(shared.contains("provider: impl Into<::adastra::Field<super::TestProvider>>"));
    assert!(
        shared.contains(
            "pub fn new(provider: impl Into<::adastra::Field<super::TestProvider>>, name: impl Into<::adastra::Field<String>>) -> Self {"
        )
    );
    assert!(
        shared.contains("pub fn generation(&self) -> ::adastra::Field<i64> {"),
        "attributes shadow the Refs helpers"
    );
    assert!(shared.contains("        namespace: \"test\".to_string(),\n        name: \"fake\".to_string(),"));
    assert!(shared.contains(&format!("    (\"fake_db_instance\", {:?}),", d.hash())));
    assert!(shared.contains(&format!("    (\"fake_db_replica\", {:?}),", replica.hash())));
    assert_ne!(d.hash(), replica.hash());
    assert!(shared.contains("pub const DESCRIBE_CONFIG: &str = \"{}\";"));
    assert!(shared.contains("    register_with(host, registry, &provider().binary()?)"));
    assert!(shared.contains("    host.register_verified(registry, \"test\", binary, DESCRIBE_CONFIG, SCHEMAS)"));
}

fn source() -> ProviderSource {
    return ProviderSource::new("test/fake", "1.2.3").unwrap();
}

#[test]
fn hash_ignores_key_order_and_sees_any_change() {
    let d = fixture("fake_db");
    let text = serde_json::to_string(&d).unwrap();
    let mut reordered: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    for k in ["state", "params", "provider", "resource_type"] {
        reordered.insert(k.to_string(), v[k].clone());
    }
    let again: ResourceDescription = serde_json::from_value(serde_json::Value::Object(reordered)).unwrap();
    assert_eq!(again.hash(), d.hash());
    let mut changed = serde_json::to_value(&d).unwrap();
    changed["state"]["record"]["fields"]["name"]["description"] = json!("changed");
    let changed: ResourceDescription = serde_json::from_value(changed).unwrap();
    assert_ne!(changed.hash(), d.hash());
}

#[test]
fn malformed_and_unsupported_descriptions_are_errors() {
    let d = serde_json::to_value(fixture("fake_db")).unwrap();
    let mut unknown_kind = d.clone();
    unknown_kind["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "strng": {
        }
    });
    assert!(serde_json::from_value::<ResourceDescription>(unknown_kind).is_err());
    let mut extra_key = d.clone();
    extra_key["params"]["record"]["fieldz"] = json!({ });
    assert!(serde_json::from_value::<ResourceDescription>(extra_key).is_err());
    let mut bad_flag = d.clone();
    bad_flag["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "string": {
            "metadata": {
                "sensitive": "yes"
            }
        }
    });
    let bad_flag: ResourceDescription = serde_json::from_value(bad_flag).unwrap();
    assert!(bad_flag.schema().unwrap_err().0.contains("sensitive must be a boolean"));
    assert!(fields(&bad_flag.params, "params").is_err());
    let mut not_record = d.clone();
    not_record["state"] = json!({
        "string": {
        }
    });
    let not_record: ResourceDescription = serde_json::from_value(not_record).unwrap();
    assert!(codegen::generate(&not_record, "x:y", None).unwrap_err().0.contains("not a record"));
    let mut union = d.clone();
    union["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "tagged_union": {
            "variants": {
            }
        }
    });
    let union: ResourceDescription = serde_json::from_value(union).unwrap();
    assert!(codegen::generate(&union, "x:y", None).unwrap_err().0.contains("tagged_union shapes are not supported"));
    assert!(union.schema().is_err());
}

#[test]
fn tuples_become_rust_tuples() {
    let mut d = serde_json::to_value(fixture("fake_db")).unwrap();
    d["state"]["record"]["fields"]["pair"] = json!({
        "maskoid": {
            "option": {
                "element": {
                    "tuple": {
                        "elements":[{
                            "maskoid": {
                                "string": {
                                }
                            }
                        }, {
                            "maskoid": {
                                "int": {
                                }
                            }
                        }]
                    }
                }
            }
        }
    });
    let d: ResourceDescription = serde_json::from_value(d).unwrap();
    let code = codegen::generate(&d, "x:fake_db_instance", None).unwrap();
    assert!(code.contains("    pub pair: Option<(String, i64, )>,"), "{code}");
    assert!(code.contains("pub fn pair(&self) -> ::adastra::Field<Option<(String, i64, )>> {"));
}

#[test]
fn provider_sources_parse_strictly() {
    let s = ProviderSource::new("hashicorp/google", "8.12.0").unwrap();
    assert_eq!(s.registry, "registry.terraform.io");
    assert_eq!(
        ProviderSource::new("registry.opentofu.org/hashicorp/google", "8.12.0").unwrap().registry,
        "registry.opentofu.org"
    );
    assert!(ProviderSource::new("google", "8.12.0").is_err());
    assert!(ProviderSource::new("a/b/c/d", "1").is_err());
    assert!(ProviderSource::new("hashicorp/google", "").is_err());
}
