use {
    crate::schema::{
        ProviderSource,
        ResourceDescription,
    },
    serde_json::Value,
    sha2::Digest,
    std::{
        io::Read,
        path::PathBuf,
    },
};

pub async fn describe(
    source: &ProviderSource,
    types: &[&str],
    config: &Value,
) -> Result<Vec<ResourceDescription>, anyhow::Error> {
    let binary = source.binary().await?;
    let host = crate::Host::new(None)?;
    let mut out = Vec::new();
    for t in types {
        out.push(host.describe(source, &binary, config, t).await?);
    }
    return Ok(out);
}

impl ProviderSource {
    pub async fn binary(&self) -> Result<PathBuf, anyhow::Error> {
        let (os, arch) = Self::platform()?;
        let dir =
            Self::cache_root()?
                .join(&self.registry)
                .join(&self.namespace)
                .join(&self.name)
                .join(&self.version)
                .join(format!("{os}_{arch}"));
        let binary = dir.join(format!("terraform-provider-{}", self.name));
        if tokio::fs::try_exists(&binary).await? {
            return Ok(binary);
        }
        let meta_url =
            format!(
                "https://{}/v1/providers/{}/{}/{}/download/{os}/{arch}",
                self.registry,
                self.namespace,
                self.name,
                self.version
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
        let prefix = format!("terraform-provider-{}", self.name);
        let bytes = {
            let url = url.to_string();
            let prefix = prefix.clone();
            tokio::task::spawn_blocking(move || -> Result<Vec<u8>, anyhow::Error> {
                let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped))?;
                let mut matching = Vec::new();
                for i in 0 .. archive.len() {
                    if archive.by_index(i)?.name()?.starts_with(&prefix) {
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
        tokio::fs::create_dir_all(&dir).await?;
        static DOWNLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = DOWNLOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let tmp = dir.join(format!("{prefix}.{}.{unique}.tmp", std::process::id()));
        tokio::fs::write(&tmp, bytes).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
        }
        if tokio::fs::try_exists(&binary).await? {
            tokio::fs::remove_file(&tmp).await?;
        } else {
            tokio::fs::rename(&tmp, &binary).await?;
        }
        return Ok(binary);
    }

    pub fn cache_root() -> Result<PathBuf, anyhow::Error> {
        if let Some(d) = std::env::var_os("ADASTRA_PROVIDER_CACHE") {
            return Ok(PathBuf::from(d));
        }
        if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
            return Ok(PathBuf::from(d).join("adastra/providers"));
        }
        let Some(home) = std::env::var_os("HOME") else {
            anyhow::bail!("no provider cache directory: set ADASTRA_PROVIDER_CACHE, XDG_CACHE_HOME or HOME");
        };
        return Ok(PathBuf::from(home).join(".cache/adastra/providers"));
    }

    pub fn platform() -> Result<(&'static str, &'static str), anyhow::Error> {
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
}
