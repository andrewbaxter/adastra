use {
    adastra::{
        ChangePolicy,
        Path,
    },
    crate::{
        codegen,
        schema::{
            ProviderSource,
            ResourceDescription,
            fields,
        },
    },
    serde_json::json,
};

#[test]
fn codegen_escapes_keywords_and_reserved_names() {
    let d = fixture("fake_db_instance");
    let code = codegen::emit(&d, None).unwrap();
    assert!(code.contains("pub struct FakeDbInstance {"));
    assert!(code.contains("pub const TYPE_ID: &'static str = \"exterra:test/fake:fake_db_instance\";"));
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
    let all = codegen::generate_all(&[fixture("null_resource"), d.clone()]).unwrap();
    assert!(all.contains("pub mod null_resource {"));
    assert!(all.contains("pub const TYPE_ID: &'static str = \"exterra:test/fake:null_resource\";"));
    assert!(!all.contains("FakeProvider"), "providers differ, so each module keeps its own");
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
    let shared = codegen::generate_all(&[d.clone(), replica.clone()]).unwrap();
    assert!(shared.contains("pub struct FakeProvider {"));
    assert!(shared.contains("pub struct FakeProviderFields {"));
    assert!(shared.contains("impl FakeProviderFields {"));
    assert!(shared.contains("pub fn new(region: impl Into<::adastra::Field<String>>) -> Self {"));
    assert!(shared.contains("            token: ::adastra::Field::null(),"));
    assert!(!shared.contains("FakeDbInstanceProvider "));
    assert!(shared.contains("provider: impl Into<::adastra::Field<super::FakeProvider>>"));
    assert!(
        shared.contains(
            "pub fn new(provider: impl Into<::adastra::Field<super::FakeProvider>>, name: impl Into<::adastra::Field<String>>) -> Self {"
        )
    );
    assert!(
        shared.contains("pub fn generation(&self) -> ::adastra::Field<i64> {"),
        "attributes shadow the Refs helpers"
    );
    assert!(shared.contains(&format!("    (\"fake_db_instance\", {:?}),", d.hash())));
    assert!(shared.contains(&format!("    (\"fake_db_replica\", {:?}),", replica.hash())));
    assert_ne!(d.hash(), replica.hash());
    assert!(shared.contains("    providers: &::std::path::Path,\n"));
    assert!(shared.contains("    host.register_generated(registry, providers, \"test/fake@0.0.0\", SCHEMAS).await"));
    let mut other = replica.clone();
    other.source = ProviderSource::new("test/other", "0.0.0").unwrap();
    let err = codegen::generate_all(&[d.clone(), other]).unwrap_err();
    assert!(err.0.contains("was described from"), "{err}");
    assert!(codegen::generate_all(&[]).is_err());
}

#[test]
fn fields_expose_flags_and_descriptions() {
    let d = fixture("fake_db_instance");
    let fs = fields(&d.params, "params").unwrap();
    let f = |n: &str| fs.iter().find(|f| f.name == n).unwrap();
    assert!(!f("name").optional);
    assert!(f("size_gb").optional && f("size_gb").computed);
    assert!(f("password").sensitive && f("password").write_only);
    assert_eq!(f("type").description, Some("Engine type; a Rust keyword as a field name."));
    assert!(fields(&d.provider, "provider").unwrap().iter().any(|f| f.name == "token" && f.sensitive));
}

fn fixture(name: &str) -> ResourceDescription {
    let text = std::fs::read_to_string(format!("{}/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    return serde_json::from_str(&text).unwrap();
}

#[test]
fn hash_covers_shape_and_flags_but_not_documentation() {
    let d = fixture("fake_db_instance");
    let text = serde_json::to_string(&d).unwrap();
    let mut reordered: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    for k in ["state", "params", "provider", "resource_type", "source"] {
        reordered.insert(k.to_string(), v[k].clone());
    }
    let again: ResourceDescription = serde_json::from_value(serde_json::Value::Object(reordered)).unwrap();
    assert_eq!(again.hash(), d.hash());
    let mut documented = serde_json::to_value(&d).unwrap();
    documented["state"]["record"]["fields"]["name"]["description"] = json!("changed");
    documented["params"]["record"]["description"] = json!("changed");
    documented["source"]["version"] = json!("9.9.9");
    let documented: ResourceDescription = serde_json::from_value(documented).unwrap();
    assert_eq!(documented.hash(), d.hash(), "documentation and version are not shape");
    let mut flagged = serde_json::to_value(&d).unwrap();
    flagged["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "string": {
            "metadata": {
                "sensitive": true
            }
        }
    });
    let flagged: ResourceDescription = serde_json::from_value(flagged).unwrap();
    assert_ne!(flagged.hash(), d.hash(), "a flag is shape");
    let mut retyped = serde_json::to_value(&d).unwrap();
    retyped["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "int": {
        }
    });
    let retyped: ResourceDescription = serde_json::from_value(retyped).unwrap();
    assert_ne!(retyped.hash(), d.hash());
    assert_eq!(d.type_id(), adastra::TypeId::from("exterra:test/fake:fake_db_instance"));
    let tofu = ProviderSource::new("registry.opentofu.org/hashicorp/google", "8.12.0").unwrap();
    assert_eq!(
        tofu.type_id("google_x"),
        adastra::TypeId::from("exterra:registry.opentofu.org/hashicorp/google:google_x")
    );
}

#[test]
fn malformed_and_unsupported_descriptions_are_errors() {
    let d = serde_json::to_value(fixture("fake_db_instance")).unwrap();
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
    assert!(codegen::emit(&not_record, None).unwrap_err().0.contains("not a record"));
    let mut union = d.clone();
    union["params"]["record"]["fields"]["name"]["maskoid"] = json!({
        "tagged_union": {
            "variants": {
            }
        }
    });
    let union: ResourceDescription = serde_json::from_value(union).unwrap();
    assert!(codegen::emit(&union, None).unwrap_err().0.contains("tagged_union shapes are not supported"));
    assert!(union.schema().is_err());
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
    let parsed = ProviderSource::parse("registry.opentofu.org/hashicorp/google@8.12.0").unwrap();
    assert_eq!(parsed, ProviderSource::new("registry.opentofu.org/hashicorp/google", "8.12.0").unwrap());
    assert_eq!(parsed.reference(), "registry.opentofu.org/hashicorp/google@8.12.0");
    assert_eq!(ProviderSource::parse("hashicorp/google@8.12.0").unwrap().reference(), "hashicorp/google@8.12.0");
    assert!(ProviderSource::parse("hashicorp/google").unwrap_err().0.contains("namespace/name@version"));
}

#[test]
fn schema_marks_sensitive_and_write_only_paths_including_nested_ones() {
    let d = fixture("fake_db_instance");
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
fn tuples_become_rust_tuples() {
    let mut d = serde_json::to_value(fixture("fake_db_instance")).unwrap();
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
    let code = codegen::emit(&d, None).unwrap();
    assert!(code.contains("    pub pair: Option<(String, i64, )>,"), "{code}");
    assert!(code.contains("pub fn pair(&self) -> ::adastra::Field<Option<(String, i64, )>> {"));
}
