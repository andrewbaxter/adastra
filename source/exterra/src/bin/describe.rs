use std::path::PathBuf;

fn main() -> Result<(), anyhow::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [provider, out_dir, rest @ ..] = args.as_slice() else {
        eprintln!(
            "usage: adastra-exterra-describe <provider-binary | namespace/name@version> <out-dir> [provider-config-json] [resource-type...]\n\
             A source like hashicorp/google@8.12.0 is downloaded into the provider cache first.\n\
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
    let binary = match provider.split_once('@') {
        Some((source, version)) => adastra_exterra::ProviderSource::new(source, version)?.binary()?,
        None => PathBuf::from(provider),
    };
    let out_dir = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out_dir)?;
    let host = adastra_exterra::Host::new(None)?;
    let descs = if types.is_empty() {
        host.describe_all(&binary, &config)?
    } else {
        types.iter().map(|t| host.describe(&binary, &config, t)).collect::<Result<Vec<_>, _>>()?
    };
    for desc in descs {
        let path = out_dir.join(format!("{}.json", desc.resource_type));
        std::fs::write(&path, serde_json::to_string_pretty(&desc)?)?;
        println!("{}", path.display());
    }
    return Ok(());
}
