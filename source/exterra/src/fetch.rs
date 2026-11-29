use {
    crate::schema::{
        ProviderSource,
        ResourceDescription,
    },
    serde_json::Value,
    sha2::Digest,
    std::{
        io::Read,
        path::{
            Path,
            PathBuf,
        },
    },
};

pub(crate) async fn describe(
    providers: &Path,
    source: &ProviderSource,
    types: &[&str],
) -> Result<Vec<ResourceDescription>, anyhow::Error> {
    let binary = source.find(providers).await?;
    let host = crate::Host::new(None)?;
    let mut out = Vec::new();
    for t in types {
        out.push(host.describe(source, &binary, t).await?);
    }
    return Ok(out);
}

pub fn download(providers: &Path, references: &[&str]) -> Result<(), anyhow::Error> {
    let sources = references.iter().map(|r| ProviderSource::parse(r)).collect::<Result<Vec<_>, _>>()?;
    return crate::blocking(async {
        for source in &sources {
            if source.find(providers).await.is_ok() {
                continue;
            }
            let dir = source.dir(providers)?;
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
            let actual = format!("{:x}", sha2::Sha256::digest(&zipped));
            if actual != shasum {
                anyhow::bail!("{url}: checksum mismatch: registry says {shasum}, download is {actual}");
            }
            let prefix = format!("terraform-provider-{}", source.name);
            let (file, bytes) = {
                let url = url.to_string();
                let prefix = prefix.clone();
                tokio::task::spawn_blocking(move || -> Result<(String, Vec<u8>), anyhow::Error> {
                    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped))?;
                    let mut matching = Vec::new();
                    for i in 0 .. archive.len() {
                        let name = archive.by_index(i)?.name()?.to_string();
                        if name.starts_with(&prefix) && !name.contains('/') {
                            matching.push((i, name));
                        }
                    }
                    let [(index, name)] = matching.as_slice() else {
                        anyhow::bail!("{url}: expected one {prefix}* file, found {}", matching.len());
                    };
                    let mut bytes = Vec::new();
                    archive.by_index(*index)?.read_to_end(&mut bytes)?;
                    return Ok((name.clone(), bytes));
                }).await??
            };
            tokio::fs::create_dir_all(&dir).await?;
            static DOWNLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let unique = DOWNLOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let tmp = dir.join(format!(".{file}.{}.{unique}.tmp", std::process::id()));
            tokio::fs::write(&tmp, bytes).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
            }
            let binary = dir.join(file);
            if tokio::fs::try_exists(&binary).await? {
                tokio::fs::remove_file(&tmp).await?;
            } else {
                tokio::fs::rename(&tmp, &binary).await?;
            }
        }
        return Ok(());
    });
}

fn platform() -> Result<(&'static str, &'static str), anyhow::Error> {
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

impl ProviderSource {
    fn dir(&self, providers: &Path) -> Result<PathBuf, anyhow::Error> {
        let (os, arch) = platform()?;
        return Ok(
            providers
                .join(&self.registry)
                .join(&self.namespace)
                .join(&self.name)
                .join(&self.version)
                .join(format!("{os}_{arch}")),
        );
    }

    pub(crate) async fn find(&self, providers: &Path) -> Result<PathBuf, anyhow::Error> {
        let dir = self.dir(providers)?;
        let prefix = format!("terraform-provider-{}", self.name);
        let mut found = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
            while let Some(e) = entries.next_entry().await? {
                if e.file_name().to_string_lossy().starts_with(&prefix) {
                    found.push(e.path());
                }
            }
        }
        return match found.as_slice() {
            [binary] => Ok(binary.clone()),
            [] => Err(
                anyhow::anyhow!(
                    "{self} is not downloaded to {}: download it with adastra_exterra::download or `adastra-exterra-download --dir {} {}@{}`",
                    providers.display(),
                    providers.display(),
                    self.address(),
                    self.version
                ),
            ),
            _ => Err(anyhow::anyhow!("{}: more than one {prefix}* file", dir.display())),
        };
    }
}
