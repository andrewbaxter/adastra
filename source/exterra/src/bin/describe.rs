use std::path::PathBuf;

fn main() -> Result<(), anyhow::Error> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut binary = None;
    if let Some(pos) = args.iter().position(|a| a == "--binary") {
        if pos + 1 >= args.len() {
            anyhow::bail!("--binary needs a path");
        }
        binary = Some(PathBuf::from(args.remove(pos + 1)));
        args.remove(pos);
    }
    let [source, out_dir, rest @ ..] = args.as_slice() else {
        eprintln!(
            "usage: adastra-exterra-describe <namespace/name@version> <out-dir> [--binary <path>] [provider-config-json] [resource-type...]\n\
             The provider is downloaded into the provider cache unless --binary names a local build.\n\
             With no resource types, every type the provider has is written."
        );
        std::process::exit(2);
    };
    let mut config = None;
    let mut types = Vec::new();
    for a in rest {
        if a.starts_with('{') {
            if config.is_some() {
                anyhow::bail!("more than one provider configuration given");
            }
            config = Some(serde_json::from_str(a)?);
        } else {
            types.push(a.clone());
        }
    }
    let config = config.unwrap_or_else(|| serde_json::json!({ }));
    let Some((address, version)) = source.split_once('@') else {
        anyhow::bail!("provider source {source:?} is not namespace/name@version");
    };
    let source = adastra_exterra::ProviderSource::new(address, version)?;
    let binary = match binary {
        Some(b) => b,
        None => source.binary()?,
    };
    let out_dir = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out_dir)?;
    let host = adastra_exterra::Host::new(None)?;
    let descs = if types.is_empty() {
        host.describe_all(&source, &binary, &config)?
    } else {
        types.iter().map(|t| host.describe(&source, &binary, &config, t)).collect::<Result<Vec<_>, _>>()?
    };
    for desc in descs {
        let path = out_dir.join(format!("{}.json", desc.resource_type));
        std::fs::write(&path, serde_json::to_string_pretty(&desc)?)?;
        println!("{}", path.display());
    }
    return Ok(());
}
