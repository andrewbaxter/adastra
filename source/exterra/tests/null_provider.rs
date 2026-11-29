#![cfg(feature = "runtime")]

use adastra::*;
use adastra_exterra::Host;
use serde_json::json;
use std::path::PathBuf;

fn binary() -> Option<PathBuf> {
    let p = std::env::var_os("ADASTRA_NULL_PROVIDER")?;
    unsafe {
        std::env::set_var("TF_LOG", "off")
    };
    return Some(PathBuf::from(p));
}

fn null_node(triggers: serde_json::Value) -> NodeDef {
    return NodeDef::new(
        "n",
        "null:null_resource",
        Expr::map([("provider", Expr::lit(json!({ }))), ("triggers", Expr::lit(triggers))]),
    );
}

#[test]
fn null_resource_lifecycle_through_exterra() {
    let Some(bin) = binary() else {
        eprintln!("ADASTRA_NULL_PROVIDER not set; skipping");
        return;
    };
    let host = Host::new(None).unwrap();
    let types = host.list_resource_types(&bin, &json!({ })).unwrap();
    assert_eq!(types, vec!["null_resource", "data.null_data_source"]);
    let descs = host.describe_all(&bin, &json!({ })).unwrap();
    assert_eq!(descs.len(), 2);
    assert!(descs[1].is_data_source());
    let ds_code = adastra_exterra::codegen::generate(&descs[1], "null:data.null_data_source", None).unwrap();
    assert!(ds_code.contains("pub struct DataNullDataSource"));
    let code = adastra_exterra::codegen::generate(&descs[0], "null:null_resource", None).unwrap();
    assert!(code.contains("pub fn triggers(self"));
    let mut reg = Registry::new();
    let ids = host.register_all(&mut reg, "null", &bin, descs).unwrap();
    assert_eq!(ids, vec![TypeId::from("null:null_resource"), TypeId::from("null:data.null_data_source")]);
    let mut state = State::new();
    let g1 = Graph::new().root_node(null_node(json!({
        "a": "1"
    })));
    let report = apply(&g1, &mut state, &reg).unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
    let first = state.current(&"n".into()).unwrap().clone();
    let first_id = first.outputs["id"].as_str().unwrap().to_string();
    assert!(!first_id.is_empty());
    assert_eq!(first.outputs["triggers"], json!({
        "a": "1"
    }));
    assert!(matches!(first.provider_state["schema_version"], Value::Number(_)));
    assert_eq!(apply(&g1, &mut state, &reg).unwrap(), Report::default());
    assert!(plan(&g1, &state, &reg).unwrap().is_empty());
    let r = refresh(&mut state, &reg).unwrap();
    assert_eq!(r, RefreshReport {
        refreshed: 1,
        ..Default::default()
    });
    assert_eq!(state.current(&"n".into()).unwrap().outputs["id"], json!(first_id));
    let g2 = Graph::new().root_node(null_node(json!({
        "a": "2"
    })));
    let lines: Vec<String> = plan(&g2, &state, &reg).unwrap().actions.iter().map(|a| a.to_string()).collect();
    assert!(lines[0].starts_with("replace n#1"), "{lines:?}");
    assert!(lines[0].contains("changed: triggers/a"), "{lines:?}");
    assert_eq!(lines.len(), 2, "{lines:?}");
    let forced = plan_with(&g1, &state, &reg, &Options::default().replace("n")).unwrap();
    assert!(forced.actions[0].to_string().ends_with("(forced)"), "{forced}");
    let events = Collect::default();
    let report = apply_with(&g2, &mut state, &reg, &Options::default().log(events.log())).unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 1,
        ..Default::default()
    });
    assert!(
        events
            .events()
            .iter()
            .any(|e| matches!(e, Event::Planned { plan, .. } if plan.starts_with("replace (provider")))
    );
    let second = state.current(&"n".into()).unwrap();
    assert_ne!(second.outputs["id"], json!(first_id));
    assert!(state.node(&"n".into()).unwrap().previous.is_empty());
    let mut other = State::new();
    let res = import(&g2, &mut other, &reg, &"n".into(), &json!({
        "id": second.outputs["id"],
        "provider": {
        }
    }));
    assert!(matches!(res, Err(ApplyError::Op { action: Op::Import, .. })), "{res:?}");
    let public = sanitize(&state, &reg).unwrap();
    assert!(public.is_sanitized());
    let report = apply(&Graph::new(), &mut state, &reg).unwrap();
    assert_eq!(report, Report {
        deleted: 1,
        forgotten: 1,
        ..Default::default()
    });
    assert!(state.nodes.is_empty());
}

#[test]
fn operations_on_one_provider_run_concurrently() {
    let Some(bin) = binary() else {
        eprintln!("ADASTRA_NULL_PROVIDER not set; skipping");
        return;
    };
    let host = Host::new(None).unwrap();
    let descs = host.describe_all(&bin, &json!({ })).unwrap();
    let mut reg = Registry::new();
    host.register_all(&mut reg, "null", &bin, descs).unwrap();
    let mut g = Graph::new();
    for i in 0 .. 8 {
        g =
            g.root_node(
                NodeDef::new(
                    format!("n{i}"),
                    "null:null_resource",
                    Expr::map([("provider", Expr::lit(json!({ }))), ("triggers", Expr::lit(json!({
                        "i": i.to_string()
                    })))]),
                ),
            );
    }
    let mut state = State::new();
    let opts = Options::default().parallelism(8);
    let report = apply_with(&g, &mut state, &reg, &opts).unwrap();
    assert_eq!(report, Report {
        created: 8,
        ..Default::default()
    });
    let ids: std::collections::BTreeSet<String> =
        state.instances().map(|(_, i)| i.outputs["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids.len(), 8, "every create got its own id");
    let report = apply_with(&Graph::new(), &mut state, &reg, &opts).unwrap();
    assert_eq!(report.deleted, 8);
}

#[test]
fn verified_registration_checks_the_binary_schema() {
    let Some(bin) = binary() else {
        eprintln!("ADASTRA_NULL_PROVIDER not set; skipping");
        return;
    };
    let host = Host::new(None).unwrap();
    let d = host.describe(&bin, &json!({ }), "null_resource").unwrap();
    let mut reg = Registry::new();
    let ids = host.register_verified(&mut reg, "null", &bin, "{}", &[("null_resource", &d.hash())]).unwrap();
    assert_eq!(ids, vec![TypeId::from("null:null_resource")]);
    let mut other = Registry::new();
    let err = host.register_verified(&mut other, "null", &bin, "{}", &[("null_resource", "0000")]).unwrap_err();
    assert!(err.to_string().contains("different schema"), "{err}");
    assert!(!other.contains(&TypeId::from("null:null_resource")));
}
