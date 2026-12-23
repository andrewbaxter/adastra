use {
    crate::schema::{
        ProviderSource,
        ResourceDescription,
    },
    serde_json::Value,
    sha2::Digest,
    std::{
        io::Read,
        path::Path,
    },
};

pub(crate) async fn describe(
    binary: &Path,
    name: &str,
    types: Option<&[&str]>,
) -> Result<Vec<ResourceDescription>, anyhow::Error> {
    let host = crate::Host::new(None)?;
    let types = match types {
        Some(types) => types.iter().map(|t| t.to_string()).collect(),
        None => host.list(binary).await?,
    };
    let mut out = Vec::new();
    for t in types {
        out.push(host.describe(name, binary, &t).await?);
    }
    return Ok(out);
}

pub fn download(reference: &str, binary: &Path) -> Result<(), anyhow::Error> {
    let source = ProviderSource::parse(reference)?;
    return crate::blocking(async {
        let (os, arch) = platform()?;
        let meta_url =
            format!(
                "https://{}/v1/providers/{}/{}/{}/download/{os}/{arch}",
                source.registry,
                source.namespace,
                source.name,
                source.version
            );
        let client = reqwest::Client::new();
        let meta: Value =
            serde_json::from_str(
                &client.get(&meta_url).send().await?.error_for_status()?.text().await?,
            ).map_err(|e| anyhow::anyhow!("{meta_url}: {e}"))?;
        let (Some(url), Some(shasum)) = (meta["download_url"].as_str(), meta["shasum"].as_str()) else {
            anyhow::bail!("{meta_url}: response lacks download_url or shasum: {meta}");
        };
        let zipped = client.get(url).send().await?.error_for_status()?.bytes().await?.to_vec();
        let actual = crate::hex(&sha2::Sha256::digest(&zipped));
        if actual != shasum {
            anyhow::bail!("{url}: checksum mismatch: registry says {shasum}, download is {actual}");
        }
        let prefix = format!("terraform-provider-{}", source.name);
        let bytes = {
            let url = url.to_string();
            let prefix = prefix.clone();
            tokio::task::spawn_blocking(move || -> Result<Vec<u8>, anyhow::Error> {
                let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped))?;
                let mut matching = Vec::new();
                for i in 0 .. archive.len() {
                    let name = archive.by_index(i)?.name()?.to_string();
                    if name.starts_with(&prefix) && !name.contains('/') {
                        matching.push(i);
                    }
                }
                let [index] = matching.as_slice() else {
                    anyhow::bail!("{url}: expected one {prefix}* file, found {}", matching.len());
                };
                let mut bytes = Vec::new();
                archive.by_index(*index)?.read_to_end(&mut bytes)?;
                return Ok(bytes);
            }).await??
        };
        if let Some(dir) = binary.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let Some(name) = binary.file_name() else {
            anyhow::bail!("{} is not a file path", binary.display());
        };
        static DOWNLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = DOWNLOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let tmp = binary.with_file_name(format!(".{}.{}.{unique}.tmp", name.to_string_lossy(), std::process::id()));
        tokio::fs::write(&tmp, bytes).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
        }
        tokio::fs::rename(&tmp, binary).await?;
        return Ok(());
    });
}

pub(crate) fn platform() -> Result<(&'static str, &'static str), anyhow::Error> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        "freebsd" => "freebsd",
        other => anyhow::bail!("no provider builds are published for OS {other}"),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "arm" => "arm",
        other => anyhow::bail!("no provider builds are published for architecture {other}"),
    };
    return Ok((os, arch));
}
