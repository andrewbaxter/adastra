mod id {
    use adastra::NodeId;

    pub fn bucket() -> NodeId {
        return NodeId::new("6bee18e9-47d5-447d-9f0c-3d3e814b6b5f");
    }

    pub fn image() -> NodeId {
        return NodeId::new("f607572c-65e6-4396-bdcf-9160d6fd10cf");
    }

    pub fn nixos() -> NodeId {
        return NodeId::new("07c7d07d-963e-45e7-8a4f-7cf4e70bc8f0");
    }

    pub fn upload() -> NodeId {
        return NodeId::new("7cdcdd86-e1a9-41e7-99c1-2e0604217544");
    }
}

#[cfg(test)]
mod tests {
    use {
        adastra::{
            ChangePolicy,
            Created,
            Graph,
            InstanceView,
            Json,
            Log,
            OpContext,
            OpError,
            Options,
            Registry,
            ResourceType,
            Schema,
            State,
            Value,
        },
        serde_json::json,
        std::sync::{
            Arc,
            Mutex,
        },
        super::id,
    };

    struct Mock {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ResourceType for Mock {
        async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
            let mut outputs = inputs.clone();
            let mut log = self.log.lock().unwrap();
            if let Some(d) = inputs.get("derivation").and_then(Json::as_str) {
                log.push(format!("create {} {d}", ctx.node));
                outputs["name"] = json!(format!("nixos-{d}"));
                outputs["archive"] = json!(format!("nixos-{d}.raw.tar.gz"));
                outputs["file"] = json!(format!("/nix/store/{d}/image.raw.tar.gz"));
            } else {
                log.push(format!("create {} {}", ctx.node, inputs["name"].as_str().unwrap()));
            }
            outputs["self_link"] = json!(format!("{}-{}", ctx.node, log.len()));
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, ctx: &OpContext, instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            self
                .log
                .lock()
                .unwrap()
                .push(format!("delete {} {}", ctx.node, instance.outputs["name"].as_str().unwrap()));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new().input(adastra::Pattern::root(), ChangePolicy::Update);
        }

        async fn update(
            &self,
            _ctx: &OpContext,
            _instance: &InstanceView,
            _inputs: &Json,
        ) -> Result<Created, OpError> {
            return Err(OpError::RequiresReplace("every change replaces".into()));
        }
    }

    #[tokio::test]
    async fn upload_is_deleted_once_the_image_exists_and_not_recreated() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut registry = Registry::new();
        registry.register(super::PublicUrlRegistration).unwrap();
        for def in &super::graph("a").nodes {
            if !registry.contains(&def.type_id) {
                registry.register_untyped(def.type_id.clone(), Mock { log: log.clone() }).unwrap();
            }
        }
        let options = Options {
            log: Log::silent(),
            ..Options::default()
        };
        let take = || std::mem::take(&mut *log.lock().unwrap());
        let (state, result) =
            adastra::apply_with(&super::graph("a"), State::new(), &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(
            take(),
            vec![
                format!("create {} a", id::nixos()),
                format!("create {} my-project-nixos-image-upload", id::bucket()),
                format!("create {} nixos-a.raw.tar.gz", id::upload()),
                format!("create {} nixos-a", id::image()),
                format!("delete {} nixos-a.raw.tar.gz", id::upload()),
                format!("delete {} my-project-nixos-image-upload", id::bucket()),
            ]
        );
        let (state, result) =
            adastra::apply_with(&super::graph("a"), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(take(), Vec::<String>::new());
        let (state, result) =
            adastra::apply_with(&super::graph("b"), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(
            take(),
            vec![
                format!("create {} b", id::nixos()),
                format!("create {} my-project-nixos-image-upload", id::bucket()),
                format!("create {} nixos-b.raw.tar.gz", id::upload()),
                format!("create {} nixos-b", id::image()),
                format!("delete {} nixos-a", id::image()),
                format!("delete {} nixos-a", id::nixos()),
                format!("delete {} nixos-b.raw.tar.gz", id::upload()),
                format!("delete {} my-project-nixos-image-upload", id::bucket()),
            ]
        );
        assert!(state.current(&id::upload()).is_none());
        assert!(state.current(&id::bucket()).is_none());
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(take(), vec![format!("delete {} nixos-b", id::image()), format!("delete {} nixos-b", id::nixos())]);
        assert!(state.nodes.is_empty());
    }
}

use {
    aargvark::vark,
    adastra::{
        EventRef,
        Field,
        Graph,
        NodeDef,
        NodeId,
        OpError,
        Options,
        Refs,
        Registry,
        StateStore,
        app::{
            Command,
            run,
        },
        resource,
        store::FileStore,
    },
    crate::google::{
        BuildGoogleComputeImage,
        BuildGoogleComputeImageInputsRawDisk,
        BuildGoogleProvider,
        BuildGoogleStorageBucket,
        BuildGoogleStorageBucketObject,
        GoogleProvider,
        GoogleStorageBucketObjectRef,
        GoogleStorageBucketRef,
    },
    exterra_adastra::Host,
    std::path::Path,
};

exterra_adastra::import!(google);

resource!{
    #[type_id = "example:nix_image"] pub NixImage;
    inputs {
        #[replace]
        derivation: String,
    }
    outputs {
        name: String,
        archive: String,
        file: String,
    }
    async fn create(ctx, inputs) {
        let path = NixImageRegistration::store_path(&inputs.derivation, !ctx.dry).await?;
        let name = NixImageRegistration::name(&path);
        let file = ctx.unless_dry(async {
            let reading = |e: std::io::Error| OpError::failed(format!("reading {path}: {e}"));
            let mut entries = tokio::fs::read_dir(&path).await.map_err(reading)?;
            loop {
                let Some(entry) = entries.next_entry().await.map_err(reading)? else {
                    return Err(OpError::failed(format!("no .tar.gz in {path}")));
                };
                if entry.path().to_string_lossy().ends_with(".tar.gz") {
                    return Ok(entry.path().to_string_lossy().into_owned());
                }
            }
        }).await?;
        return Ok(adastra::TypedCreated::new(NixImageOutputFields {
            archive: format!("{name}.raw.tar.gz").into(),
            name: name.into(),
            file: file,
        }));
    }
    async fn fetch(_ctx, instance) {
        return Ok(instance.outputs.clone());
    }
    async fn import(_ctx, _id) {
        return Err(OpError::Unsupported("an image build cannot be imported".into()));
    }
    async fn refresh(_ctx, instance) {
        return Ok(Some(instance.observed()));
    }
    async fn delete(_ctx, _instance, _params) {
        return Ok(());
    }
    async fn update(_ctx, _instance, _inputs) {
        return Err(OpError::RequiresReplace("a different derivation is a different image".into()));
    }
}

resource!{
    #[type_id = "example:public_url"] #[stateless] pub PublicUrl;
    inputs {
        bucket: String,
        object: String,
    }
    outputs { url: String, }
    async fn create(_ctx, inputs) {
        return Ok(
            adastra::TypedCreated::new(
                PublicUrlOutputFields {
                    url: format!("https://storage.googleapis.com/{}/{}", inputs.bucket, inputs.object).into(),
                }
            )
        );
    }
}

fn graph(derivation: &str) -> Graph {
    const PROJECT: &str = "my-project";
    const REGION: &str = "us-central1";
    let provider: Field<GoogleProvider> =
        BuildGoogleProvider {}.build().set_project(PROJECT).set_region(REGION).into();
    let mut graph = Graph::new();
    let nixos = BuildNixImage {
        id: id::nixos(),
        descriptor: "NixOS disk image build".into(),
        derivation: derivation.into(),
    }.build().add(&mut graph);
    graph.add(NodeDef::from(BuildGoogleStorageBucket {
        id: id::bucket(),
        descriptor: "image upload bucket".into(),
        provider: provider.clone(),
        location: REGION.into(),
        name: "my-project-nixos-image-upload".into(),
    }.build().set_project(PROJECT).set_uniform_bucket_level_access(true).set_force_destroy(true)));
    let bucket = GoogleStorageBucketRef::of(id::bucket());
    graph.add(NodeDef::from(BuildGoogleStorageBucketObject {
        id: id::upload(),
        descriptor: "uploaded image archive".into(),
        provider: provider.clone(),
        bucket: bucket.name(),
        name: nixos.archive(),
    }.build().set_source(nixos.file()).delete_after(EventRef::Node(id::image()))));
    let upload = GoogleStorageBucketObjectRef::of(id::upload());
    let url_id = NodeId::new("429a7427-b2df-4709-86c6-f07334aae0ec");
    graph.add(BuildPublicUrl {
        id: url_id.clone(),
        descriptor: "public URL of the uploaded image".into(),
        bucket: upload.bucket().weak(),
        object: upload.name().weak(),
    }.build());
    let url = PublicUrlRef::of(url_id);
    BuildGoogleComputeImage {
        id: id::image(),
        descriptor: "NixOS compute image".into(),
        provider: provider,
        name: nixos.name().replace(),
    }
        .build()
        .set_project(PROJECT)
        .set_family("nixos")
        .set_raw_disk(Field::list([BuildGoogleComputeImageInputsRawDisk { source: url.url() }.build()]))
        .previous_delete_after(EventRef::Node(id::image()))
        .add(&mut graph);
    return graph;
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let command = vark::<Command>();
    let expression = Path::new(env!("CARGO_MANIFEST_DIR")).join("image.nix");
    let out = tokio::process::Command::new("nix-instantiate").arg(&expression).output().await?;
    if !out.status.success() {
        anyhow::bail!("nix-instantiate {} failed: {}", expression.display(), String::from_utf8_lossy(&out.stderr));
    }
    let derivation = String::from_utf8(out.stdout)?.trim().to_string();
    let mut registry = Registry::new();
    registry.register(NixImageRegistration)?;
    registry.register(PublicUrlRegistration)?;
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let graph = graph(&derivation);
    let store = FileStore::new("state.json");
    run(command, &graph, &registry, &store, &Options::default()).await?;
    if let Some(i) = store.load().await?.0.current(&id::image()) {
        println!("Image: {}", i.outputs["self_link"].as_str().unwrap_or("(unknown)"));
    }
    return Ok(());
}

impl NixImageRegistration {
    fn name(store_path: &str) -> String {
        let base = store_path.rsplit('/').next().unwrap_or(store_path);
        return format!("nixos-{}", &base[..base.len().min(32)]);
    }

    async fn store_path(derivation: &str, realise: bool) -> Result<String, OpError> {
        let args: &[&str] = if realise {
            &["--realise"]
        } else {
            &["--query", "--outputs"]
        };
        let out =
            tokio::process::Command::new("nix-store")
                .args(args)
                .arg(derivation)
                .output()
                .await
                .map_err(|e| OpError::failed(format!("running nix-store: {e}")))?;
        if !out.status.success() {
            return Err(OpError::failed(format!("nix-store failed: {}", String::from_utf8_lossy(&out.stderr))));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        return stdout
            .lines()
            .next()
            .map(str::to_string)
            .ok_or_else(|| OpError::failed(format!("nix-store printed no path for {derivation}")));
    }
}
