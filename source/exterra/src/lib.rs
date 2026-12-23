mod codegen;
pub mod download;
mod fetch;

#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures {
    pub use crate::{
        codegen::{
            Described,
            generate_all,
        },
        migrate::{
            Schemas,
            generate as generate_migration,
        },
        schema::{
            Fields,
            ResourceDescription,
        },
    };
}
pub mod generate;
mod migrate;
mod runtime;
mod schema;
#[cfg(test)]
mod tests;

pub use {
    exterra::{
        LogLevel,
        ProviderLog,
    },
    fetch::download,
    migrate::{
        adopt,
        cli as migrate,
    },
    runtime::{
        Error,
        Host,
        log_stderr,
    },
};

#[macro_export]
macro_rules! import{
    ($vis: vis $name: ident) => {
        #[allow(dead_code, clippy::all)] $vis mod $name {
            include!(concat!(env!("OUT_DIR"), "/exterra_adastra/", stringify!($name), ".rs"));
        }
    };
}

pub(crate) fn blocking<T: Send>(f: impl Future<Output = Result<T, Error>> + Send) -> Result<T, Error> {
    return std::thread::scope(|s| {
        return s.spawn(|| tokio::runtime::Runtime::new()?.block_on(f)).join().unwrap_or_else(|p| {
            std::panic::resume_unwind(p)
        });
    });
}

pub fn generate(args: generate::Generate) -> Result<(), Error> {
    if args.binary.as_os_str().is_empty() {
        anyhow::bail!("no provider binary given to exterra_adastra::generate");
    }
    if codegen::ident(args.id, &[]) != args.id {
        anyhow::bail!("provider id {:?} must be a Rust identifier, since it names the generated module", args.id);
    }
    let Some(out) = std::env::var_os("OUT_DIR") else {
        anyhow::bail!("OUT_DIR is not set: call exterra_adastra::generate from a build script");
    };
    if !args.binary.exists() {
        anyhow::bail!(
            "{} does not exist: download the provider first, e.g. `exterra-adastra-download --download-to {} --add <namespace>/<type>@<version>`",
            args.binary.display(),
            args.binary.parent().unwrap_or(std::path::Path::new(".")).display()
        );
    }
    println!("cargo::rerun-if-changed={}", args.binary.display());
    let dir = std::path::Path::new(&out).join("exterra_adastra");
    return blocking(async {
        let descs: Vec<codegen::Described> = if args.resources.is_empty() {
            fetch::describe(args.binary, args.id, None).await?.into_iter().map(|desc| {
                return codegen::Described {
                    desc: desc,
                    fields: schema::Fields::default(),
                };
            }).collect()
        } else {
            let ids: Vec<&str> = args.resources.iter().map(|r| r.id).collect();
            fetch::describe(args.binary, args.id, Some(&ids))
                .await?
                .into_iter()
                .zip(args.resources)
                .map(|(desc, r)| {
                    return codegen::Described {
                        desc: desc,
                        fields: schema::Fields {
                            include: r.include,
                            exclude: r.exclude,
                        },
                    };
                })
                .collect()
        };
        let code = codegen::generate_all(&descs, schema::Fields {
            include: args.provider.include,
            exclude: args.provider.exclude,
        })?;
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(dir.join(format!("{}.rs", args.id)), code).await?;
        return Ok(());
    });
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for b in bytes {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
    }
    return out;
}
