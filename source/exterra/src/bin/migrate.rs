use {
    aargvark::{
        Aargvark,
        vark,
    },
    adastra_exterra::migrate::{
        Schemas,
        generate,
        providers,
        read_state,
    },
    serde_json::{
        Value,
        json,
    },
    std::path::{
        Path,
        PathBuf,
    },
};

#[derive(Aargvark)]
struct Args {
    #[vark(flag = "--out")]
    out_dir: PathBuf,
    terraform_dir: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = vark::<Args>();
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&args.terraform_dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".tf.json")))
            .collect();
    files.sort();
    let mut config: Option<Value> = None;
    for p in &files {
        let Value::Object(file) = read(p)? else {
            return Err(format!("{}: not a JSON object", p.display()).into());
        };
        let Value::Object(merged) = config.get_or_insert_with(|| json!({ })) else {
            unreachable!()
        };
        for (k, v) in file {
            match (merged.get_mut(&k), v) {
                (Some(Value::Object(into)), Value::Object(from)) => {
                    for (kind, entries) in from {
                        match (into.get_mut(&kind), entries) {
                            (Some(Value::Object(a)), Value::Object(b)) => a.extend(b),
                            (_, entries) => {
                                into.insert(kind, entries);
                            },
                        }
                    }
                },
                (_, v) => {
                    merged.insert(k, v);
                },
            }
        }
    }
    let state_path = args.terraform_dir.join("terraform.tfstate");
    let instances = match config {
        Some(_) => None,
        None if state_path.exists() => {
            Some(read_state(&read(&state_path)?).map_err(|e| format!("{}: {e}", state_path.display()))?)
        },
        None => {
            return Err(
                format!(
                    "{}: no *.tf.json and no terraform.tfstate; for a remote backend run `terraform state pull > terraform.tfstate` there",
                    args.terraform_dir.display()
                ).into(),
            );
        },
    };
    let lock = std::fs::read_to_string(args.terraform_dir.join(".terraform.lock.hcl")).unwrap_or_default();
    let mut schemas: Vec<Schemas> = Vec::new();
    for (source, types) in providers(config.as_ref(), instances.as_deref(), &lock)? {
        eprintln!("describing {} types from {source}", types.len());
        let names: Vec<&str> = types.iter().map(String::as_str).collect();
        let descs = adastra_exterra::fetch::describe(&source, &names, &json!({ })).await?;
        if schemas.iter().any(|s| s.module == source.name) {
            return Err(format!("two providers are named {}", source.name).into());
        }
        schemas.push(Schemas {
            module: source.name.clone(),
            descs: descs,
        });
    }
    let generated = generate(&schemas, config.as_ref(), instances.as_deref())?;
    let build = args.out_dir.join("build.rs");
    let graph = args.out_dir.join("src/graph.rs");
    for p in [&build, &graph] {
        if p.exists() {
            return Err(format!("{} exists; not overwriting it", p.display()).into());
        }
    }
    std::fs::create_dir_all(args.out_dir.join("src"))?;
    std::fs::write(&build, &generated.build)?;
    std::fs::write(&graph, &generated.code)?;
    for n in &generated.notes {
        eprintln!("note: {n}");
    }
    let todos = generated.code.matches("todo!(\"").count();
    eprintln!(
        "wrote {} and {}{}\n\
         add `mod graph;`; dependencies: adastra, adastra-exterra, serde (derive), serde_json, tokio; build dependencies: adastra-exterra, tokio (rt-multi-thread)\n\
         then adopt the Terraform state once with adastra_exterra::migrate::adopt(&graph::graph(), ..., graph::TERRAFORM_ADDRESSES, ...)",
        build.display(),
        graph.display(),
        if todos > 0 {
            format!("; resolve its {todos} todo!()s")
        } else {
            String::new()
        }
    );
    return Ok(());
}

fn read(p: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
    return serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()));
}
