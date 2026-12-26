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
            render,
        },
        schema::{
            DATA_PREFIX,
            DEFAULT_REGISTRY,
            EPHEMERAL_PREFIX,
            Maskoid,
            ProviderSource,
            ResourceDescription,
            SchemaError,
            fields,
            unwrap_option,
        },
    },
    proc_macro2::{
        Literal,
        TokenStream,
    },
    quote::{
        format_ident,
        quote,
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
        fmt,
        path::{
            Path,
            PathBuf,
        },
    },
};

const PROVIDERS_DIR: &str = "providers";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub index: Option<String>,
    pub mode: Mode,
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
        let mode = match name(i).as_deref() {
            Some("data") => Mode::Data,
            Some("ephemeral") => Mode::Ephemeral,
            _ => Mode::Managed,
        };
        i += usize::from(mode != Mode::Managed);
        let (Some(resource_type), Some(n)) = (name(i), name(i + 1)) else {
            return Err(bad());
        };
        let at = index(i + 2);
        if steps.len() != i + 2 + usize::from(at.is_some()) {
            return Err(bad());
        }
        return Ok(Address {
            module: module,
            mode: mode,
            resource_type: resource_type,
            name: n,
            index: at,
        });
    }

    pub fn type_key(&self) -> String {
        return format!("{}{}", self.mode.prefix(), self.resource_type);
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (m, i) in &self.module {
            write!(f, "module.{m}{}.", i.as_ref().map(|i| format!("[{i}]")).unwrap_or_default())?;
        }
        f.write_str(self.mode.prefix())?;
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
        for inst in instances.iter().filter(|i| i.address.mode == Mode::Managed) {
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
            fn shape(e: &Expr) -> Value {
                return match e {
                    Expr::Lit(v) => v.to_json().unwrap_or(Value::Null),
                    Expr::Ref(_) => Value::Null,
                    Expr::List(items) => Value::Array(items.iter().map(shape).collect()),
                    Expr::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), shape(v))).collect()),
                };
            }

            let waiting: BTreeSet<&NodeId> = pending.iter().map(|(_, d)| &d.id).collect();
            let pos = pending.iter().position(|(_, d)| {
                let mut deps = d.inputs.ref_nodes();
                deps.extend(d.delete_params.ref_nodes());
                deps.extend(d.provider_config.ref_nodes());
                return deps.iter().all(|n| n == &d.id || !waiting.contains(n));
            }).unwrap_or(0);
            let (inst, def) = pending.remove(pos);
            let id = json!({
                "state": {
                    "attributes": inst.attributes,
                    "schema_version": inst.schema_version,
                    "private": inst.private,
                },
                "shape": shape(&def.inputs),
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
        let descs = crate::fetch::describe(binary, &source.name, Some(&names)).await?;
        if schemas.iter().any(|s| s.module == source.name) {
            anyhow::bail!(
                "two providers are named {}; rename one in the generated build.rs and graph.rs",
                source.name
            );
        }
        downloads.push(
            format!(
                "exterra-adastra-download --signers adastra-signers.json --add-signer --download-to {PROVIDERS_DIR} --add {}",
                source.reference()
            ),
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
         register them at run time with graph::<provider>::register(&host, &mut registry, Path::new(\"{PROVIDERS_DIR}/<provider>\")), and the environment variables with graph::register_env(&mut registry)\n\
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
    for (key, mode) in [("data", Mode::Data), ("ephemeral", Mode::Ephemeral), ("resource", Mode::Managed)] {
        for by_type in objects(c.get(key)) {
            for (t, by_name) in by_type {
                for (n, body) in objects(Some(by_name)).into_iter().flat_map(|m| m.iter()) {
                    let Some(body) = objects(Some(body)).into_iter().next() else {
                        continue;
                    };
                    let address = Address {
                        module: Vec::new(),
                        mode: mode,
                        resource_type: t.clone(),
                        name: n.clone(),
                        index: None,
                    };
                    if body.contains_key("count") || body.contains_key("for_each") {
                        notes.push(format!("{address}: count and for_each are not translated; left out"));
                        continue;
                    }
                    let provider = match body.get("provider").and_then(Value::as_str).map(unwrap_interpolation) {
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

pub fn generate(
    schemas: &[Schemas],
    config: Option<&Value>,
    state: Option<&[TfInstance]>,
) -> Result<Generated, SchemaError> {
    #[derive(Clone, Debug, PartialEq)]
    enum Kind {
        Companion(String),
        Diverge,
        Exact(String),
        Literal,
    }

    fn as_field(code: TokenStream, kind: &Kind, target: &TokenStream) -> TokenStream {
        return match kind {
            Kind::Exact(x) if *x == target.to_string() => code,
            Kind::Diverge => code,
            _ => quote!(#code.into()),
        };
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

    struct Res<'a> {
        address: Address,
        body: &'a Map<String, Value>,
        id: String,
        provider: (String, Option<String>),
        var: String,
    }

    fn todo(msg: &str) -> (TokenStream, Kind) {
        return (quote!(todo!(#msg)), Kind::Diverge);
    }

    struct Type {
        applied: Maskoid,
        desc: std::rc::Rc<ResourceDescription>,
        module: String,
        shared: Option<String>,
    }

    struct Gen<'a> {
        bodies: Vec<TokenStream>,
        by_address: BTreeMap<String, usize>,
        config: Option<&'a Value>,
        decls: Vec<TokenStream>,
        depth: usize,
        env_types: Vec<TokenStream>,
        from_state: bool,
        names: BTreeSet<String>,
        notes: Vec<String>,
        order: Vec<usize>,
        progress: Vec<u8>,
        providers: BTreeMap<(String, Option<String>, String), String>,
        res: Vec<Res<'a>>,
        types: BTreeMap<String, Type>,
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
            let desc = ty.desc.clone();
            let name = camel(&desc.resource_type);
            let scope = ty.module.clone();
            self.use_(&scope, &format!("Build{name}"));
            let provider: TokenStream = 'provider: {
                let (local, alias) = self.res[i].provider.clone();
                let ty = &self.types[&self.res[i].address.type_key()];
                let desc = ty.desc.clone();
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
                    let was = std::mem::replace(&mut self.from_state, false);
                    let out = self.record(&desc.provider, &body, &name, &module, &label);
                    self.from_state = was;
                    let out = out?;
                    break 'provider quote!(#out.into());
                };
                let key = (local.clone(), alias.clone(), module.clone());
                if let Some(var) = self.providers.get(&key) {
                    let var = format_ident!("{var}");
                    break 'provider quote!(#var.clone());
                }
                let var = self.fresh(&match &alias {
                    Some(a) => format!("{local}_{a}"),
                    None => local.clone(),
                });
                let was = std::mem::replace(&mut self.from_state, false);
                let code = self.record(&desc.provider, &body, &shared, &module, &label);
                self.from_state = was;
                let code = code?;
                let var_ident = format_ident!("{var}");
                let shared = format_ident!("{shared}");
                self.decls.push(quote!(let #var_ident: :: adastra:: Field <#shared > = #code.into();));
                self.providers.insert(key, var);
                break 'provider quote!(#var_ident.clone());
            };
            let self_id = self.res[i].id.clone();
            let mut required = TokenStream::new();
            let mut optional = TokenStream::new();
            let inputs = format!("{name}Inputs");
            let params = fields(&desc.params, &what)?;
            for f in &params {
                let field_what = format!("{what}.{}", f.name);
                let hint = format!("{inputs}{}", camel(f.name));
                let v = body.get(f.name).unwrap_or(&Value::Null);
                let state_skip = self.from_state && (f.name == "id" || (f.optional && (empty(v))));
                let (code, kind) = if v.is_null() || state_skip {
                    if f.optional {
                        continue;
                    }
                    todo(&format!("{field_what} is required"))
                } else if self.from_state && (f.sensitive || f.write_only) {
                    self.env(f.maskoid, &env_name(&field_what), &hint, &scope, &field_what)
                } else {
                    self.render(f.maskoid, v, &hint, &scope, &field_what)?
                };
                let (code, kind) = if f.write_only {
                    let t = self.rust_type(f.maskoid, &hint, &scope);
                    let value = as_field(code, &kind, &t);
                    (quote!({
                        let value: :: adastra:: Field <#t > = #value;
                        value.to_ephemeral()
                    }), Kind::Exact(quote!(:: adastra:: Ephemeral <#t >).to_string()))
                } else {
                    (code, kind)
                };
                if f.optional {
                    let setter = format_ident!("{}", ident(&format!("set_{}", f.name), &[]));
                    optional.extend(quote!(.#setter(#code)));
                } else {
                    let t = self.rust_type(f.maskoid, &hint, &scope);
                    let t = if f.write_only {
                        quote!(:: adastra:: Ephemeral <#t >)
                    } else {
                        t
                    };
                    let field = format_ident!("{}", ident(f.name, &["id", "descriptor", "provider"]));
                    let value = as_field(code, &kind, &t);
                    required.extend(quote!(#field: #value,));
                }
            }
            let build_name = format_ident!("Build{name}");
            let mut s = quote!{
                #build_name {
                    id: :: adastra:: NodeId:: new(#self_id),
                    descriptor: #what.into(),
                    provider: #provider,
                    #required
                }
                .build() #optional
            };
            let mut with = TokenStream::new();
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
                            let dep_id = &self.res[dep].id;
                            with.extend(
                                quote!(.after(:: adastra:: EventRef:: Node(:: adastra:: NodeId:: new(#dep_id)))),
                            );
                        },
                        None => self.notes.push(format!("{what}: depends_on {d} is not a translated resource")),
                    }
                }
                for l in objects(body.get("lifecycle")) {
                    for (k, v) in l {
                        match (k.as_str(), v) {
                            ("create_before_destroy", Value::Bool(true)) => {
                                with.extend(
                                    quote!(
                                        .previous_delete_after(
                                            :: adastra:: EventRef:: Node(:: adastra:: NodeId:: new(#self_id))
                                        )
                                    ),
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
                                            with.extend(
                                                quote!(
                                                    .policy(::adastra::Pattern::root(), ::adastra::ChangePolicy::Inert)
                                                ),
                                            )
                                        },
                                        Some(a) if traversal(a).is_some_and(|t| t.len() == 1) => {
                                            with.extend(quote!(.policy(#a, ::adastra::ChangePolicy::Inert)));
                                        },
                                        _ => self
                                            .notes
                                            .push(format!("{what}: ignore_changes {item} is not translated")),
                                    }
                                }
                            },
                            ("prevent_destroy", Value::Bool(true)) => {
                                self
                                    .notes
                                    .push(format!("{what}: prevent_destroy; pass the node to Options::protect"))
                            },
                            _ => self.notes.push(format!("{what}: lifecycle {k} is not translated")),
                        }
                    }
                }
            }
            s.extend(with);
            s.extend(quote!(.add(&mut graph)));
            self.bodies[i] = s;
            self.progress[i] = 2;
            self.order.push(i);
            return Ok(());
        }

        fn env(&mut self, m: &Maskoid, var: &str, hint: &str, scope: &str, what: &str) -> (TokenStream, Kind) {
            let note = format!("{what}: read from ${var}");
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
            let t = self.rust_type(m, hint, scope);
            if !self.env_types.iter().any(|seen| seen.to_string() == t.to_string()) {
                self.env_types.push(t.clone());
            }
            return (quote!(:: adastra:: Field::<#t >:: env(&mut graph, #var)), Kind::Exact(t.to_string()));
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
        ) -> Result<TokenStream, SchemaError> {
            self.use_(scope, &format!("Build{name}"));
            let mut required = TokenStream::new();
            let mut optional = TokenStream::new();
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
                if f.optional {
                    let setter = format_ident!("{}", ident(&format!("set_{}", f.name), &[]));
                    optional.extend(quote!(.#setter(#code)));
                } else {
                    let field = format_ident!("{}", ident(f.name, &[]));
                    let value = as_field(code, &kind, &t);
                    required.extend(quote!(#field: #value,));
                }
            }
            for k in o.keys() {
                if !k.starts_with("//") && !fs.iter().any(|f| f.name == k) {
                    self.notes.push(format!("{what}.{k}: not in the schema; left out"));
                }
            }
            let build_name = format_ident!("Build{name}");
            return Ok(quote!(#build_name {
                #required
            } .build() #optional));
        }

        fn render(
            &mut self,
            m: &Maskoid,
            v: &Value,
            hint: &str,
            scope: &str,
            what: &str,
        ) -> Result<(TokenStream, Kind), SchemaError> {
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
                                    .and_then(
                                        |c| objects(c.get("locals")).into_iter().find_map(|l| l.get(name)),
                                    ),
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
                            "data" | "ephemeral" => (
                                name_at(1).zip(name_at(2)).map(|(t, n)| format!("{root}.{t}.{n}")),
                                3,
                            ),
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
                        let applied = self.types[&self.res[dep].address.type_key()].applied.clone();
                        let var = format_ident!("{}", self.res[dep].var);
                        let mut chain = quote!(#var);
                        let mut base = quote!(:: adastra:: Refs:: base(&#var).clone());
                        let mut through_option = false;
                        let mut cur: &Maskoid = &applied;
                        for step in &steps[rest..] {
                            through_option |= matches!(cur, Maskoid::Option(_));
                            cur = match (unwrap_option(cur), step) {
                                (Maskoid::Record(r), Step::Name(k)) |
                                (Maskoid::Record(r), Step::Index(Value::String(k))) => {
                                    let Some(f) = r.fields.get(k) else {
                                        return Ok(unsupported(&format!("{k} is not an attribute")));
                                    };
                                    let accessor = format_ident!("{}", ident(k, &[]));
                                    chain.extend(quote!(.#accessor()));
                                    base.extend(quote!(.key(#k)));
                                    &f.maskoid
                                },
                                (record @ Maskoid::Record(_), Step::Index(Value::Number(n))) if
                                    n.as_u64() == Some(0) => {
                                    record
                                },
                                (Maskoid::List(e), Step::Index(Value::Number(n))) => {
                                    let n = Literal::u64_unsuffixed(n.as_u64().unwrap_or_default());
                                    chain.extend(quote!(.get(#n)));
                                    base.extend(quote!(.index(#n)));
                                    &e.element
                                },
                                (Maskoid::StringMap(e), Step::Name(k)) |
                                (Maskoid::StringMap(e), Step::Index(Value::String(k))) => {
                                    chain.extend(quote!(.get(#k)));
                                    base.extend(quote!(.key(#k)));
                                    &e.element
                                },
                                _ => return Ok(unsupported("the path does not match the schema")),
                            };
                        }
                        let t = self.rust_type(m, hint, scope);
                        let leaf = unwrap_option(cur);
                        let x = self.rust_type(leaf, "", scope);
                        let optional = matches!(cur, Maskoid::Option(_));
                        let aggregate =
                            matches!(
                                leaf,
                                Maskoid::Record(_) | Maskoid::List(_) | Maskoid::Set(_) | Maskoid::StringMap(_)
                            );
                        let as_present = through_option || (optional && t.to_string() == x.to_string());
                        let ephemeral = self.res[dep].address.mode == Mode::Ephemeral;
                        if ephemeral {
                            self
                                .notes
                                .push(
                                    format!(
                                        "{what}: {original} reads an ephemeral resource; referenced by path, so the type is not checked"
                                    ),
                                );
                        }
                        if as_present || aggregate || ephemeral {
                            if as_present && !ephemeral {
                                self
                                    .notes
                                    .push(
                                        format!(
                                            "{what}: {original} reads an optional attribute as present; referenced by path, so the type is not checked"
                                        ),
                                    );
                            }
                            return Ok((quote!(#base.to_field::<#t >()), Kind::Exact(t.to_string())));
                        }
                        let option_x = quote!(Option <#x >);
                        return Ok(if t.to_string() == x.to_string() || t.to_string() == option_x.to_string() {
                            let r = if optional {
                                option_x
                            } else {
                                x
                            };
                            (chain, Kind::Exact(r.to_string()))
                        } else {
                            self.notes.push(format!("{what}: {original} has type {x}, the attribute {t}; retyped"));
                            (quote!(:: adastra:: Field::<#t >:: expr(#chain.expr)), Kind::Exact(t.to_string()))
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

            fn json(v: &Value) -> TokenStream {
                return match v {
                    Value::Null => quote!(null),
                    Value::Bool(b) => quote!(#b),
                    Value::Number(n) => {
                        let lit = if let Some(i) = n.as_i64() {
                            Literal::i64_unsuffixed(i)
                        } else if let Some(u) = n.as_u64() {
                            Literal::u64_unsuffixed(u)
                        } else {
                            Literal::f64_unsuffixed(n.as_f64().unwrap_or_default())
                        };
                        quote!(#lit)
                    },
                    Value::String(s) => quote!(#s),
                    Value::Array(a) => {
                        let items = a.iter().map(json);
                        quote!([#(#items), *])
                    },
                    Value::Object(o) => {
                        let keys = o.keys();
                        let values = o.values().map(json);
                        quote!({
                            #(#keys: #values),
                            *
                        })
                    },
                };
            }

            let mismatch = |want: &str| todo(&format!("{what}: expected {want}, Terraform has {v}"));
            return Ok(match m {
                Maskoid::Option(e) => {
                    let no_block =
                        matches!(unwrap_option(&e.element), Maskoid::Record(_)) &&
                            v.as_array().is_some_and(|a| a.is_empty());
                    if v.is_null() || no_block {
                        let t = self.rust_type(m, hint, scope);
                        return Ok((quote!(:: adastra:: Field::<#t >:: null()), Kind::Exact(t.to_string())));
                    }
                    match self.render(&e.element, v, hint, scope, what)? {
                        (code, Kind::Companion(name)) => {
                            let name_ident = format_ident!("{name}");
                            (quote!(:: adastra:: Field::<#name_ident >:: from(#code)), Kind::Exact(name))
                        },
                        other => other,
                    }
                },
                Maskoid::String(_) | Maskoid::ConstString(_) => match v {
                    Value::String(s) => (quote!(#s), Kind::Literal),
                    Value::Number(_) | Value::Bool(_) => {
                        let s = v.to_string();
                        (quote!(#s), Kind::Literal)
                    },
                    _ => mismatch("a string"),
                },
                Maskoid::Int(_) => match v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                    Some(n) => {
                        let n = Literal::i64_suffixed(n);
                        (quote!(#n), Kind::Literal)
                    },
                    None => mismatch("an integer"),
                },
                Maskoid::Float(_) => match v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                    Some(n) => {
                        let n = Literal::f64_suffixed(n);
                        (quote!(#n), Kind::Literal)
                    },
                    None => mismatch("a number"),
                },
                Maskoid::Bool(_) => match v.as_bool().or_else(|| v.as_str().and_then(|s| s.parse().ok())) {
                    Some(b) => (quote!(#b), Kind::Literal),
                    None => mismatch("a bool"),
                },
                Maskoid::Any(_) | Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
                    let j = json(v);
                    (quote!(::serde_json::json!(#j)), Kind::Literal)
                },
                Maskoid::Null(_) => (quote!(::adastra::Field::<()>::null()), Kind::Exact(quote!(()).to_string())),
                Maskoid::Tuple(_) => {
                    let t = self.rust_type(m, hint, scope);
                    let j = json(v);
                    (quote!(:: adastra:: Field::<#t >:: lit(::serde_json::json!(#j))), Kind::Exact(t.to_string()))
                },
                Maskoid::List(e) | Maskoid::Set(e) => {
                    let items = match v {
                        Value::Array(a) => a.iter().collect::<Vec<_>>(),
                        Value::Object(_) => vec![v],
                        _ => return Ok(mismatch("a list")),
                    };
                    let el = self.rust_type(&e.element, hint, scope);
                    let (t, build) = match m {
                        Maskoid::Set(_) => (quote!(:: adastra:: Set <#el >), quote!(set)),
                        _ => (quote!(Vec <#el >), quote!(list)),
                    };
                    if items.is_empty() {
                        return Ok(
                            (
                                quote!(:: adastra:: Field::<#t >:: lit(::serde_json::json!([]))),
                                Kind::Exact(t.to_string()),
                            ),
                        );
                    }
                    let mut rendered = Vec::new();
                    for (i, item) in items.into_iter().enumerate() {
                        rendered.push(self.render(&e.element, item, hint, scope, &format!("{what}[{i}]"))?);
                    }
                    let codes = self.uniform(rendered, &el);
                    (quote!(:: adastra:: Field::<#el >::#build([#(#codes), *])), Kind::Exact(t.to_string()))
                },
                Maskoid::StringMap(e) => {
                    let Value::Object(o) = v else {
                        return Ok(mismatch("a map"));
                    };
                    let el = self.rust_type(&e.element, hint, scope);
                    let t = quote!(::std::collections::BTreeMap < String, #el >);
                    if o.is_empty() {
                        return Ok(
                            (
                                quote!(:: adastra:: Field::<#t >:: lit(::serde_json::json!({ }))),
                                Kind::Exact(t.to_string()),
                            ),
                        );
                    }
                    let mut rendered = Vec::new();
                    for (k, item) in o {
                        rendered.push(self.render(&e.element, item, hint, scope, &format!("{what}.{k}"))?);
                    }
                    let codes = self.uniform(rendered, &el);
                    let keys = o.keys();
                    (quote!(:: adastra:: Field::<#el >:: map([#((#keys, #codes)), *])), Kind::Exact(t.to_string()))
                },
                Maskoid::Record(_) => {
                    let v = match v {
                        Value::Array(a) if a.len() == 1 => &a[0],
                        other => other,
                    };
                    let Value::Object(o) = v else {
                        return Ok(mismatch("an object"));
                    };
                    let name = hint.to_string();
                    self.use_(scope, &name);
                    (self.record(m, o, &name, scope, what)?, Kind::Companion(name))
                },
            });
        }

        fn rust_type(&mut self, m: &Maskoid, hint: &str, scope: &str) -> TokenStream {
            return match m {
                Maskoid::Any(_) => quote!(::adastra::Json),
                Maskoid::Null(_) => quote!(()),
                Maskoid::String(_) | Maskoid::ConstString(_) => quote!(String),
                Maskoid::Int(_) => quote!(i64),
                Maskoid::Float(_) => quote!(f64),
                Maskoid::Bool(_) => quote!(bool),
                Maskoid::Option(e) => {
                    let inner = self.rust_type(&e.element, hint, scope);
                    quote!(Option <#inner >)
                },
                Maskoid::List(e) => {
                    let inner = self.rust_type(&e.element, hint, scope);
                    quote!(Vec <#inner >)
                },
                Maskoid::Set(e) => {
                    let inner = self.rust_type(&e.element, hint, scope);
                    quote!(:: adastra:: Set <#inner >)
                },
                Maskoid::StringMap(e) => {
                    let inner = self.rust_type(&e.element, hint, scope);
                    quote!(::std::collections::BTreeMap < String, #inner >)
                },
                Maskoid::Tuple(t) => {
                    let elements: Vec<TokenStream> =
                        t
                            .elements
                            .iter()
                            .enumerate()
                            .map(|(i, el)| self.rust_type(&el.maskoid, &format!("{hint}{i}"), scope))
                            .collect();
                    quote!((#(#elements,) *))
                },
                Maskoid::Record(_) => {
                    self.use_(scope, hint);
                    let name = format_ident!("{hint}");
                    quote!(#name)
                },
                Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => quote!(::adastra::Json),
            };
        }

        fn uniform(&mut self, rendered: Vec<(TokenStream, Kind)>, el: &TokenStream) -> Vec<TokenStream> {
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

    let mut types = BTreeMap::new();
    for s in schemas {
        let provider_json =
            |d: &ResourceDescription| serde_json::to_value(&d.provider).expect("a shape serializes");
        let shared =
            s.descs.first().filter(|first| s.descs.iter().all(|d| provider_json(d) == provider_json(first)));
        for d in &s.descs {
            let d = d.for_adastra();
            types.insert(d.resource_type.clone(), Type {
                applied: d.applied_state(),
                desc: std::rc::Rc::new(d),
                module: ident(&s.module, &[]),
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
    for f in &found {
        short_count
            .entry((f.address.module.clone(), f.address.name.clone()))
            .or_default()
            .insert(f.address.type_key());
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
        notes: notes,
        providers: BTreeMap::new(),
        names: BTreeSet::new(),
        decls: Vec::new(),
        depth: 0,
        env_types: Vec::new(),
    };
    for f in found {
        let segment = |name: &str, index: &Option<String>| -> String {
            let index = index.as_ref().map(|i| format!("[{}]", i.trim_matches('"'))).unwrap_or_default();
            return format!("{name}{index}").replace('/', "_");
        };
        let mut segs: Vec<String> = f.address.module.iter().map(|(m, i)| segment(m, i)).collect();
        let leaf = if short_count[&(f.address.module.clone(), f.address.name.clone())].len() == 1 {
            f.address.name.clone()
        } else if f.address.mode != Mode::Managed {
            format!("{}{}.{}", f.address.mode.prefix(), f.address.resource_type, f.address.name)
        } else {
            format!("{}.{}", f.address.resource_type, f.address.name)
        };
        segs.push(segment(&leaf, &f.address.index));
        let h = crate::hex(&<sha2::Sha256 as sha2::Digest>::digest(f.address.to_string()));
        let id = format!("{}-{}-{}-{}-{}", &h[0 .. 8], &h[8 .. 12], &h[12 .. 16], &h[16 .. 20], &h[20 .. 32]);
        let var = g.fresh(&segs.join("_"));
        g.by_address.insert(f.address.to_string(), g.res.len());
        g.res.push(Res {
            address: f.address,
            body: f.body,
            provider: f.provider,
            id: id,
            var: var,
        });
        g.progress.push(0);
        g.used.push(false);
    }
    g.bodies = vec![
        TokenStream::new();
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
    let mut body = TokenStream::new();
    body.extend(g.decls.iter().cloned());
    body.extend(quote!(
        let mut graph = ::adastra::Graph::new();
    ));
    for &i in &g.order {
        let b = &g.bodies[i];
        if g.used[i] {
            let var = format_ident!("{}", g.res[i].var);
            body.extend(quote!(let #var = #b;));
        } else {
            body.extend(quote!(#b;));
        }
    }
    body.extend(quote!(
        return graph;
    ));
    let text = body.to_string();
    let mut uses = TokenStream::new();
    for (module, names) in &g.uses {
        for n in names {
            let used = text.match_indices(n.as_str()).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let after = text[at + n.len()..].chars().next();
                return [before, after].iter().all(|c| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_'));
            });
            if used {
                let module = format_ident!("{module}");
                let n = format_ident!("{n}");
                uses.extend(quote!(use self::#module::#n;));
            }
        }
    }
    let modules: Vec<_> = schemas.iter().map(|s| format_ident!("{}", ident(&s.module, &[]))).collect();
    let ids: Vec<&str> = g.res.iter().map(|r| r.id.as_str()).collect();
    let addresses: Vec<String> = g.res.iter().map(|r| r.address.to_string()).collect();
    let env_types = &g.env_types;
    let registry = if env_types.is_empty() {
        format_ident!("_registry")
    } else {
        format_ident!("registry")
    };
    let code = quote!{
        #(
            ::exterra_adastra::import!(pub #modules);
        ) * #uses #[
            doc = " Node ids and the Terraform addresses they were migrated from, for `exterra_adastra::adopt`."
        ] pub fn terraform_addresses() -> Vec <(::adastra::NodeId, &'static str) > {
            return vec![#((:: adastra:: NodeId:: new(#ids), #addresses),) *];
        }
        #[
            doc = " Registers the environment variables `graph` reads."
        ] pub fn register_env(#registry: & mut:: adastra:: Registry) -> Result <(),
        :: adastra:: ApplyError > {
            #(#registry.register(:: adastra:: Env::<#env_types >:: new()) ?;) * return Ok(());
        }
        pub fn graph() -> :: adastra:: Graph {
            #body
        }
    };
    let paths: Vec<String> = schemas.iter().map(|s| format!("{PROVIDERS_DIR}/{}", s.module)).collect();
    let module_names: Vec<&str> = schemas.iter().map(|s| s.module.as_str()).collect();
    let type_names: Vec<Vec<&str>> =
        schemas.iter().map(|s| s.descs.iter().map(|d| d.resource_type.as_str()).collect()).collect();
    let build = quote!{
        fn main() {
            #(:: exterra_adastra:: generate(:: exterra_adastra:: generate:: Generate {
                binary: :: std:: path:: Path:: new(#paths),
                id: #module_names,
                resources: &[#(:: exterra_adastra:: generate:: Resource {
                    id: #type_names,
                    ..Default::default()
                }), *],
                ..Default::default()
            }).unwrap();) *
        }
    };
    return Ok(Generated {
        code: format!(
            "// Generated by exterra-adastra-migrate from Terraform {}.\n// Resolve every todo!() and review the result; this file is a starting point, not a build output.\n\n{}",
            if config.is_some() {
                "configuration"
            } else {
                "state"
            },
            render(code)?
        ),
        build: format!("// Generated by exterra-adastra-migrate.\n{}", render(build)?),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Data,
    Ephemeral,
    Managed,
}

impl Mode {
    fn prefix(self) -> &'static str {
        return match self {
            Mode::Data => DATA_PREFIX,
            Mode::Ephemeral => EPHEMERAL_PREFIX,
            Mode::Managed => "",
        };
    }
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
                        mode: match text("mode")?.as_str() {
                            "data" => Mode::Data,
                            _ => Mode::Managed,
                        },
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

pub struct Schemas {
    pub descs: Vec<ResourceDescription>,
    pub module: String,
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

fn unwrap_interpolation(s: &str) -> &str {
    return s.strip_prefix("${").and_then(|r| r.strip_suffix('}')).unwrap_or(s);
}
