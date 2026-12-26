use {
    crate::{
        fixtures::{
            Schemas,
            generate_migration,
        },
        migrate::{
            Address,
            Mode,
            Step,
            providers,
            read_state,
            traversal,
        },
    },
    serde_json::json,
    std::path::Path,
};

#[test]
fn both_state_formats_read_to_the_same_instances() {
    let pulled = read_state(&json!({
        "version": 4,
        "resources":[{
            "module": "module.m",
            "mode": "managed",
            "type": "null_resource",
            "name": "n",
            "provider": "provider[\"registry.terraform.io/test/fake\"].west",
            "instances":[{
                "index_key": "a",
                "schema_version": 1,
                "attributes": {
                    "id": "1"
                },
                "private": "eyJ9"
            }]
        }]
    })).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].address.to_string(), "module.m.null_resource.n[\"a\"]");
    assert_eq!(pulled[0].provider, "registry.terraform.io/test/fake");
    assert_eq!(pulled[0].alias.as_deref(), Some("west"));
    assert_eq!(pulled[0].schema_version, 1);
    assert_eq!(pulled[0].private, "eyJ9");
    let shown = read_state(&json!({
        "format_version": "1.0",
        "values": {
            "root_module": {
                "child_modules":[{
                    "address": "module.m",
                    "resources":[{
                        "address": "module.m.null_resource.n[\"a\"]",
                        "mode": "managed",
                        "type": "null_resource",
                        "name": "n",
                        "index": "a",
                        "provider_name": "registry.terraform.io/test/fake",
                        "schema_version": 1,
                        "values": {
                            "id": "1"
                        }
                    }]
                }]
            }
        }
    })).unwrap();
    assert_eq!(shown[0].address, pulled[0].address);
    assert_eq!(shown[0].attributes, pulled[0].attributes);
    assert!(read_state(&json!({
        "version": 3
    })).is_err());
}

#[test]
fn configuration_references_become_typed_refs_and_the_rest_todos() {
    let config = json!({
        "provider": {
            "fake":[{
                "region": "eu"
            }]
        },
        "variable": {
            "name": {
                "default": "main"
            },
            "token": {
            }
        },
        "resource": {
            "fake_db_instance": {
                "db": {
                    "name": "${var.name}",
                    "size_gb": "10",
                    "type": "${var.token}",
                    "users": {
                        "login": "admin"
                    },
                    "bogus": 1,
                    "lifecycle": {
                        "prevent_destroy": true
                    }
                }
            },
            "null_resource": {
                "n": {
                    "triggers": {
                        "id": "${fake_db_instance.db.id}",
                        "t": "${upper(var.name)}",
                        "u": "$${literal}"
                    }
                },
                "many": {
                    "count": 2
                }
            }
        }
    });
    let g = generate_migration(&schemas(), Some(&config), None).unwrap();
    let code = &g.code;
    let id = |address: &str| {
        let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let end = flat.find(&format!("\"),\"{address}\")")).unwrap();
        let start = flat[..end].rfind("::new(\"").unwrap() + "::new(\"".len();
        return flat[start .. end].to_string();
    };
    let db = id("fake_db_instance.db");
    assert_eq!(db.len(), 36, "{code}");
    assert!(
        has(
            code,
            &format!(
                "let db = BuildFakeDbInstance {{ id: ::adastra::NodeId::new(\"{db}\"), descriptor: \"fake_db_instance.db\".into(), provider: BuildFakeDbInstanceProvider {{ region: \"eu\".into() }}.build().into(), name: \"main\".into() }}.build()"
            )
        ),
        "{code}"
    );
    assert!(code.contains(".set_size_gb(10i64)"), "{code}");
    assert!(has(code, ".set_type(::adastra::Field::<Option<String>>::env(&mut graph, \"TF_VAR_token\"))"), "{code}");
    assert!(has(code, "registry.register(::adastra::Env::<Option<String>>::new())?;"), "{code}");
    assert!(has(code, "(\"id\", db.id())"), "{code}");
    assert!(code.contains("::exterra_adastra::import!(pub fake);\n"), "{code}");
    assert!(!g.build.contains("download"), "{}", g.build);
    assert!(
        has(
            &g.build,
            "::exterra_adastra::generate(::exterra_adastra::generate::Generate { binary: ::std::path::Path::new(\"providers/fake\"), id: \"fake\", resources: &[::exterra_adastra::generate::Resource { id: \"fake_db_instance\", ..Default::default() }, ::exterra_adastra::generate::Resource { id: \"null_resource\", ..Default::default() }], ..Default::default() }).unwrap();"
        ),
        "{}",
        g.build
    );
    assert!(
        has(
            code,
            ".set_users(::adastra::Field::<FakeDbInstanceInputsUsers>::list([BuildFakeDbInstanceInputsUsers { login: \"admin\".into() }.build()]))"
        ),
        "{code}"
    );
    assert!(
        has(code, "todo!(\"null_resource.n.triggers.t: only references are translated: ${upper(var.name)}\")"),
        "{code}"
    );
    assert!(has(code, "(\"u\", \"${literal}\".into())"), "{code}");
    assert!(
        has(
            code,
            &format!(
                "BuildNullResource {{ id: ::adastra::NodeId::new(\"{}\"), descriptor: \"null_resource.n\".into(), provider: BuildNullResourceProvider {{}}.build().into() }}.build()",
                id("null_resource.n")
            )
        ),
        "{code}"
    );
    assert!(has(code, &format!("(::adastra::NodeId::new(\"{db}\"), \"fake_db_instance.db\")")), "{code}");
    assert!(!code.contains("many"), "{code}");
    for note in [
        "fake_db_instance.db.bogus: not in the schema; left out",
        "fake_db_instance.db: prevent_destroy; pass the node to Options::protect",
        "null_resource.many: count and for_each are not translated; left out",
    ] {
        assert!(g.notes.iter().any(|n| n == note), "{note} not in {:?}", g.notes);
    }
}

fn has(code: &str, expected: &str) -> bool {
    fn flat(s: &str) -> String {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        return s.replace(",)", ")").replace(",]", "]").replace(",}", "}").replace(",>", ">");
    }

    return flat(code).contains(&flat(expected));
}

#[tokio::test]
async fn migrating_needs_terraform_config_or_state() {
    let dir = std::env::temp_dir().join(format!("exterra-adastra-migrate-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let err = crate::migrate(&dir, &dir.join("out")).await.unwrap_err();
    assert!(err.to_string().contains("no *.tf.json and no terraform.tfstate"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_descriptions_are_an_error() {
    let config = json!({
        "resource": {
            "google_dns_record_set": {
                "a": {
                }
            }
        }
    });
    let err = generate_migration(&schemas(), Some(&config), None).unwrap_err();
    assert_eq!(err.0, "no description for google_dns_record_set");
}

#[test]
fn provider_versions_come_from_the_lock_file_or_an_exact_pin() {
    let config = json!({
        "terraform": {
            "required_providers": {
                "google": {
                    "source": "hashicorp/google",
                    "version": "~> 6.0"
                },
                "fake": {
                    "source": "test/fake",
                    "version": "0.0.0"
                }
            }
        },
        "resource": {
            "google_dns_record_set": {
                "a": {
                }
            },
            "fake_db_instance": {
                "b": {
                }
            }
        },
        "data": {
            "google_client_config": {
                "c": {
                }
            }
        }
    });
    let lock =
        "provider \"registry.terraform.io/hashicorp/google\" {\n  version     = \"6.12.0\"\n  constraints = \"~> 6.0\"\n}\n";
    let found = providers(Some(&config), None, lock).unwrap();
    let shown: Vec<(String, Vec<String>)> = found.iter().map(|(s, t)| (s.to_string(), t.clone())).collect();
    assert_eq!(
        shown,
        vec![
            (
                "registry.terraform.io/hashicorp/google 6.12.0".to_string(),
                vec!["data.google_client_config".to_string(), "google_dns_record_set".to_string()]
            ),
            ("registry.terraform.io/test/fake 0.0.0".to_string(), vec!["fake_db_instance".to_string()]),
        ]
    );
    let err = providers(Some(&config), None, "").unwrap_err();
    assert!(err.0.contains("no exact version for registry.terraform.io/hashicorp/google"), "{err}");
}

fn schemas() -> Vec<Schemas> {
    let descs = ["fake_db_instance", "null_resource"].map(|name| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("fixtures/{name}.json"));
        return serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    }).to_vec();
    return vec![Schemas {
        module: "fake".to_string(),
        descs: descs,
    }];
}

#[test]
fn state_values_become_literals_without_secrets_or_empty_defaults() {
    let state = read_state(&json!({
        "version": 4,
        "resources":[{
            "mode": "managed",
            "type": "fake_db_instance",
            "name": "db",
            "provider": "provider[\"registry.terraform.io/test/fake\"]",
            "instances":[{
                "schema_version": 0,
                "attributes": {
                    "id": "db-1",
                    "name": "main",
                    "type": "",
                    "size_gb": 10,
                    "password": "hunter2",
                    "labels": {
                    },
                    "users":[{
                        "login": "admin",
                        "secret": "s3cret"
                    }],
                    "endpoint": "db.example"
                }
            }]
        }]
    })).unwrap();
    let g = generate_migration(&schemas(), None, Some(&state)).unwrap();
    let code = &g.code;
    assert!(!code.contains("hunter2") && !code.contains("s3cret"), "{code}");
    assert!(
        has(
            code,
            ".set_password({ let value: ::adastra::Field<Option<String>> = ::adastra::Field::<Option<String>>::env(&mut graph, \"FAKE_DB_INSTANCE_DB_PASSWORD\"); value.to_ephemeral() })"
        ),
        "{code}"
    );
    assert!(
        has(
            code,
            ".set_secret(::adastra::Field::<Option<String>>::env(&mut graph, \"FAKE_DB_INSTANCE_DB_USERS_0_SECRET\"))"
        ),
        "{code}"
    );
    assert!(
        g.notes.iter().any(|n| n == "fake_db_instance.db.password: read from $FAKE_DB_INSTANCE_DB_PASSWORD"),
        "{:?}",
        g.notes
    );
    assert!(code.contains(".set_size_gb(10i64)"), "{code}");
    assert!(
        has(code, "BuildFakeDbInstanceProvider { region: todo!(\"provider fake.region is required\") }"),
        "{code}"
    );
    assert!(!code.contains(".set_type(") && !code.contains(".set_labels(") && !code.contains("db-1"), "{code}");
}

#[test]
fn traversals_and_addresses_parse() {
    assert_eq!(
        traversal("a.b[0][\"k.x\"].c"),
        Some(
            vec![
                Step::Name("a".into()),
                Step::Name("b".into()),
                Step::Index(json!(0)),
                Step::Index(json!("k.x")),
                Step::Name("c".into())
            ],
        )
    );
    assert_eq!(traversal("upper(a.b)"), None);
    assert_eq!(traversal("a.b + 1"), None);
    let a = Address::parse("module.net[\"eu\"].module.inner.data.fake_db_instance.main[2]").unwrap();
    assert_eq!(a.module, vec![("net".to_string(), Some("\"eu\"".to_string())), ("inner".to_string(), None)]);
    assert_eq!(a.mode, Mode::Data);
    assert_eq!(a.type_key(), "data.fake_db_instance");
    assert_eq!(a.name, "main");
    assert_eq!(a.index.as_deref(), Some("2"));
    assert_eq!(a.to_string(), "module.net[\"eu\"].module.inner.data.fake_db_instance.main[2]");
    let e = Address::parse("ephemeral.fake_db_instance.main").unwrap();
    assert_eq!((e.mode, e.type_key()), (Mode::Ephemeral, "ephemeral.fake_db_instance".to_string()));
    assert_eq!(e.to_string(), "ephemeral.fake_db_instance.main");
    assert!(Address::parse("fake_db_instance").is_err());
    assert!(Address::parse("fake_db_instance.a.b").is_err());
}
