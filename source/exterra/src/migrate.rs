use {
    adastra::{
        ApplyError,
        Expr,
        Graph,
        NodeId,
        Options,
        Outcome,
        Registry,
        State,
    },
    crate::{
        codegen::{
            camel,
            ident,
        },
        schema::{
            DATA_PREFIX,
            DEFAULT_REGISTRY,
            Maskoid,
            PROVIDER_KEY,
            ProviderSource,
            ResourceDescription,
            SchemaError,
            fields,
            unwrap_option,
        },
    },
    serde_json::{
        Map,
        Value,
        json,
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
        },
        fmt::{
            Write,
            self,
        },
        path::{
            Path,
            PathBuf,
        },
    },
};

const PROVIDERS_DIR: &str = "providers";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub data: bool,
    pub index: Option<String>,
    pub module: Vec<(String, Option<String>)>,
    pub name: String,
    pub resource_type: String,
}

impl Address {
    pub fn parse(s: &str) -> Result<Address, SchemaError> {
        let bad = || SchemaError(format!("{s:?} is not a resource address"));
        let steps = traversal(s).ok_or_else(bad)?;
        let name = |i: usize| match steps.get(i) {
            Some(Step::Name(n)) => Some(n.clone()),
            _ => None,
        };
        let index = |i: usize| match steps.get(i) {
            Some(Step::Index(v)) => index_text(v),
            _ => None,
        };
        let mut i = 0;
        let mut module = Vec::new();
        while name(i).as_deref() == Some("module") {
            let m = name(i + 1).ok_or_else(bad)?;
            let at = index(i + 2);
            i += 2 + usize::from(at.is_some());
            module.push((m, at));
        }
        let data = name(i).as_deref() == Some("data");
        i += usize::from(data);
        let (Some(resource_type), Some(n)) = (name(i), name(i + 1)) else {
            return Err(bad());
        };
        let at = index(i + 2);
        if steps.len() != i + 2 + usize::from(at.is_some()) {
            return Err(bad());
        }
        return Ok(Address {
            module: module,
            data: data,
            resource_type: resource_type,
            name: n,
            index: at,
        });
    }

    pub fn type_key(&self) -> String {
        if self.data {
            return format!("{DATA_PREFIX}{}", self.resource_type);
        }
        return self.resource_type.clone();
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (m, i) in &self.module {
            write!(f, "module.{m}{}.", i.as_ref().map(|i| format!("[{i}]")).unwrap_or_default())?;
        }
        if self.data {
            f.write_str("data.")?;
        }
        write!(f, "{}.{}", self.resource_type, self.name)?;
        if let Some(i) = &self.index {
            write!(f, "[{i}]")?;
        }
        return Ok(());
    }
}

pub async fn adopt(
    graph: &Graph,
    state: State,
    registry: &Registry,
    tfstate: &Value,
    addresses: &[(NodeId, &str)],
    options: &Options,
) -> Outcome<Vec<NodeId>> {
    let mut state = state;
    let mut adopted = Vec::new();
    let error: Result<(), ApplyError> = 'run: {
        let instances = match read_state(tfstate) {
            Ok(i) => i,
            Err(e) => break 'run Err(ApplyError::Invalid(e.0)),
        };
        let by_address: BTreeMap<&str, &NodeId> = addresses.iter().map(|(n, a)| (*a, n)).collect();
        let mut pending = Vec::new();
        let mut unmatched = Vec::new();
        for inst in instances.iter().filter(|i| !i.address.data) {
            let address = inst.address.to_string();
            let Some(def) =
                by_address.get(address.as_str()).and_then(|n| graph.nodes.iter().find(|d| d.id == **n)) else {
                    unmatched.push(address);
                    continue;
                };
            if state.current(&def.id).is_none() {
                pending.push((inst, def));
            }
        }
        if !unmatched.is_empty() {
            break 'run Err(
                ApplyError::Invalid(format!("no node in the graph for Terraform resources {}", unmatched.join(", "))),
            );
        }
        while !pending.is_empty() {
            let waiting: BTreeSet<&NodeId> = pending.iter().map(|(_, d)| &d.id).collect();
            let pos = pending.iter().position(|(_, d)| {
                let mut deps = d.inputs.ref_nodes();
                deps.extend(d.delete_params.ref_nodes());
                return deps.iter().all(|n| n == &d.id || !waiting.contains(n));
            }).unwrap_or(0);
            let (inst, def) = pending.remove(pos);
            let Expr::Map(inputs) = &def.inputs else {
                break 'run Err(ApplyError::Invalid(format!("{}: inputs are not a map", def.id)));
            };
            let Some(provider) = inputs.get(PROVIDER_KEY).and_then(literal) else {
                break 'run Err(
                    ApplyError::Invalid(
                        format!("{}: adopt needs a provider configuration without references", def.id),
                    ),
                );
            };
            let mut fields = inputs.clone();
            fields.remove(PROVIDER_KEY);
            let id = json!({
                PROVIDER_KEY: provider,
                "state": {
                    "attributes": inst.attributes,
                    "schema_version": inst.schema_version,
                    "private": inst.private,
                },
                "shape": shape(&Expr::Map(fields)),
            });
            let outcome = adastra::import_with(graph, state, registry, &def.id, &id, options).await;
            state = outcome.state;
            if let Some(e) = outcome.error {
                break 'run Err(e);
            }
            adopted.push(def.id.clone());
        }
        Ok(())
    };
    return Outcome {
        state: state,
        report: adopted,
        error: error.err(),
    };
}

fn as_field(code: String, kind: &Kind, target: &str) -> String {
    return match kind {
        Kind::Exact(x) if x == target => code,
        Kind::Diverge => code,
        _ => format!("{code}.into()"),
    };
}

#[doc(hidden)]
pub async fn cli(terraform_dir: &Path, out_dir: &Path) -> Result<(), anyhow::Error> {
    let read = |p: &Path| -> Result<Value, anyhow::Error> {
        let text = std::fs::read_to_string(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
        return serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()));
    };
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(terraform_dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".tf.json")))
            .collect();
    files.sort();
    let mut config: Option<Value> = None;
    for p in &files {
        let Value::Object(file) = read(p)? else {
            anyhow::bail!("{}: not a JSON object", p.display());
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
    let state_path = terraform_dir.join("terraform.tfstate");
    let instances = match config {
        Some(_) => None,
        None if state_path.exists() => {
            Some(read_state(&read(&state_path)?).map_err(|e| anyhow::anyhow!("{}: {e}", state_path.display()))?)
        },
        None => {
            anyhow::bail!(
                "{}: no *.tf.json and no terraform.tfstate; for a remote backend run `terraform state pull > terraform.tfstate` there",
                terraform_dir.display()
            );
        },
    };
    let lock = std::fs::read_to_string(terraform_dir.join(".terraform.lock.hcl")).unwrap_or_default();
    let installed = terraform_dir.join(".terraform/providers");
    let mut schemas: Vec<Schemas> = Vec::new();
    let mut downloads = Vec::new();
    for (source, types) in providers(config.as_ref(), instances.as_deref(), &lock)? {
        eprintln!("describing {} types from {source}", types.len());
        let (os, arch) = crate::fetch::platform()?;
        let dir =
            installed
                .join(&source.registry)
                .join(&source.namespace)
                .join(&source.name)
                .join(&source.version)
                .join(format!("{os}_{arch}"));
        let prefix = format!("terraform-provider-{}", source.name);
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries {
                let e = e?;
                if e.file_name().to_string_lossy().starts_with(&prefix) {
                    found.push(e.path());
                }
            }
        }
        let [binary] = found.as_slice() else {
            anyhow::bail!(
                "expected one {prefix}* in {}, found {}: run `terraform init` in {}",
                dir.display(),
                found.len(),
                terraform_dir.display()
            );
        };
        let names: Vec<&str> = types.iter().map(String::as_str).collect();
        let descs = crate::fetch::describe(binary, &source.name, &names).await?;
        if schemas.iter().any(|s| s.module == source.name) {
            anyhow::bail!(
                "two providers are named {}; rename one in the generated build.rs and graph.rs",
                source.name
            );
        }
        downloads.push(
            format!("exterra-adastra-download --out {PROVIDERS_DIR}/{} {}", source.name, source.reference()),
        );
        schemas.push(Schemas {
            module: source.name.clone(),
            descs: descs,
        });
    }
    let generated = generate(&schemas, config.as_ref(), instances.as_deref())?;
    let build = out_dir.join("build.rs");
    let graph = out_dir.join("src/graph.rs");
    for p in [&build, &graph] {
        if p.exists() {
            anyhow::bail!("{} exists; not overwriting it", p.display());
        }
    }
    std::fs::create_dir_all(out_dir.join("src"))?;
    std::fs::write(&build, &generated.build)?;
    std::fs::write(&graph, &generated.code)?;
    for n in &generated.notes {
        eprintln!("note: {n}");
    }
    let todos = generated.code.matches("todo!(\"").count();
    eprintln!(
        "wrote {} and {}{}\n\
         add `mod graph;`; dependencies: adastra, exterra-adastra, serde (derive), serde_json, tokio; build dependency: exterra-adastra\n\
         download the providers before building, from the crate directory:\n    {}\n\
         register them at run time with graph::<provider>::register(&host, &mut registry, Path::new(\"{PROVIDERS_DIR}/<provider>\"))\n\
         then adopt the Terraform state once with exterra_adastra::adopt(&graph::graph(), ..., &graph::terraform_addresses(), ...)",
        build.display(),
        graph.display(),
        if todos > 0 {
            format!("; resolve its {todos} todo!()s")
        } else {
            String::new()
        },
        downloads.join("\n    ")
    );
    return Ok(());
}

fn empty(v: &Value) -> bool {
    return match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    };
}

fn env_name(what: &str) -> String {
    let mut out = String::new();
    for c in what.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_uppercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    return out.trim_matches('_').to_string();
}

struct Found<'a> {
    address: Address,
    body: &'a Map<String, Value>,
    provider: (String, Option<String>),
    source: String,
}

fn found<
    'a,
>(
    config: Option<&'a Value>,
    state: Option<&'a [TfInstance]>,
    notes: &mut Vec<String>,
) -> Result<Vec<Found<'a>>, SchemaError> {
    let mut out = Vec::new();
    let Some(c) = config else {
        let Some(state) = state else {
            return Err(SchemaError("nothing to migrate: no configuration and no state".to_string()));
        };
        for inst in state {
            let Some(body) = inst.attributes.as_object() else {
                continue;
            };
            let short = inst.provider.rsplit('/').next().unwrap_or(&inst.provider).to_string();
            out.push(Found {
                address: inst.address.clone(),
                body: body,
                provider: (short, inst.alias.clone()),
                source: inst.provider.clone(),
            });
        }
        return Ok(out);
    };
    let required_providers =
        objects(c.pointer("/terraform"))
            .into_iter()
            .find_map(|t| t.get("required_providers"))
            .and_then(|r| objects(Some(r)).into_iter().next());
    if c.get("module").is_some() {
        notes.push("module blocks are not translated; migrate each module's own configuration".to_string());
    }
    for (key, data) in [("data", true), ("resource", false)] {
        for by_type in objects(c.get(key)) {
            for (t, by_name) in by_type {
                for (n, body) in objects(Some(by_name)).into_iter().flat_map(|m| m.iter()) {
                    let Some(body) = objects(Some(body)).into_iter().next() else {
                        continue;
                    };
                    let address = Address {
                        module: Vec::new(),
                        data: data,
                        resource_type: t.clone(),
                        name: n.clone(),
                        index: None,
                    };
                    if body.contains_key("count") || body.contains_key("for_each") {
                        notes.push(format!("{address}: count and for_each are not translated; left out"));
                        continue;
                    }
                    let provider = match body.get(PROVIDER_KEY).and_then(Value::as_str).map(unwrap_interpolation) {
                        Some(p) => match p.split_once('.') {
                            Some((l, a)) => (l.to_string(), Some(a.to_string())),
                            None => (p.to_string(), None),
                        },
                        None => (t.split('_').next().unwrap_or(t).to_string(), None),
                    };
                    let source =
                        required_providers
                            .and_then(|r| r.get(&provider.0))
                            .and_then(|p| p["source"].as_str())
                            .map(str::to_string)
                            .unwrap_or(format!("hashicorp/{}", provider.0));
                    let source = if source.matches('/').count() == 1 {
                        format!("{DEFAULT_REGISTRY}/{source}")
                    } else {
                        source
                    };
                    out.push(Found {
                        address: address,
                        body: body,
                        provider: provider,
                        source: source,
                    });
                }
            }
        }
    }
    return Ok(out);
}

struct Gen<'a> {
    bodies: Vec<String>,
    by_address: BTreeMap<String, usize>,
    config: Option<&'a Value>,
    decls: Vec<String>,
    depth: usize,
    from_state: bool,
    names: BTreeSet<String>,
    notes: Vec<String>,
    order: Vec<usize>,
    progress: Vec<u8>,
    providers: BTreeMap<(String, Option<String>, String), String>,
    refs_trait: bool,
    res: Vec<Res<'a>>,
    types: BTreeMap<String, Type<'a>>,
    used: Vec<bool>,
    uses: BTreeMap<String, BTreeSet<String>>,
}

impl<'a> Gen<'a> {
    fn emit(&mut self, i: usize) -> Result<(), SchemaError> {
        match self.progress[i] {
            2 => return Ok(()),
            1 => return Err(SchemaError(format!("{} is part of a reference cycle", self.res[i].address))),
            _ => { },
        }
        self.progress[i] = 1;
        let address = self.res[i].address.clone();
        let body = self.res[i].body;
        let what = address.to_string();
        let ty = &self.types[&address.type_key()];
        let desc = ty.desc;
        let name = camel(&desc.resource_type);
        let scope = format!("{}::{}", ty.module, ident(&desc.resource_type.replace('.', "_"), &[]));
        self.use_(&scope, &name);
        let provider: String = 'provider: {
            let (local, alias) = self.res[i].provider.clone();
            let ty = &self.types[&self.res[i].address.type_key()];
            let desc = ty.desc;
            let module = ty.module.clone();
            let shared = ty.shared.clone();
            let config = self.config.and_then(|c| {
                return objects(c.pointer(&format!("/provider/{local}")))
                    .into_iter()
                    .find(|p| p.get("alias").and_then(Value::as_str) == alias.as_deref());
            });
            let mut body = config.cloned().unwrap_or_default();
            body.remove("alias");
            body.remove("version");
            let label = format!("provider {local}{}", alias.as_ref().map(|a| format!(".{a}")).unwrap_or_default());
            if config.is_none() && fields(&desc.provider, &label).is_ok_and(|f| !f.is_empty()) {
                let note = format!("{label}: no configuration in the Terraform input; fill in its fields");
                if !self.notes.contains(&note) {
                    self.notes.push(note);
                }
            }
            let Some(shared) = shared else {
                let name = format!("{}Provider", camel(&desc.resource_type));
                let scope = format!("{module}::{}", ident(&desc.resource_type.replace('.', "_"), &[]));
                let was = std::mem::replace(&mut self.from_state, false);
                let out = self.record(&desc.provider, &body, &name, &scope, &label);
                self.from_state = was;
                break 'provider out?;
            };
            let key = (local.clone(), alias.clone(), module.clone());
            if let Some(var) = self.providers.get(&key) {
                break 'provider format!("{var}.clone()");
            }
            let var = self.fresh(&match &alias {
                Some(a) => format!("{local}_{a}"),
                None => local.clone(),
            });
            let was = std::mem::replace(&mut self.from_state, false);
            let code = self.record(&desc.provider, &body, &shared, &module, &label);
            self.from_state = was;
            self.decls.push(format!("let {var} = {};", code?));
            self.providers.insert(key, var.clone());
            break 'provider format!("{var}.clone()");
        };
        let mut s = format!("{name}::new(::adastra::NodeId::new({:?}), {what:?}, {provider})", self.res[i].id);
        let inputs = format!("{name}Inputs");
        let params = fields(&desc.params, &what)?;
        for f in &params {
            let Some(v) = body.get(f.name) else {
                continue;
            };
            let state_skip = self.from_state && (f.name == "id" || (f.optional && (empty(v))));
            if v.is_null() || f.name == PROVIDER_KEY || state_skip {
                continue;
            }
            let field_what = format!("{what}.{}", f.name);
            let hint = format!("{inputs}{}", camel(f.name));
            let (code, _) = if self.from_state && (f.sensitive || f.write_only) {
                self.env(f.maskoid, &env_name(&field_what), &hint, &scope, &field_what)
            } else {
                self.render(f.maskoid, v, &hint, &scope, &field_what)?
            };
            let method = ident(f.name, &["new", "set", "with", "id", "build", PROVIDER_KEY]);
            let _ = write!(s, "\n        .{method}({code})");
        }
        let mut with = String::new();
        if !self.from_state {
            for k in body.keys() {
                if !k.starts_with("//") &&
                    !&[
                        "count",
                        "for_each",
                        "provider",
                        "depends_on",
                        "lifecycle",
                        "provisioner",
                        "connection",
                    ].contains(&k.as_str()) &&
                    !params.iter().any(|f| f.name == k) {
                    self.notes.push(format!("{what}.{k}: not in the schema; left out"));
                }
            }
            for k in ["provisioner", "connection"] {
                if body.contains_key(k) {
                    self.notes.push(format!("{what}: {k} blocks are not translated"));
                }
            }
            for d in body.get("depends_on").and_then(Value::as_array).into_iter().flatten() {
                let text = d.as_str().map(unwrap_interpolation).unwrap_or_default();
                match Address::parse(text).ok().and_then(|a| self.by_address.get(&a.to_string()).copied()) {
                    Some(dep) => {
                        self.emit(dep)?;
                        self.used[dep] = true;
                        self.refs_trait = true;
                        let _ =
                            write!(with, ".after(::adastra::EventRef::Node({}.node().clone()))", self.res[dep].var);
                    },
                    None => self.notes.push(format!("{what}: depends_on {d} is not a translated resource")),
                }
            }
            for l in objects(body.get("lifecycle")) {
                for (k, v) in l {
                    match (k.as_str(), v) {
                        ("create_before_destroy", Value::Bool(true)) => {
                            let _ =
                                write!(
                                    with,
                                    ".previous_delete_after(::adastra::EventRef::Node(::adastra::NodeId::new({:?})))",
                                    self.res[i].id
                                );
                        },
                        ("create_before_destroy", Value::Bool(false)) => { },
                        ("ignore_changes", _) => {
                            let items = match v {
                                Value::Array(a) => a.iter().collect(),
                                other => vec![other],
                            };
                            for item in items {
                                match item.as_str().map(unwrap_interpolation) {
                                    Some("all") => {
                                        with.push_str(
                                            ".policy(::adastra::Pattern::root(), ::adastra::ChangePolicy::Inert)",
                                        )
                                    },
                                    Some(a) if traversal(a).is_some_and(|t| t.len() == 1) => {
                                        let _ = write!(with, ".policy({a:?}, ::adastra::ChangePolicy::Inert)");
                                    },
                                    _ => self.notes.push(format!("{what}: ignore_changes {item} is not translated")),
                                }
                            }
                        },
                        ("prevent_destroy", Value::Bool(true)) => {
                            self.notes.push(format!("{what}: prevent_destroy; pass the node to Options::protect"))
                        },
                        _ => self.notes.push(format!("{what}: lifecycle {k} is not translated")),
                    }
                }
            }
        }
        if !with.is_empty() {
            let _ = write!(s, "\n        .with(|d| d{with})");
        }
        s.push_str("\n        .build(&mut graph);");
        self.bodies[i] = s;
        self.progress[i] = 2;
        self.order.push(i);
        return Ok(());
    }

    fn env(&mut self, m: &Maskoid, var: &str, hint: &str, scope: &str, what: &str) -> (String, Kind) {
        let note = format!("{what}: read from ${var}");
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
        let read = format!("::std::env::var({var:?}).expect({:?})", format!("set {var} to the value of {what}"));
        if matches!(unwrap_option(m), Maskoid::String(_) | Maskoid::ConstString(_)) {
            return (read, Kind::Literal);
        }
        let t = self.rust_type(m, hint, scope);
        return (
            format!(
                "::adastra::Field::<{t}>::lit(::serde_json::from_str::<::adastra::Json>(&{read}).expect({:?}))",
                format!("{var} is not JSON")
            ),
            Kind::Exact(t),
        );
    }

    fn fresh(&mut self, base: &str) -> String {
        let mut base = ident(base, &[]);
        while base.contains("__") {
            base = base.replace("__", "_");
        }
        let base = ident(base.trim_matches('_'), &["graph"]);
        let mut name = base.clone();
        let mut n = 2;
        while !self.names.insert(name.clone()) {
            name = format!("{base}_{n}");
            n += 1;
        }
        return name;
    }

    fn record(
        &mut self,
        m: &Maskoid,
        o: &Map<String, Value>,
        name: &str,
        scope: &str,
        what: &str,
    ) -> Result<String, SchemaError> {
        let companion = format!("{name}Fields");
        self.use_(scope, &companion);
        let mut required = Vec::new();
        let mut set = Vec::new();
        let fs = fields(m, what)?;
        for f in &fs {
            let field_what = format!("{what}.{}", f.name);
            let hint = format!("{name}{}", camel(f.name));
            let t = self.rust_type(f.maskoid, &hint, scope);
            let v = o.get(f.name).unwrap_or(&Value::Null);
            let skip = v.is_null() || (self.from_state && f.optional && (empty(v)));
            let (code, kind) = if skip {
                if f.optional {
                    continue;
                }
                todo(&format!("{field_what} is required"))
            } else if self.from_state && (f.sensitive || f.write_only) {
                self.env(f.maskoid, &env_name(&field_what), &hint, scope, &field_what)
            } else {
                self.render(f.maskoid, v, &hint, scope, &field_what)?
            };
            let member = ident(f.name, &[]);
            if f.optional {
                set.push(format!("{member}: {}", as_field(code, &kind, &t)));
            } else {
                required.push(code);
            }
        }
        for k in o.keys() {
            if !k.starts_with("//") && !fs.iter().any(|f| f.name == k) {
                self.notes.push(format!("{what}.{k}: not in the schema; left out"));
            }
        }
        let base = if required.is_empty() {
            "::std::default::Default::default()".to_string()
        } else {
            format!("{companion}::new({})", required.join(", "))
        };
        if set.is_empty() {
            if required.is_empty() {
                return Ok(format!("{companion}::default()"));
            }
            return Ok(base);
        }
        if set.len() == fs.len() {
            return Ok(format!("{companion} {{ {} }}", set.join(", ")));
        }
        return Ok(format!("{companion} {{ {}, ..{base} }}", set.join(", ")));
    }

    fn render(
        &mut self,
        m: &Maskoid,
        v: &Value,
        hint: &str,
        scope: &str,
        what: &str,
    ) -> Result<(String, Kind), SchemaError> {
        if !self.from_state && let Value::String(s) = v {
            if s.contains("${") || s.contains("%{") {
                let s = s.replace("$${", "\u{0}").replace("%%{", "\u{1}");
                if s.contains("${") || s.contains("%{") {
                    let s = s.as_str();
                    let original = s.replace('\u{0}', "$${").replace('\u{1}', "%%{");
                    let unsupported = |why: &str| todo(&format!("{what}: {why}: {original}"));
                    let Some(inner) = s.strip_prefix("${").and_then(|r| r.strip_suffix('}')) else {
                        return Ok(unsupported("string templates are not translated"));
                    };
                    let Some(steps) = traversal(inner) else {
                        return Ok(unsupported("only references are translated"));
                    };
                    let name_at = |i: usize| match steps.get(i) {
                        Some(Step::Name(n)) => Some(n.as_str()),
                        _ => None,
                    };
                    let root = name_at(0).unwrap_or_default();
                    if root == "var" || root == "local" {
                        let Some(name) = name_at(1) else {
                            return Ok(unsupported("unrecognized reference"));
                        };
                        let found = match root {
                            "var" => self.config.and_then(|c| c.pointer(&format!("/variable/{name}/default"))),
                            _ => self
                                .config
                                .and_then(|c| objects(c.get("locals")).into_iter().find_map(|l| l.get(name))),
                        };
                        if steps.len() != 2 || self.depth >= 16 {
                            return Ok(unsupported("only whole variables and locals are translated"));
                        }
                        let Some(found) = found else {
                            if root == "var" {
                                return Ok(self.env(m, &format!("TF_VAR_{name}"), hint, scope, what));
                            }
                            return Ok(unsupported("an undefined local"));
                        };
                        self.notes.push(format!("{what}: {root}.{name} inlined"));
                        self.depth += 1;
                        let out = self.render(m, found, hint, scope, what);
                        self.depth -= 1;
                        return out;
                    }
                    let (address, rest) = match root {
                        "data" => (name_at(1).zip(name_at(2)).map(|(t, n)| format!("data.{t}.{n}")), 3),
                        "count" | "each" | "path" | "terraform" | "self" | "module" => (None, 0),
                        _ => (name_at(1).map(|n| format!("{root}.{n}")), 2),
                    };
                    let Some(&dep) = address.as_ref().and_then(|a| self.by_address.get(a)) else {
                        return Ok(unsupported("not a reference to a translated resource"));
                    };
                    if steps.len() <= rest {
                        return Ok(unsupported("references to a whole resource are not translated"));
                    }
                    self.emit(dep)?;
                    self.used[dep] = true;
                    let ty = &self.types[&self.res[dep].address.type_key()];
                    let desc = ty.desc;
                    let mut chain = self.res[dep].var.clone();
                    let mut cur: &Maskoid = &desc.state;
                    for step in &steps[rest..] {
                        cur = match (unwrap_option(cur), step) {
                            (Maskoid::Record(r), Step::Name(k)) |
                            (Maskoid::Record(r), Step::Index(Value::String(k))) => {
                                let Some(f) = r.fields.get(k) else {
                                    return Ok(unsupported(&format!("{k} is not an attribute")));
                                };
                                let _ = write!(chain, ".{}()", ident(k, &[]));
                                &f.maskoid
                            },
                            (Maskoid::List(e) | Maskoid::Set(e), Step::Index(Value::Number(n))) => {
                                let _ = write!(chain, ".get({n})");
                                &e.element
                            },
                            (Maskoid::StringMap(e), Step::Name(k)) |
                            (Maskoid::StringMap(e), Step::Index(Value::String(k))) => {
                                let _ = write!(chain, ".get({k:?})");
                                &e.element
                            },
                            _ => return Ok(unsupported("the path does not match the schema")),
                        };
                    }
                    let t = self.rust_type(m, hint, scope);
                    let leaf = unwrap_option(cur);
                    if matches!(leaf, Maskoid::Record(_) | Maskoid::List(_) | Maskoid::Set(_) | Maskoid::StringMap(_)) {
                        self.refs_trait = true;
                        return Ok((format!("::adastra::Field::<{t}>::expr({chain}.all().expr)"), Kind::Exact(t)));
                    }
                    let x = self.rust_type(leaf, "", scope);
                    let optional = matches!(cur, Maskoid::Option(_));
                    return Ok(if t == x && optional {
                        (format!("{chain}.required()"), Kind::Exact(x))
                    } else if t == x || t == format!("Option<{x}>") {
                        let r = if optional {
                            format!("Option<{x}>")
                        } else {
                            x
                        };
                        (chain, Kind::Exact(r))
                    } else {
                        self.notes.push(format!("{what}: {original} has type {x}, the attribute {t}; retyped"));
                        (format!("::adastra::Field::<{t}>::expr({chain}.expr)"), Kind::Exact(t))
                    });
                }
            }
            if s.contains("$${") || s.contains("%%{") {
                let s = Value::String(s.replace("$${", "${").replace("%%{", "%{"));
                self.from_state = true;
                let out = self.render(m, &s, hint, scope, what);
                self.from_state = false;
                return out;
            }
        }
        let mismatch = |want: &str| todo(&format!("{what}: expected {want}, Terraform has {v}"));
        return Ok(match m {
            Maskoid::Option(e) => {
                if v.is_null() {
                    let t = self.rust_type(m, hint, scope);
                    return Ok((format!("::adastra::Field::<{t}>::null()"), Kind::Exact(t)));
                }
                match self.render(&e.element, v, hint, scope, what)? {
                    (code, Kind::Companion(name)) => {
                        (format!("::adastra::Field::<{name}>::from({code})"), Kind::Exact(name))
                    },
                    other => other,
                }
            },
            Maskoid::String(_) | Maskoid::ConstString(_) => match v {
                Value::String(s) => (format!("{s:?}"), Kind::Literal),
                Value::Number(_) | Value::Bool(_) => (format!("{:?}", v.to_string()), Kind::Literal),
                _ => mismatch("a string"),
            },
            Maskoid::Int(_) => match v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                Some(n) => (format!("{n}i64"), Kind::Literal),
                None => mismatch("an integer"),
            },
            Maskoid::Float(_) => match v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                Some(n) => (format!("{n:?}f64"), Kind::Literal),
                None => mismatch("a number"),
            },
            Maskoid::Bool(_) => match v.as_bool().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                Some(b) => (b.to_string(), Kind::Literal),
                None => mismatch("a bool"),
            },
            Maskoid::Any(_) | Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
                (format!("::serde_json::json!({v})"), Kind::Literal)
            },
            Maskoid::Null(_) => ("::adastra::Field::<()>::null()".to_string(), Kind::Exact("()".to_string())),
            Maskoid::Tuple(_) => {
                let t = self.rust_type(m, hint, scope);
                (format!("::adastra::Field::<{t}>::lit(::serde_json::json!({v}))"), Kind::Exact(t))
            },
            Maskoid::List(e) | Maskoid::Set(e) => {
                let items = match v {
                    Value::Array(a) => a.iter().collect::<Vec<_>>(),
                    Value::Object(_) => vec![v],
                    _ => return Ok(mismatch("a list")),
                };
                let el = self.rust_type(&e.element, hint, scope);
                let t = format!("Vec<{el}>");
                if items.is_empty() {
                    return Ok((format!("::adastra::Field::<{t}>::lit(::serde_json::json!([]))"), Kind::Exact(t)));
                }
                let mut rendered = Vec::new();
                for (i, item) in items.into_iter().enumerate() {
                    rendered.push(self.render(&e.element, item, hint, scope, &format!("{what}[{i}]"))?);
                }
                let codes = self.uniform(rendered, &el);
                (format!("::adastra::Field::<{el}>::list([{}])", codes.join(", ")), Kind::Exact(t))
            },
            Maskoid::StringMap(e) => {
                let Value::Object(o) = v else {
                    return Ok(mismatch("a map"));
                };
                let el = self.rust_type(&e.element, hint, scope);
                let t = format!("::std::collections::BTreeMap<String, {el}>");
                if o.is_empty() {
                    return Ok(
                        (format!("::adastra::Field::<{t}>::lit(::serde_json::json!({{}}))"), Kind::Exact(t)),
                    );
                }
                let mut rendered = Vec::new();
                for (k, item) in o {
                    rendered.push(self.render(&e.element, item, hint, scope, &format!("{what}.{k}"))?);
                }
                let codes = self.uniform(rendered, &el);
                let entries: Vec<String> = o.keys().zip(codes).map(|(k, c)| format!("({k:?}, {c})")).collect();
                (format!("::adastra::Field::<{el}>::map([{}])", entries.join(", ")), Kind::Exact(t))
            },
            Maskoid::Record(_) => {
                let v = match v {
                    Value::Array(a) if a.len() == 1 => &a[0],
                    other => other,
                };
                let Value::Object(o) = v else {
                    return Ok(mismatch("an object"));
                };
                let name = format!("{hint}Input");
                self.use_(scope, &name);
                (self.record(m, o, &name, scope, what)?, Kind::Companion(name))
            },
        });
    }

    fn rust_type(&mut self, m: &Maskoid, hint: &str, scope: &str) -> String {
        return match m {
            Maskoid::Any(_) => "::adastra::Json".to_string(),
            Maskoid::Null(_) => "()".to_string(),
            Maskoid::String(_) | Maskoid::ConstString(_) => "String".to_string(),
            Maskoid::Int(_) => "i64".to_string(),
            Maskoid::Float(_) => "f64".to_string(),
            Maskoid::Bool(_) => "bool".to_string(),
            Maskoid::Option(e) => format!("Option<{}>", self.rust_type(&e.element, hint, scope)),
            Maskoid::List(e) | Maskoid::Set(e) => format!("Vec<{}>", self.rust_type(&e.element, hint, scope)),
            Maskoid::StringMap(e) => {
                format!("::std::collections::BTreeMap<String, {}>", self.rust_type(&e.element, hint, scope))
            },
            Maskoid::Tuple(t) => {
                let mut out = String::from("(");
                for (i, el) in t.elements.iter().enumerate() {
                    out.push_str(&self.rust_type(&el.maskoid, &format!("{hint}{i}"), scope));
                    out.push_str(", ");
                }
                out.push(')');
                out
            },
            Maskoid::Record(_) => {
                let name = format!("{hint}Input");
                self.use_(scope, &name);
                name
            },
            Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => "::adastra::Json".to_string(),
        };
    }

    fn uniform(&mut self, rendered: Vec<(String, Kind)>, el: &str) -> Vec<String> {
        let kinds: Vec<&Kind> = rendered.iter().map(|(_, k)| k).filter(|k| **k != Kind::Diverge).collect();
        if kinds.windows(2).all(|w| w[0] == w[1]) {
            return rendered.into_iter().map(|(c, _)| c).collect();
        }
        return rendered.into_iter().map(|(c, k)| as_field(c, &k, el)).collect();
    }

    fn use_(&mut self, path: &str, name: &str) {
        self.uses.entry(path.to_string()).or_default().insert(name.to_string());
    }
}

pub fn generate(
    schemas: &[Schemas],
    config: Option<&Value>,
    state: Option<&[TfInstance]>,
) -> Result<Generated, SchemaError> {
    let mut types = BTreeMap::new();
    for s in schemas {
        let provider_json =
            |d: &ResourceDescription| serde_json::to_value(&d.provider).expect("a shape serializes");
        let shared =
            s.descs.first().filter(|first| s.descs.iter().all(|d| provider_json(d) == provider_json(first)));
        for d in &s.descs {
            types.insert(d.resource_type.clone(), Type {
                desc: d,
                module: format!("self::{}", s.module),
                shared: shared.map(|f| format!("{}Provider", camel(&f.provider_name))),
            });
        }
    }
    let mut notes = Vec::new();
    let found = found(config, state, &mut notes)?;
    let missing: BTreeSet<String> =
        found.iter().map(|f| f.address.type_key()).filter(|t| !types.contains_key(t)).collect();
    if !missing.is_empty() {
        return Err(
            SchemaError(format!("no description for {}", missing.into_iter().collect::<Vec<_>>().join(", "))),
        );
    }
    let mut short_count: BTreeMap<(Vec<(String, Option<String>)>, String), BTreeSet<String>> = BTreeMap::new();
    for Found { address: a, .. } in &found {
        short_count.entry((a.module.clone(), a.name.clone())).or_default().insert(a.type_key());
    }
    let mut g = Gen {
        types: types,
        config: config,
        from_state: config.is_none(),
        res: Vec::new(),
        by_address: BTreeMap::new(),
        progress: Vec::new(),
        used: Vec::new(),
        bodies: Vec::new(),
        order: Vec::new(),
        uses: BTreeMap::new(),
        refs_trait: false,
        notes: notes,
        providers: BTreeMap::new(),
        names: BTreeSet::new(),
        decls: Vec::new(),
        depth: 0,
    };
    for Found { address, body, provider, .. } in found {
        let segment = |name: &str, index: &Option<String>| -> String {
            let index = index.as_ref().map(|i| format!("[{}]", i.trim_matches('"'))).unwrap_or_default();
            return format!("{name}{index}").replace('/', "_");
        };
        let mut segs: Vec<String> = address.module.iter().map(|(m, i)| segment(m, i)).collect();
        let leaf = if short_count[&(address.module.clone(), address.name.clone())].len() == 1 {
            address.name.clone()
        } else if address.data {
            format!("data.{}.{}", address.resource_type, address.name)
        } else {
            format!("{}.{}", address.resource_type, address.name)
        };
        segs.push(segment(&leaf, &address.index));
        let h = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(address.to_string()));
        let id = format!("{}-{}-{}-{}-{}", &h[0 .. 8], &h[8 .. 12], &h[12 .. 16], &h[16 .. 20], &h[20 .. 32]);
        let var = g.fresh(&segs.join("_"));
        g.by_address.insert(address.to_string(), g.res.len());
        g.res.push(Res {
            address: address,
            body: body,
            provider: provider,
            id: id,
            var: var,
        });
        g.progress.push(0);
        g.used.push(false);
    }
    g.bodies = vec![
        String::new();
        g.res.len()
    ];
    for i in 0 .. g.res.len() {
        g.emit(i)?;
    }
    if g.from_state {
        g
            .notes
            .push(
                "the state holds values, not references: replace literals that name other resources with their refs".to_string(),
            );
    }
    let mut o = String::new();
    let _ = writeln!(o, "// Generated by exterra-adastra-migrate from Terraform {}.", if config.is_some() {
        "configuration"
    } else {
        "state"
    });
    let _ =
        writeln!(
            o,
            "// Resolve every todo!() and review the result; this file is a starting point, not a build output."
        );
    let _ = writeln!(o);
    for sc in schemas {
        let _ = writeln!(o, "::exterra_adastra::import!(pub {});", sc.module);
    }
    if !schemas.is_empty() {
        let _ = writeln!(o);
    }
    let mut body = String::new();
    for p in &g.decls {
        let _ = writeln!(body, "    {p}");
    }
    let _ = writeln!(body, "    let mut graph = ::adastra::Graph::new();");
    for &i in &g.order {
        if g.used[i] {
            let _ = writeln!(body, "    let {} = {}", g.res[i].var, g.bodies[i]);
        } else {
            let _ = writeln!(body, "    {}", g.bodies[i]);
        }
    }
    let _ = writeln!(body, "    return graph;");
    let mut tree = UseTree::default();
    if g.refs_trait {
        tree.insert(&["adastra", "Refs"]);
    }
    for (path, names) in &g.uses {
        for n in names {
            let used = body.match_indices(n.as_str()).any(|(at, _)| {
                let before = body[..at].chars().next_back();
                let after = body[at + n.len()..].chars().next();
                return [before, after].iter().all(|c| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_'));
            });
            if used {
                let mut segs: Vec<&str> = path.split("::").collect();
                segs.push(n);
                tree.insert(&segs);
            }
        }
    }
    if !tree.0.is_empty() {
        let _ = writeln!(o, "use {};", tree.group(0));
    }
    let _ = writeln!(o);
    let _ =
        writeln!(
            o,
            "/// Node ids and the Terraform addresses they were migrated from, for `exterra_adastra::adopt`."
        );
    let _ = writeln!(o, "pub fn terraform_addresses() -> Vec<(::adastra::NodeId, &'static str)> {{");
    let _ = writeln!(o, "    return vec![");
    for r in &g.res {
        let _ = writeln!(o, "        (::adastra::NodeId::new({:?}), {:?}),", r.id, r.address.to_string());
    }
    let _ = writeln!(o, "    ];");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "pub fn graph() -> ::adastra::Graph {{");
    o.push_str(&body);
    let _ = writeln!(o, "}}");
    let mut build = String::new();
    let _ = writeln!(build, "// Generated by exterra-adastra-migrate.");
    let _ = writeln!(build, "fn main() {{");
    for sc in schemas {
        let names: Vec<String> = sc.descs.iter().map(|d| format!("{:?}", d.resource_type)).collect();
        let _ =
            writeln!(
                build,
                "    ::exterra_adastra::generate(::std::path::Path::new(\"{PROVIDERS_DIR}/{0}\"), {0:?}, &[{1}]).unwrap();",
                sc.module,
                names.join(", ")
            );
    }
    let _ = writeln!(build, "}}");
    return Ok(Generated {
        code: o,
        build: build,
        notes: g.notes,
    });
}

#[derive(Clone, Debug, Default)]
pub struct Generated {
    pub build: String,
    pub code: String,
    pub notes: Vec<String>,
}

fn index_text(v: &Value) -> Option<String> {
    return match v {
        Value::Number(_) | Value::String(_) => Some(v.to_string()),
        _ => None,
    };
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Companion(String),
    Diverge,
    Exact(String),
    Literal,
}

fn literal(e: &Expr) -> Option<Value> {
    return match e {
        Expr::Lit(v) => v.to_json(),
        Expr::Ref(_) => None,
        Expr::List(items) => items.iter().map(literal).collect::<Option<Vec<_>>>().map(Value::Array),
        Expr::Map(m) => {
            m
                .iter()
                .map(|(k, v)| literal(v).map(|v| (k.clone(), v)))
                .collect::<Option<Map<_, _>>>()
                .map(Value::Object)
        },
    };
}

fn objects(v: Option<&Value>) -> Vec<&Map<String, Value>> {
    return match v {
        Some(Value::Object(m)) => vec![m],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).collect(),
        _ => Vec::new(),
    };
}

pub fn providers(
    config: Option<&Value>,
    state: Option<&[TfInstance]>,
    lock: &str,
) -> Result<Vec<(ProviderSource, Vec<String>)>, SchemaError> {
    let mut locked = BTreeMap::new();
    let mut current = None;
    for line in lock.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("provider \"") {
            current = rest.split('"').next().map(str::to_string);
        } else if let (Some(p), Some(v)) = (&current, line.strip_prefix("version").map(str::trim)) &&
            let Some(v) = v.strip_prefix('=').map(|v| v.trim().trim_matches('"')) {
            locked.insert(p.clone(), v.to_string());
        }
    }
    let wanted = config.and_then(|c| {
        return objects(c.pointer("/terraform"))
            .into_iter()
            .find_map(|t| t.get("required_providers"))
            .and_then(|r| objects(Some(r)).into_iter().next());
    });
    let mut by_source: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for f in found(config, state, &mut Vec::new())? {
        by_source.entry(f.source).or_default().insert(f.address.type_key());
    }
    let mut out = Vec::new();
    for (source, types) in by_source {
        let exact = wanted.into_iter().flat_map(|w| w.values()).find_map(|p| {
            let s = p["source"].as_str()?;
            let v = p["version"].as_str()?.trim().trim_start_matches('=').trim();
            let full = s.matches('/').count() == 1 && source == format!("{DEFAULT_REGISTRY}/{s}") || source == s;
            return (full && !v.is_empty() &&
                v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')).then(|| v.to_string());
        });
        let Some(version) = locked.get(&source).cloned().or(exact) else {
            return Err(
                SchemaError(
                    format!(
                        "no exact version for {source}: run `terraform init` to write .terraform.lock.hcl, or pin it in required_providers"
                    ),
                ),
            );
        };
        out.push((ProviderSource::new(&source, &version)?, types.into_iter().collect()));
    }
    return Ok(out);
}

pub fn read_state(v: &Value) -> Result<Vec<TfInstance>, SchemaError> {
    let mut out = Vec::new();
    if v.get("version").and_then(Value::as_u64) == Some(4) {
        for r in v["resources"].as_array().into_iter().flatten() {
            let module = match r.get("module").and_then(Value::as_str) {
                Some(m) => Address::parse(&format!("{m}.x.x"))?.module,
                None => Vec::new(),
            };
            let text = |k: &str| -> Result<String, SchemaError> {
                return r
                    .get(k)
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| SchemaError(format!("state resource lacks string `{k}`: {r}")));
            };
            let provider_text = text("provider")?;
            let (provider, alias) = match traversal(&provider_text).as_deref() {
                Some([Step::Name(p), Step::Index(Value::String(a))]) if p == "provider" => (a.clone(), None),
                Some([Step::Name(p), Step::Index(Value::String(a)), Step::Name(alias)]) if p == "provider" => {
                    (a.clone(), Some(alias.clone()))
                },
                _ => return Err(SchemaError(format!("state resource has provider {provider_text:?}"))),
            };
            for inst in r["instances"].as_array().into_iter().flatten() {
                out.push(TfInstance {
                    address: Address {
                        module: module.clone(),
                        data: text("mode")? == "data",
                        resource_type: text("type")?,
                        name: text("name")?,
                        index: inst.get("index_key").and_then(index_text),
                    },
                    provider: provider.clone(),
                    alias: alias.clone(),
                    schema_version: inst.get("schema_version").and_then(Value::as_i64).unwrap_or(0),
                    attributes: inst.get("attributes").cloned().unwrap_or(Value::Null),
                    private: inst.get("private").and_then(Value::as_str).unwrap_or_default().to_string(),
                });
            }
        }
        return Ok(out);
    }
    if v.get("format_version").is_none() {
        return Err(
            SchemaError(
                "not a Terraform state: expected a version 4 state file (`terraform state pull`) or `terraform show -json` output".to_string(),
            ),
        );
    }
    let mut modules: Vec<&Value> = v.pointer("/values/root_module").into_iter().collect();
    while let Some(m) = modules.pop() {
        modules.extend(m["child_modules"].as_array().into_iter().flatten());
        for r in m["resources"].as_array().into_iter().flatten() {
            let address =
                r["address"].as_str().ok_or_else(|| SchemaError(format!("resource lacks `address`: {r}")))?;
            out.push(TfInstance {
                address: Address::parse(address)?,
                provider: r["provider_name"].as_str().unwrap_or_default().to_string(),
                alias: None,
                schema_version: r["schema_version"].as_i64().unwrap_or(0),
                attributes: r["values"].clone(),
                private: String::new(),
            });
        }
    }
    out.sort_by_key(|i| i.address.to_string());
    return Ok(out);
}

struct Res<'a> {
    address: Address,
    body: &'a Map<String, Value>,
    id: String,
    provider: (String, Option<String>),
    var: String,
}

pub struct Schemas {
    pub descs: Vec<ResourceDescription>,
    pub module: String,
}

fn shape(e: &Expr) -> Value {
    return match e {
        Expr::Lit(v) => v.to_json().unwrap_or(Value::Null),
        Expr::Ref(_) => Value::Null,
        Expr::List(items) => Value::Array(items.iter().map(shape).collect()),
        Expr::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), shape(v))).collect()),
    };
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Index(Value),
    Name(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TfInstance {
    pub address: Address,
    pub alias: Option<String>,
    pub attributes: Value,
    pub private: String,
    pub provider: String,
    pub schema_version: i64,
}

fn todo(msg: &str) -> (String, Kind) {
    return (format!("todo!({msg:?})"), Kind::Diverge);
}

pub fn traversal(s: &str) -> Option<Vec<Step>> {
    let name_len =
        |r: &str| r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(r.len());
    let mut rest = s.trim();
    let n = name_len(rest);
    if n == 0 {
        return None;
    }
    let mut out = vec![Step::Name(rest[..n].to_string())];
    rest = &rest[n..];
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let n = name_len(r);
            if n == 0 {
                return None;
            }
            out.push(match r[..n].parse::<u64>() {
                Ok(i) => Step::Index(Value::from(i)),
                Err(_) => Step::Name(r[..n].to_string()),
            });
            rest = &r[n..];
        } else if let Some(r) = rest.strip_prefix('[') {
            let r = r.trim_start();
            let (index, after) = if r.starts_with('"') {
                let mut stream = serde_json::Deserializer::from_str(r).into_iter::<Value>();
                let v = stream.next()?.ok()?;
                (v, &r[stream.byte_offset()..])
            } else {
                let n = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                (Value::from(r[..n].parse::<u64>().ok()?), &r[n..])
            };
            out.push(Step::Index(index));
            rest = after.trim_start().strip_prefix(']')?;
        } else {
            return None;
        }
    }
    return Some(out);
}

struct Type<'a> {
    desc: &'a ResourceDescription,
    module: String,
    shared: Option<String>,
}

fn unwrap_interpolation(s: &str) -> &str {
    return s.strip_prefix("${").and_then(|r| r.strip_suffix('}')).unwrap_or(s);
}

#[derive(Default)]
struct UseTree(BTreeMap<String, UseTree>);

impl UseTree {
    fn group(&self, depth: usize) -> String {
        let pad = "    ".repeat(depth + 1);
        let items: Vec<String> = self.0.iter().map(|(seg, child)| child.item(seg, depth + 1)).collect();
        return format!("{{\n{pad}{},\n{}}}", items.join(&format!(",\n{pad}")), "    ".repeat(depth));
    }

    fn insert(&mut self, segs: &[&str]) {
        if let Some((first, rest)) = segs.split_first() {
            self.0.entry(first.to_string()).or_default().insert(rest);
        }
    }

    fn item(&self, seg: &str, depth: usize) -> String {
        return match self.0.iter().collect::<Vec<_>>().as_slice() {
            [] => seg.to_string(),
            [(next, child)] => format!("{seg}::{}", child.item(next, depth)),
            _ => format!("{seg}::{}", self.group(depth)),
        };
    }
}
