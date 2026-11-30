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
        super::StorageUrl,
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
        let mut registry = Registry::new().with_pure(StorageUrl).unwrap();
        for def in &super::graph("a").nodes {
            if !registry.contains(&def.type_id) {
                registry.register(def.type_id.clone(), Mock { log: log.clone() }).unwrap();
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
                "create nixos a",
                "create bucket my-project-nixos-image-upload",
                "create upload nixos-a.raw.tar.gz",
                "create image nixos-a",
                "delete upload nixos-a.raw.tar.gz",
                "delete bucket my-project-nixos-image-upload",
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
                "create nixos b",
                "create bucket my-project-nixos-image-upload",
                "create upload nixos-b.raw.tar.gz",
                "create image nixos-b",
                "delete image nixos-a",
                "delete nixos nixos-a",
                "delete upload nixos-b.raw.tar.gz",
                "delete bucket my-project-nixos-image-upload",
            ]
        );
        assert!(state.current(&"upload".into()).is_none());
        assert!(state.current(&"bucket".into()).is_none());
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(take(), vec!["delete image nixos-b", "delete nixos nixos-b"]);
        assert!(state.nodes.is_empty());
    }
}

use {
    aargvark::vark,
    adastra::{
        Empty,
        EventRef,
        Field,
        Graph,
        OpContext,
        OpError,
        Options,
        Pure,
        Refs,
        Registry,
        Resource,
        StateStore,
        TypedCreated,
        TypedInstance,
        Value,
        app::{
            Command,
            run,
        },
        inputs,
        outputs,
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

inputs!{
    #[derive(Clone, Debug)] struct NixImageInputs => NixImageFields {
        derivation: String,
    }
}

inputs!{
    #[derive(Clone, Debug)] struct StorageUrlInputs => StorageUrlFields {
        bucket: String,
        object: String,
    }
}

outputs!{
    #[derive(Clone, Debug)] struct NixImageOutputs => NixImageRefs {
        name: String,
        archive: String,
        file: String,
    }
}

outputs!{
    #[derive(Clone, Debug)] struct StorageUrlOutputs => StorageUrlRefs {
        url: String,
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
    let nixos = NixImage::build(&mut graph, "nixos", NixImageFields { derivation: derivation.into() });
    graph.add(
        GoogleStorageBucket::new("bucket", provider.clone())
            .project(PROJECT)
            .name("my-project-nixos-image-upload")
            .location(REGION)
            .uniform_bucket_level_access(true)
            .force_destroy(true)
            .into(),
    );
    let bucket = GoogleStorageBucketRefs::of("bucket");
    graph.add(
        GoogleStorageBucketObject::new("upload", provider.clone())
            .bucket(bucket.name())
            .name(nixos.archive())
            .source(nixos.file())
            .with(|d| d.delete_after(EventRef::Node("image".into())))
            .into(),
    );
    let upload = GoogleStorageBucketObjectRefs::of("upload").weak();
    let url = StorageUrl::build(&mut graph, "upload_url", StorageUrlFields {
        bucket: upload.bucket(),
        object: upload.name(),
    });
    GoogleComputeImage::new("image", provider)
        .project(PROJECT)
        .name(nixos.name().replace())
        .family("nixos")
        .raw_disk(Field::list([GoogleComputeImageInputsRawDiskInputFields::new(url.url())]))
        .with(|d| d.previous_delete_after(EventRef::Node("image".into())))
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
    let mut registry = Registry::new().with_resource(NixImage)?.with_pure(StorageUrl)?;
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let store = FileStore::new("state.json");
    run(command, &graph(&derivation), &registry, &store, &Options::default()).await?;
    if let Some(i) = store.load().await?.0.current(&"image".into()) {
        println!("Image: {}", i.outputs["self_link"]);
    }
    return Ok(());
}
struct NixImage;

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

impl Resource for NixImage {
    const TYPE_ID: &'static str = "example:nix_image";
    type DeleteParams = Empty;
    type Inputs = NixImageInputs;
    type Outputs = NixImageOutputs;
    type ProviderState = Empty;

    async fn create(&self, _ctx: &OpContext, inputs: &NixImageInputs) -> Result<TypedCreated<Self>, OpError> {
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
        return Ok(TypedCreated::new(NixImageOutputs {
            archive: format!("{name}.raw.tar.gz"),
            name: name,
            file: file.to_string_lossy().into_owned(),
        }));
    }

    async fn create_dry(&self, _ctx: &OpContext, inputs: &NixImageInputs) -> Result<Value, OpError> {
        let name = NixImage::name(&NixImage::store_path(&inputs.derivation, false).await?);
        let mut outputs = Value::from(json!({
            "name": name,
            "archive": format !("{name}.raw.tar.gz"),
        }));
        outputs["file"] = Value::Unknown;
        return Ok(outputs);
    }

    async fn delete(
        &self,
        _ctx: &OpContext,
        _instance: &TypedInstance<Self>,
        _params: &Empty,
    ) -> Result<(), OpError> {
        return Ok(());
    }

    async fn update(
        &self,
        _ctx: &OpContext,
        _instance: &TypedInstance<Self>,
        _inputs: &NixImageInputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        return Err(OpError::RequiresReplace("a different derivation is a different image".into()));
    }
}
struct StorageUrl;

impl Pure for StorageUrl {
    const TYPE_ID: &'static str = "example:storage_url";
    type Inputs = StorageUrlInputs;
    type Outputs = StorageUrlOutputs;

    fn compute(&self, _ctx: &OpContext, inputs: StorageUrlInputs) -> Result<StorageUrlOutputs, OpError> {
        return Ok(
            StorageUrlOutputs { url: format!("https://storage.googleapis.com/{}/{}", inputs.bucket, inputs.object) },
        );
    }
}
