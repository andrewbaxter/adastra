use std::path::PathBuf;

fn main() -> Result<(), anyhow::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [binary, out_dir, rest @ ..] = args.as_slice() else {
        eprintln!("usage: adastra-exterra-describe <provider-binary> <out-dir> [provider-config-json]");
        std::process::exit(2);
    };
    let config: serde_json::Value = match rest.first() {
        Some(c) => serde_json::from_str(c)?,
        None => serde_json::json!({ }),
    };
    let out_dir = PathBuf::from(out_dir);
    std::fs::create_dir_all(&out_dir)?;
    let host = adastra_exterra::Host::new(None)?;
    for desc in host.describe_all(&PathBuf::from(binary), &config)? {
        let path = out_dir.join(format!("{}.json", desc.resource_type));
        std::fs::write(&path, serde_json::to_string_pretty(&desc)?)?;
        println!("{}", path.display());
    }
    return Ok(());
}
