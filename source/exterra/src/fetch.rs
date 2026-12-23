use {
    crate::schema::{
        ProviderSource,
        ResourceDescription,
    },
    serde::{
        Deserialize,
        Serialize,
    },
    serde_json::Value,
    sha2::Digest,
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
        },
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

pub fn download(args: crate::download::Download) -> Result<(), anyhow::Error> {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Lock {
        providers: BTreeMap<String, Locked>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Locked {
        sha256: BTreeMap<String, String>,
        source: String,
    }

    #[derive(Default, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Signers {
        signers: Vec<Signer>,
    }

    #[derive(Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Signer {
        created: u64,
        fingerprint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_id: Option<String>,
        providers: BTreeSet<String>,
        public_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trust_signature: Option<String>,
        user_ids: Vec<String>,
    }

    fn read<T: Default + for<'de> Deserialize<'de>>(path: &Path, create: bool) -> Result<T, anyhow::Error> {
        return match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => Ok(T::default()),
            Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
        };
    }

    if args.download_to.as_os_str().is_empty() {
        anyhow::bail!("no directory given to download the providers to");
    }
    if args.add_signer && args.signers.is_none() {
        anyhow::bail!("adding signers needs a signers file to add them to");
    }
    let source = args.add.map(ProviderSource::parse).transpose()?;
    let mut locked: Lock = read(args.lock, source.is_some())?;
    let mut signers: Option<Signers> = args.signers.map(|p| read(p, args.add_signer)).transpose()?;
    let (os, arch) = platform()?;
    let platform = format!("{os}_{arch}");
    return crate::blocking(async {
        fn write(path: &Path, value: &impl Serialize) -> Result<(), anyhow::Error> {
            let mut text = serde_json::to_string_pretty(value)?;
            text.push('\n');
            std::fs::write(path, text)?;
            return Ok(());
        }

        async fn meta(
            client: &reqwest::Client,
            source: &ProviderSource,
            platform: &str,
        ) -> Result<Value, anyhow::Error> {
            let url =
                format!(
                    "https://{}/v1/providers/{}/{}/{}/download/{}",
                    source.registry,
                    source.namespace,
                    source.name,
                    source.version,
                    platform.replace('_', "/")
                );
            return serde_json::from_str(
                &client.get(&url).send().await?.error_for_status()?.text().await?,
            ).map_err(|e| anyhow::anyhow!("{url}: {e}"));
        }

        async fn sums(
            client: &reqwest::Client,
            source: &ProviderSource,
            meta: &Value,
        ) -> Result<(String, BTreeMap<String, String>), anyhow::Error> {
            let Some(url) = meta["shasums_url"].as_str() else {
                anyhow::bail!("{}: registry response lacks shasums_url: {meta}", source.reference());
            };
            let text = client.get(url).send().await?.error_for_status()?.text().await?;
            let prefix = format!("terraform-provider-{}_{}_", source.name, source.version);
            let mut out = BTreeMap::new();
            for line in text.lines() {
                let Some((sum, file)) = line.split_once("  ") else {
                    continue;
                };
                if let Some(p) = file.strip_prefix(&prefix).and_then(|f| f.strip_suffix(".zip")) {
                    out.insert(p.to_string(), sum.to_string());
                }
            }
            return Ok((text, out));
        }

        fn parse_key(armor: &str) -> Result<(pgp::composed::SignedPublicKey, String), anyhow::Error> {
            use pgp::{
                composed::{
                    Deserializable,
                    SignedPublicKey,
                },
                ser::Serialize,
            };

            let (key, _) = SignedPublicKey::from_string(armor)?;
            let identity = crate::hex(&sha2::Sha256::digest(key.primary_key.to_bytes()?));
            return Ok((key, identity));
        }

        async fn check_signature(
            client: &reqwest::Client,
            source: &ProviderSource,
            meta: &Value,
            sums: &str,
            signers: &mut Signers,
            add_signer: bool,
        ) -> Result<String, anyhow::Error> {
            use pgp::{
                composed::{
                    Deserializable,
                    DetachedSignature,
                },
                types::KeyDetails,
            };

            let provider = format!("{}/{}/{}", source.registry, source.namespace, source.name);
            let Some(url) = meta["shasums_signature_url"].as_str() else {
                anyhow::bail!("{}: registry response lacks shasums_signature_url: {meta}", source.reference());
            };
            let signature =
                DetachedSignature::from_bytes(
                    &client.get(url).send().await?.error_for_status()?.bytes().await?[..],
                ).map_err(|e| anyhow::anyhow!("{url}: {e}"))?;
            let mut candidates: Vec<(Option<usize>, Signer)> =
                signers
                    .signers
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.providers.contains(&provider))
                    .map(|(i, s)| (Some(i), s.clone()))
                    .collect();
            if add_signer {
                for k in meta["signing_keys"]["gpg_public_keys"].as_array().into_iter().flatten() {
                    let Some(armor) = k["ascii_armor"].as_str() else {
                        continue;
                    };
                    let Ok((_, identity)) = parse_key(armor) else {
                        continue;
                    };
                    let existing =
                        signers
                            .signers
                            .iter()
                            .position(|s| parse_key(&s.public_key).is_ok_and(|(_, i)| i == identity));
                    let text = |f: &str| k[f].as_str().filter(|v| !v.is_empty()).map(str::to_string);
                    let mut signer = existing.map(|i| signers.signers[i].clone()).unwrap_or(Signer {
                        public_key: String::new(),
                        providers: BTreeSet::new(),
                        created: 0,
                        fingerprint: String::new(),
                        key_id: None,
                        source: None,
                        source_url: None,
                        trust_signature: None,
                        user_ids: Vec::new(),
                    });
                    signer.public_key = armor.to_string();
                    signer.key_id = text("key_id");
                    signer.source = text("source");
                    signer.source_url = text("source_url");
                    signer.trust_signature = text("trust_signature");
                    signer.providers.insert(provider.clone());
                    candidates.push((existing, signer));
                }
            }
            let mut problems = Vec::new();
            for (existing, mut signer) in candidates {
                let (key, identity) = match parse_key(&signer.public_key) {
                    Ok(k) => k,
                    Err(e) => {
                        problems.push(format!("a key doesn't parse: {e}"));
                        continue;
                    },
                };
                let fingerprint = format!("{:X}", key.primary_key.fingerprint());
                if let Err(e) = key.verify_bindings() {
                    problems.push(format!("key {fingerprint}'s self-signatures don't verify: {e}"));
                    continue;
                }
                let verified =
                    signature.verify(&key, sums.as_bytes()).is_ok() ||
                        key.public_subkeys.iter().any(|k| signature.verify(k, sums.as_bytes()).is_ok());
                if !verified {
                    continue;
                }
                if add_signer {
                    signer.fingerprint = fingerprint;
                    signer.created =
                        std::time::SystemTime::from(key.primary_key.created_at())
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_secs();
                    signer.user_ids =
                        key
                            .details
                            .users
                            .iter()
                            .map(|u| String::from_utf8_lossy(u.id.id()).into_owned())
                            .collect();
                    match existing {
                        Some(i) => signers.signers[i] = signer,
                        None => signers.signers.push(signer),
                    }
                }
                return Ok(identity);
            }
            anyhow::bail!(
                "{}: {url} isn't signed by a key the signers file allows for {provider}{}{}",
                source.reference(),
                if add_signer {
                    ", or by one the registry gives for it"
                } else {
                    "; add the registry's key with --add-signer if you trust it"
                },
                problems.iter().map(|p| format!("; {p}")).collect::<String>()
            );
        }

        let client = reqwest::Client::new();
        if let Some(source) = &source {
            if let Some(existing) = locked.providers.get(&source.name) {
                let existing = ProviderSource::parse(&existing.source)?;
                if (&existing.registry, &existing.namespace) != (&source.registry, &source.namespace) {
                    anyhow::bail!(
                        "{} already has a provider named {} from {}; both would download to the same file",
                        args.lock.display(),
                        source.name,
                        existing.reference()
                    );
                }
            }
            let m = meta(&client, source, &platform).await?;
            let (text, sha256) = sums(&client, source, &m).await?;
            if sha256.get(&platform).map(String::as_str) != m["shasum"].as_str() {
                anyhow::bail!("{}: the {platform} checksum doesn't match the registry's", source.reference());
            }
            if let Some(signers) = &mut signers {
                check_signature(&client, source, &m, &text, signers, args.add_signer).await?;
            }
            locked.providers.insert(source.name.clone(), Locked {
                source: source.reference(),
                sha256: sha256,
            });
        }
        tokio::fs::create_dir_all(args.download_to).await?;
        for (name, entry) in &locked.providers {
            #[derive(Serialize, Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Stamp {
                binary_sha256: String,
                #[serde(default, skip_serializing_if = "Option::is_none")]
                signer: Option<String>,
                source: String,
                zip_sha256: String,
            }

            let source = ProviderSource::parse(&entry.source)?;
            let provider = format!("{}/{}/{}", source.registry, source.namespace, source.name);
            let Some(want) = entry.sha256.get(&platform) else {
                anyhow::bail!(
                    "{}: {} has no checksum for {platform}; add it again to lock every platform it's published for",
                    args.lock.display(),
                    entry.source
                );
            };
            let binary = args.download_to.join(name);
            let stamp_path = args.download_to.join(format!(".{name}.json"));
            let current = match (tokio::fs::read(&binary).await, tokio::fs::read_to_string(&stamp_path).await) {
                (Ok(bytes), Ok(stamp)) => serde_json::from_str::<Stamp>(&stamp).is_ok_and(|s| {
                    let signed = match &signers {
                        None => true,
                        Some(signers) => s.signer.as_ref().is_some_and(|identity| {
                            return signers.signers.iter().any(|k| {
                                return k.providers.contains(&provider) &&
                                    parse_key(&k.public_key).is_ok_and(|(_, i)| i == *identity);
                            });
                        }),
                    };
                    return signed && s.source == entry.source && s.zip_sha256 == *want &&
                        s.binary_sha256 == crate::hex(&sha2::Sha256::digest(&bytes));
                }),
                _ => false,
            };
            if current {
                continue;
            }
            eprintln!("downloading {}", entry.source);
            let m = meta(&client, &source, &platform).await?;
            let signer = match &mut signers {
                None => None,
                Some(signers) => {
                    let (text, signed) = sums(&client, &source, &m).await?;
                    let id = check_signature(&client, &source, &m, &text, signers, args.add_signer).await?;
                    if let Some(p) = entry.sha256.iter().find(|(p, sum)| signed.get(*p) != Some(sum)) {
                        anyhow::bail!(
                            "{}: the {} checksum for {} doesn't match the signed checksums",
                            args.lock.display(),
                            p.0,
                            entry.source
                        );
                    }
                    Some(id)
                },
            };
            let Some(url) = m["download_url"].as_str() else {
                anyhow::bail!("{}: registry response lacks download_url: {m}", entry.source);
            };
            let zipped = client.get(url).send().await?.error_for_status()?.bytes().await?.to_vec();
            let actual = crate::hex(&sha2::Sha256::digest(&zipped));
            if actual != *want {
                anyhow::bail!("{url}: checksum mismatch: {} locks {want}, download is {actual}", args.lock.display());
            }
            let prefix = format!("terraform-provider-{}", source.name);
            let bytes = {
                let url = url.to_string();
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
            let stamp = serde_json::to_vec(&Stamp {
                source: entry.source.clone(),
                zip_sha256: want.clone(),
                binary_sha256: crate::hex(&sha2::Sha256::digest(&bytes)),
                signer: signer,
            })?;
            for (path, contents, mode) in [(&binary, bytes, 0o755), (&stamp_path, stamp, 0o644)] {
                static DOWNLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let unique = DOWNLOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let tmp = args.download_to.join(format!(".{name}.{}.{unique}.tmp", std::process::id()));
                tokio::fs::write(&tmp, contents).await?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;

                    tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await?;
                }
                tokio::fs::rename(&tmp, path).await?;
            }
        }
        if source.is_some() {
            write(args.lock, &locked)?;
        }
        if let (Some(path), Some(signers)) = (args.signers, &signers) && args.add_signer {
            write(path, signers)?;
        }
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
