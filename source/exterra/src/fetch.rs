use std::io::Read;
use std::path::{
    Path,
    PathBuf,
};
use serde_json::Value;
use sha2::Digest;
use crate::runtime::Host;
use crate::schema::{
    ProviderSource,
    ResourceDescription,
};

impl ProviderSource {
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

    pub fn binary(&self) -> Result<PathBuf, anyhow::Error> {
        let (os, arch) = Self::platform()?;
        let dir =
            Self::cache_root()?
                .join(&self.registry)
                .join(&self.namespace)
                .join(&self.name)
                .join(&self.version)
                .join(format!("{os}_{arch}"));
        let binary = dir.join(format!("terraform-provider-{}", self.name));
        if binary.exists() {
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
        let meta: Value =
            serde_json::from_str(
                &ureq::get(&meta_url).call()?.body_mut().read_to_string()?,
            ).map_err(|e| anyhow::anyhow!("{meta_url}: {e}"))?;
        let (Some(url), Some(shasum)) = (meta["download_url"].as_str(), meta["shasum"].as_str()) else {
            anyhow::bail!("{meta_url}: response lacks download_url or shasum: {meta}");
        };
        let zipped = ureq::get(url).call()?.body_mut().with_config().limit(1 << 31).read_to_vec()?;
        let actual = format!("{:x}", sha2::Sha256::digest(&zipped));
        if actual != shasum {
            anyhow::bail!("{url}: checksum mismatch: registry says {shasum}, download is {actual}");
        }
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped))?;
        let prefix = format!("terraform-provider-{}", self.name);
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
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{prefix}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &binary)?;
        return Ok(binary);
    }
}

pub fn describe(
    source: &ProviderSource,
    types: &[&str],
    config: &Value,
    cache: Option<&Path>,
) -> Result<Vec<ResourceDescription>, anyhow::Error> {
    if let Some(dir) = cache {
        return types.iter().map(|t| {
            let path = dir.join(format!("{t}.json"));
            let text = std::fs::read_to_string(&path).map_err(|e| {
                anyhow::anyhow!(
                    "{}: {e}; write it with `adastra-exterra-describe <provider-binary> {} '{config}' {t}`",
                    path.display(),
                    dir.display()
                )
            })?;
            let d: ResourceDescription =
                serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
            if d.resource_type != *t {
                anyhow::bail!("{} describes {}, not {t}", path.display(), d.resource_type);
            }
            return Ok(d);
        }).collect();
    }
    let binary = source.binary()?;
    let host = Host::new(None)?;
    return types.iter().map(|t| host.describe(&binary, config, t)).collect();
}
