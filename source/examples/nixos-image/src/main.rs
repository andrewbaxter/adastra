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
            return Schema::new(ChangePolicy::Update);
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
        NodeId,
        OpError,
        Options,
        Refs,
        Registry,
        StateStore,
        Value,
        app::{
            Command,
            run,
        },
        inline,
        resource,
        store::FileStore,
    },
    crate::google::{
        GoogleProviderFields,
        google_compute_image::{
            GoogleComputeImage,
            GoogleComputeImageInputsRawDiskInputFields,
        },
        google_storage_bucket::{
            GoogleStorageBucket,
            GoogleStorageBucketRefs,
        },
        google_storage_bucket_object::{
            GoogleStorageBucketObject,
            GoogleStorageBucketObjectRefs,
        },
    },
    exterra_adastra::Host,
    serde_json::json,
    std::path::Path,
};

exterra_adastra::import!(google);

resource!{
    #[type_id = "example:nix_image"]
    struct NixImage;
    inputs { derivation: String, }
    outputs {
        name: String,
        archive: String,
        file: String,
    }
    async fn create(_ctx, inputs) {
        let path = NixImage::store_path(&inputs.derivation, true).await?;
        let reading = |e: std::io::Error| OpError::failed(format!("reading {path}: {e}"));
        let mut entries = tokio::fs::read_dir(&path).await.map_err(reading)?;
        let file = loop {
            let Some(entry) = entries.next_entry().await.map_err(reading)? else {
                return Err(OpError::failed(format!("no .tar.gz in {path}")));
            };
            if entry.path().to_string_lossy().ends_with(".tar.gz") {
                break entry.path();
            }
        };
        let name = NixImage::name(&path);
        return Ok(Created::new(Outputs {
            archive: format!("{name}.raw.tar.gz"),
            name: name,
            file: file.to_string_lossy().into_owned(),
        }));
    }
    async fn create_dry(_ctx, inputs) {
        let name = NixImage::name(&NixImage::store_path(&inputs.derivation, false).await?);
        let mut outputs = Value::from(json!({
            "name": name,
            "archive": format !("{name}.raw.tar.gz"),
        }));
        outputs["file"] = Value::Unknown;
        return Ok(outputs);
    }
    async fn delete(_ctx, _instance, _params) {
        return Ok(());
    }
    async fn update(_ctx, _instance, _inputs) {
        return Err(OpError::RequiresReplace("a different derivation is a different image".into()));
    }
}

const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";

fn graph(derivation: &str) -> Graph {
    let provider = GoogleProviderFields {
        project: PROJECT.into(),
        region: REGION.into(),
        ..Default::default()
    };
    let mut graph = Graph::new();
    let nixos = NixImage::node(id::nixos(), "NixOS disk image build").derivation(derivation).build(&mut graph);
    graph.add(
        GoogleStorageBucket::new(id::bucket(), "image upload bucket", provider.clone())
            .project(PROJECT)
            .name("my-project-nixos-image-upload")
            .location(REGION)
            .uniform_bucket_level_access(true)
            .force_destroy(true),
    );
    let bucket = GoogleStorageBucketRefs::of(id::bucket());
    graph.add(
        GoogleStorageBucketObject::new(id::upload(), "uploaded image archive", provider.clone())
            .bucket(bucket.name())
            .name(nixos.archive())
            .source(nixos.file())
            .with(|d| d.delete_after(EventRef::Node(id::image()))),
    );
    let upload = GoogleStorageBucketObjectRefs::of(id::upload()).weak();
    let url =
        inline!(
            &mut graph,
            NodeId::new("429a7427-b2df-4709-86c6-f07334aae0ec"),
            "public URL of the uploaded image",
            (bucket = upload.bucket(), object = upload.name()) -> {
                url: String
            }
            {
                return Ok(Outputs { url: format!("https://storage.googleapis.com/{bucket}/{object}") });
            }
        );
    GoogleComputeImage::new(id::image(), "NixOS compute image", provider)
        .project(PROJECT)
        .name(nixos.name().replace())
        .family("nixos")
        .raw_disk(Field::list([GoogleComputeImageInputsRawDiskInputFields::new(url.url())]))
        .with(|d| d.previous_delete_after(EventRef::Node(id::image())))
        .build(&mut graph);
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
    registry.register(NixImage)?;
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let store = FileStore::new("state.json");
    run(command, &graph(&derivation), &registry, &store, &Options::default()).await?;
    if let Some(i) = store.load().await?.0.current(&id::image()) {
        println!("Image: {}", i.outputs["self_link"]);
    }
    return Ok(());
}

impl NixImage {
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
