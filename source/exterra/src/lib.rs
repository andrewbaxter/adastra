mod codegen;
mod fetch;

#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures {
    pub use crate::{
        codegen::generate_all,
        migrate::{
            Schemas,
            generate as generate_migration,
        },
        schema::ResourceDescription,
    };
}
mod migrate;
mod runtime;
mod schema;
#[cfg(test)]
mod tests;

use std::path::Path;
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

pub fn generate(binary: &Path, name: &str, types: &[&str]) -> Result<(), Error> {
    if codegen::ident(name, &[]) != name {
        anyhow::bail!("provider name {name:?} must be a Rust identifier, since it names the generated module");
    }
    let Some(out) = std::env::var_os("OUT_DIR") else {
        anyhow::bail!("OUT_DIR is not set: call exterra_adastra::generate from a build script");
    };
    if !binary.exists() {
        anyhow::bail!(
            "{} does not exist: download the provider first, e.g. `exterra-adastra-download --out {} <namespace>/<type>@<version>`",
            binary.display(),
            binary.display()
        );
    }
    println!("cargo::rerun-if-changed={}", binary.display());
    let dir = Path::new(&out).join("exterra_adastra");
    return blocking(async {
        let code = codegen::generate_all(&fetch::describe(binary, name, types).await?)?;
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(dir.join(format!("{name}.rs")), code).await?;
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
