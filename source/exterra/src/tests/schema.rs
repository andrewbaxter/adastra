use {
    adastra::{
        ChangePolicy,
        Path,
    },
    crate::{
        codegen,
        fixtures::{
            Described,
            Fields,
            ResourceDescription,
            generate_all,
        },
        schema::{
            DATA_PREFIX,
            EPHEMERAL_PREFIX,
            ProviderSource,
            Toward,
            fields,
            from_terraform,
            terraform_path,
            to_terraform,
        },
    },
    serde_json::json,
};

#[test]
fn codegen_escapes_keywords_and_reserved_names() {
    let d = fixture("fake_db_instance");
    let code = crate::codegen::render_all(crate::codegen::emit(&d, None).unwrap()).unwrap();
    assert!(code.contains("pub struct BuildFakeDbInstance {"));
    assert!(code.contains("    pub id: ::adastra::NodeId,"));
    assert!(code.contains("    pub provider: ::adastra::Field<FakeDbInstanceProvider>,"));
    assert!(code.contains("    pub name: ::adastra::Field<String>,\n"), "{code}");
    assert!(!code.contains("pub labels: ::adastra::Field"), "only required inputs are build fields");
    assert!(code.contains(".input::<String>(\"name\", self.name)"));
    assert!(code.contains("pub struct FakeDbInstance {"));
    assert!(code.contains("pub const TYPE_ID: &'static str = \"exterra:fake:fake_db_instance\";"));
    assert!(code.contains("pub fn set_type(self, value: impl Into<::adastra::Field<Option<String>>>) -> Self"));
    assert!(code.contains("/// Flags: optional, sensitive, write-only."), "{code}");
    assert!(code.contains("pub struct FakeDbInstanceOutputs {"));
    assert!(code.contains("    #[serde(rename = \"type\")]\n    pub type_: Option<String>,"));
    assert!(
        code.contains(
            "pub fn type_(&self) -> ::adastra::Field<Option<String>> {\n        self.base.field::<Option<String>>(\"type\")"
        )
    );
    assert!(
        code.contains("pub fn users(&self) -> ::adastra::ListRef<FakeDbInstanceOutputsUsers> {"),
        "a list block is always in state: {code}"
    );
    assert!(
        code.contains("self.base.field::<Option<::std::collections::BTreeMap<String, String>>>(\"labels\")"),
        "{code}"
    );
    assert!(
        code.contains("pub fn endpoint(&self) -> ::adastra::Field<String> {"),
        "computed-only is always set: {code}"
    );
    assert!(
        code.contains("pub fn size_gb(&self) -> ::adastra::Field<i64> {"),
        "optional and computed is always set: {code}"
    );
    assert!(code.contains("impl ::adastra::Referable for FakeDbInstanceOutputsUsers {"));
    assert!(code.contains("pub struct BuildFakeDbInstanceInputsUsers {\n    pub login: ::adastra::Field<String>,\n}"));
    assert!(code.contains("pub fn set_secret(self, value: impl Into<::adastra::Field<Option<String>>>) -> Self"));
    assert!(code.contains("pub fn set_users("), "{code}");
    assert!(code.contains("value: impl Into<::adastra::Field<Option<Vec<FakeDbInstanceInputsUsers>>>>,"), "{code}");
    assert!(
        has(
            &code,
            "let path = prefix.clone().key(\"admin_password\"); schema.outputs.push((path.clone(), ::adastra::OutputAttrs { ephemeral: false, sensitive: true }));",
        ),
        "{code}"
    );
    assert!(code.contains("pub fn add(self, graph: &mut ::adastra::Graph) -> FakeDbInstanceRef {"));
    assert!(!code.contains("pub fn with("), "no escape hatch");
    assert!(!code.contains("pub fn new("), "struct literals, not constructors");
    assert!(!code.contains("outputs!"), "generated code is plain Rust");
    assert_eq!(code.matches("pub struct FakeDbInstanceOutputsUsers {").count(), 1, "nested records emitted once");
    assert_eq!(codegen::ident("id", &["id"]), "id_");
    assert_eq!(codegen::ident("9lives", &[]), "_9lives");
    assert_eq!(codegen::camel("data.google_compute_image"), "DataGoogleComputeImage");
    let all = generate_plain(&[fixture("null_resource"), d.clone()]).unwrap();
    assert!(!all.contains("pub mod "), "no per-type modules");
    assert!(all.contains("pub const TYPE_ID: &'static str = \"exterra:fake:null_resource\";"));
    assert!(!all.contains("FakeProvider"), "providers differ, so each type keeps its own");
    assert!(all.contains("pub struct BuildNullResourceProvider {}"), "no required fields: {all}");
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
    let shared = generate_plain(&[d.clone(), replica.clone()]).unwrap();
    assert!(shared.contains("pub struct FakeProvider {"));
    assert!(shared.contains("pub struct BuildFakeProvider {\n    pub region: ::adastra::Field<String>,\n}"));
    assert!(shared.contains("impl FakeProviderInput {"));
    assert!(!shared.contains("FakeDbInstanceProvider "));
    assert!(shared.contains("    pub provider: ::adastra::Field<FakeProvider>,"));
    assert!(
        shared.contains("pub fn generation(&self) -> ::adastra::Field<i64> {"),
        "an attribute named like a trait helper"
    );
    assert!(has(&shared, &format!("(\"fake_db_instance\", {:?})", d.hash())), "{shared}");
    assert!(has(&shared, &format!("(\"fake_db_replica\", {:?})", replica.hash())), "{shared}");
    assert_ne!(d.hash(), replica.hash());
    assert!(shared.contains("    binary: &::std::path::Path,\n"));
    assert!(shared.contains("    host.register_generated(registry, binary, \"fake\", SCHEMAS).await"));
    let mut other = replica.clone();
    other.provider_name = "other".to_string();
    let err = generate_plain(&[d.clone(), other]).unwrap_err();
    assert!(err.0.contains("is from provider other"), "{err}");
    assert!(generate_plain(&[]).is_err());
}

#[test]
fn ephemeral_resources_have_only_ephemeral_outputs() {
    let d = ResourceDescription {
        resource_type: format!("{EPHEMERAL_PREFIX}fake_db_instance"),
        ..fixture("fake_db_instance")
    };
    let s = d.schema().unwrap();
    let ephemeral: Vec<String> =
        s.outputs.iter().filter(|(_, a)| a.ephemeral).map(|(p, _)| p.to_string()).collect();
    for f in fields(&d.state, "state").unwrap() {
        assert!(ephemeral.contains(&f.name.to_string()), "{} is ephemeral: {ephemeral:?}", f.name);
    }
    let code = crate::codegen::render_all(crate::codegen::emit(&d, None).unwrap()).unwrap();
    assert!(code.contains("pub endpoint: ::adastra::Ephemeral<String>,"), "{code}");
    assert!(code.contains("pub fn endpoint(&self) -> ::adastra::Field<::adastra::Ephemeral<String>> {"), "{code}");
}

#[test]
fn excluded_fields_are_left_out_of_generated_code() {
    let d = fixture("fake_db_instance");
    let full = generate_plain(&[d.clone()]).unwrap();
    assert!(full.contains("pub fn set_secret("), "{full}");
    assert!(full.contains("pub fn set_labels("), "{full}");
    assert!(full.contains("pub fn set_token("), "{full}");
    let code = trimmed(&d, Fields {
        exclude: &["token"],
        ..Default::default()
    }, Fields {
        exclude: &["users.secret", "labels"],
        ..Default::default()
    }).unwrap();
    assert!(!code.contains("pub fn set_secret("), "nested optional input excluded: {code}");
    assert!(!code.contains("pub secret:"), "nested output excluded too: {code}");
    assert!(code.contains("pub login: ::adastra::Field<String>"), "required sibling stays: {code}");
    assert!(!code.contains("pub fn set_labels("), "{code}");
    assert!(!code.contains("pub fn labels(&self)"), "output reference excluded: {code}");
    assert!(!code.contains("pub fn set_token("), "provider field excluded: {code}");
    assert!(code.contains("pub fn set_type("), "other fields stay: {code}");
    assert!(has(&code, &format!("(\"fake_db_instance\", {:?})", d.hash())), "hash is of the full schema: {code}");
    let only_output = trimmed(&d, Fields::default(), Fields {
        exclude: &["endpoint"],
        ..Default::default()
    }).unwrap();
    assert!(!only_output.contains("pub fn endpoint(&self)"), "{only_output}");
    let err = |provider: &[&str], fields: &[&str]| {
        return trimmed(&d, Fields {
            exclude: provider,
            ..Default::default()
        }, Fields {
            exclude: fields,
            ..Default::default()
        }).unwrap_err().0;
    };
    assert!(err(&[], &["name"]).contains("required input"));
    assert!(err(&[], &["users.login"]).contains("required input"));
    assert!(err(&["region"], &[]).contains("required input"));
    assert!(err(&[], &["nope"]).contains("fake_db_instance.nope does not exist"));
    assert!(err(&[], &["labels.x"]).contains("does not exist"));
    assert!(err(&["nope"], &[]).contains("does not exist"));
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

fn generate_plain(descs: &[ResourceDescription]) -> Result<String, crate::schema::SchemaError> {
    let descs: Vec<Described> = descs.iter().map(|d| Described {
        desc: d.clone(),
        fields: Fields::default(),
    }).collect();
    return generate_all(&descs, Fields::default());
}

fn has(code: &str, expected: &str) -> bool {
    fn flat(s: &str) -> String {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        return s.replace(",)", ")").replace(",]", "]").replace(",}", "}").replace(",>", ">");
    }

    return flat(code).contains(&flat(expected));
}

#[test]
fn hash_covers_shape_and_flags_but_not_documentation() {
    let d = fixture("fake_db_instance");
    let text = serde_json::to_string(&d).unwrap();
    let mut reordered: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    for k in ["state", "params", "provider", "resource_type", "provider_name"] {
        reordered.insert(k.to_string(), v[k].clone());
    }
    let again: ResourceDescription = serde_json::from_value(serde_json::Value::Object(reordered)).unwrap();
    assert_eq!(again.hash(), d.hash());
    let mut documented = serde_json::to_value(&d).unwrap();
    documented["state"]["record"]["fields"]["name"]["description"] = json!("changed");
    documented["params"]["record"]["description"] = json!("changed");
    let documented: ResourceDescription = serde_json::from_value(documented).unwrap();
    assert_eq!(documented.hash(), d.hash(), "documentation is not shape");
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
    assert_eq!(d.type_id(), adastra::TypeId::new("exterra:fake:fake_db_instance"));
}

#[test]
fn included_fields_are_the_only_optional_ones_generated() {
    let d = fixture("fake_db_instance");
    let code = trimmed(&d, Fields {
        include: Some(&[]),
        ..Default::default()
    }, Fields {
        include: Some(&["users.secret", "endpoint"]),
        ..Default::default()
    }).unwrap();
    assert!(code.contains("pub region: ::adastra::Field<String>"), "required provider field stays: {code}");
    assert!(!code.contains("pub fn set_token("), "{code}");
    assert!(code.contains("pub name: ::adastra::Field<String>"), "required input stays: {code}");
    assert!(code.contains("pub fn name(&self)"), "required input's output stays: {code}");
    assert!(code.contains("pub fn set_secret("), "{code}");
    assert!(code.contains("pub login: ::adastra::Field<String>"), "required field of an included block stays: {code}");
    assert!(code.contains("pub fn endpoint(&self)"), "{code}");
    assert!(!code.contains("pub fn set_labels("), "{code}");
    assert!(!code.contains("pub fn labels(&self)"), "{code}");
    assert!(!code.contains("pub fn set_type("), "{code}");
    assert!(!code.contains("pub fn admin_password(&self)"), "output-only fields need including too: {code}");
    let whole = trimmed(&d, Fields::default(), Fields {
        include: Some(&["users"]),
        exclude: &["users.secret"],
    }).unwrap();
    assert!(whole.contains("pub fn set_users("), "{whole}");
    assert!(!whole.contains("pub fn set_secret("), "exclude applies after include: {whole}");
    assert!(whole.contains("pub fn set_token("), "provider untouched without include: {whole}");
    let err = trimmed(&d, Fields::default(), Fields {
        include: Some(&["users.nope"]),
        ..Default::default()
    }).unwrap_err().0;
    assert!(err.contains("included field fake_db_instance.users.nope does not exist"), "{err}");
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
    assert!(
        s.inputs.iter().any(|(p, a)| *p == adastra::Pattern::from("password") && a.policy == Some(ChangePolicy::Update))
    );
    assert!(!s.inputs.iter().any(|(p, _)| *p == adastra::Pattern::from("provider")), "the provider is not an input");
    assert_eq!(s.sensitive_provider_config, vec![adastra::Pattern::from("token")]);
    let no_over: Vec<adastra::FieldOverride> = Vec::new();
    assert!(s.input_sensitive(&Path::from("password"), &no_over), "marked sensitive");
    let ephemeral: Vec<&adastra::Pattern> =
        s.inputs.iter().filter(|(_, a)| a.ephemeral).map(|(p, _)| p).collect();
    assert_eq!(ephemeral, vec![&adastra::Pattern::from("password")], "write-only is ephemeral");
    assert!(s.input_sensitive(&Path::from("users").index(3).key("secret"), &no_over));
    assert!(!s.input_sensitive(&Path::from("users").index(3).key("login"), &no_over));
    assert!(s.output_sensitive(&Path::from("admin_password")));
    assert!(s.output_sensitive(&Path::from("users").index(0).key("secret")));
    assert!(s.output_sensitive(&Path::from("users")), "container holding a sensitive leaf");
    assert!(!s.output_sensitive(&Path::from("endpoint")));
    assert!(!s.has_ephemeral_outputs());
    let mut write_only = serde_json::to_value(&d).unwrap();
    write_only["params"]["record"]["fields"]["password"]["maskoid"]["option"]["metadata"] = json!({
        "write_only": true
    });
    let write_only: ResourceDescription = serde_json::from_value(write_only).unwrap();
    assert!(
        !write_only.schema().unwrap().input_sensitive(&Path::from("password"), &no_over),
        "write-only alone is not sensitive"
    );
    let data = ResourceDescription {
        resource_type: format!("{DATA_PREFIX}fake_db_instance"),
        ..d
    };
    let s = data.schema().unwrap();
    assert!(!s.has_ephemeral_outputs(), "data sources store their outputs like any resource");
    assert!(
        !s.inputs.iter().any(|(_, a)| a.policy == Some(ChangePolicy::Replace)),
        "a changed argument is read again, not replaced: {:?}",
        s.inputs
    );
}

#[test]
fn sets_are_unordered_and_not_indexed() {
    let mut d = serde_json::to_value(fixture("fake_db_instance")).unwrap();
    let zones = json!({
        "maskoid": {
            "option": {
                "element": {
                    "set": {
                        "element": {
                            "string": {
                            }
                        }
                    }
                }
            }
        }
    });
    d["params"]["record"]["fields"]["zones"] = zones.clone();
    d["state"]["record"]["fields"]["zones"] = zones;
    let d: ResourceDescription = serde_json::from_value(d).unwrap();
    let s = d.schema().unwrap();
    assert!(s.inputs.iter().any(|(p, a)| *p == adastra::Pattern::from("zones") && a.unordered), "{:?}", s.inputs);
    let code = crate::codegen::render_all(crate::codegen::emit(&d, None).unwrap()).unwrap();
    assert!(code.contains("pub zones: Option<::adastra::Set<String>>,"), "{code}");
    assert!(code.contains("pub fn zones(&self) -> ::adastra::Field<Option<::adastra::Set<String>>> {"), "{code}");
}

#[test]
fn single_blocks_are_records_here_and_lists_for_terraform() {
    let mut d = serde_json::to_value(fixture("fake_db_instance")).unwrap();

    enum Shape {
        Emptyable,
        Nullable,
        Required,
    }

    let block = |shape: Shape| {
        let mut list = json!({
            "list": {
                "element": {
                    "record": {
                        "fields": {
                            "size": {
                                "maskoid": {
                                    "int": {
                                    }
                                }
                            }
                        }
                    }
                },
                "metadata": {
                    "max_items": 1,
                    "min_items": 1
                }
            }
        });
        match shape {
            Shape::Required => { },
            Shape::Nullable => {
                list["list"].as_object_mut().unwrap().remove("metadata");
                list = json!({
                    "option": {
                        "element": list,
                        "metadata": {
                            "max_items": 1
                        }
                    }
                });
            },
            Shape::Emptyable => {
                list["list"]["metadata"].as_object_mut().unwrap().remove("min_items");
            },
        }
        return json!({
            "maskoid": list
        });
    };
    d["params"]["record"]["fields"]["boot"] = block(Shape::Required);
    d["params"]["record"]["fields"]["disk"] = block(Shape::Nullable);
    d["state"]["record"]["fields"]["boot"] = block(Shape::Emptyable);
    d["state"]["record"]["fields"]["disk"] = block(Shape::Emptyable);
    let d: ResourceDescription = serde_json::from_value(d).unwrap();
    let code = crate::codegen::render_all(crate::codegen::emit(&d, None).unwrap()).unwrap();
    assert!(
        code.contains("pub boot: ::adastra::Field<FakeDbInstanceInputsBoot>,"),
        "required block is a record: {code}"
    );
    assert!(code.contains("value: impl Into<::adastra::Field<Option<FakeDbInstanceInputsDisk>>>,"), "{code}");
    assert!(
        code.contains("pub fn boot(&self) -> FakeDbInstanceOutputsBootRef {"),
        "required in params, so always set: {code}"
    );
    assert!(code.contains("pub disk: Option<FakeDbInstanceOutputsDisk>,"), "{code}");
    let ours = json!({
        "boot": {
            "size": 1
        },
        "disk": null
    });
    let mut theirs = ours.clone();
    to_terraform(&d.params, &mut theirs);
    assert_eq!(theirs, json!({
        "boot":[{
            "size": 1
        }],
        "disk": null
    }));
    let mut back = json!({
        "boot":[{
            "size": 1
        }],
        "disk":[]
    });
    from_terraform(&d.state, &mut back);
    assert_eq!(back, ours, "an empty block list is no block");
    let mut state = ours.clone();
    to_terraform(&d.state, &mut state);
    assert_eq!(state, json!({
        "boot":[{
            "size": 1
        }],
        "disk":[]
    }), "a state block list is never null");
    let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(terraform_path(&d.params, &path(&["boot", "size"]), Toward::Terraform), path(&["boot", "0", "size"]));
    assert_eq!(terraform_path(&d.state, &path(&["disk", "0", "size"]), Toward::Adastra), path(&["disk", "size"]));
    assert_eq!(terraform_path(&d.state, &path(&["disk"]), Toward::Adastra), path(&["disk"]), "the whole block");
    let s = d.schema().unwrap();
    assert!(s.inputs.iter().any(|(p, _)| *p == adastra::Pattern::from("boot")), "{:?}", s.inputs);
}

fn trimmed(d: &ResourceDescription, provider: Fields, fields: Fields) -> Result<String, crate::schema::SchemaError> {
    return generate_all(&[Described {
        desc: d.clone(),
        fields: fields,
    }], provider);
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
    let code = crate::codegen::render_all(crate::codegen::emit(&d, None).unwrap()).unwrap();
    assert!(code.contains("    pub pair: (String, i64),"), "{code}");
    assert!(code.contains("pub fn pair(&self) -> ::adastra::Field<(String, i64)> {"), "{code}");
}
