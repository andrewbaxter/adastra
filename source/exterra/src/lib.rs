#[doc(hidden)]
pub mod __private {
    pub use crate::{
        codegen::generate_all,
        migrate::{
            Schemas,
            cli as migrate_cli,
            generate as migrate,
        },
        schema::ResourceDescription,
    };
}
mod codegen;
mod fetch;
mod migrate;
mod runtime;
mod schema;
#[cfg(test)]
mod tests;

pub use {
    fetch::download,
    migrate::adopt,
    runtime::{
        Error,
        Host,
    },
};
use {
    schema::ProviderSource,
    std::path::Path,
};

#[macro_export]
macro_rules! import{
    ($vis: vis $name: ident) => {
        $vis mod $name {
            include!(concat!(env!("OUT_DIR"), "/adastra_exterra/", stringify!($name), ".rs"));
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

pub fn generate(providers: &Path, provider: &str, types: &[&str]) -> Result<(), Error> {
    let source = ProviderSource::parse(provider)?;
    let Some(out) = std::env::var_os("OUT_DIR") else {
        anyhow::bail!("OUT_DIR is not set: call adastra_exterra::generate from a build script");
    };
    let dir = Path::new(&out).join("adastra_exterra");
    return blocking(async {
        println!("cargo::rerun-if-changed={}", source.find(providers).await?.display());
        let code = codegen::generate_all(&fetch::describe(providers, &source, types).await?)?;
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(dir.join(format!("{}.rs", source.name)), code).await?;
        return Ok(());
    });
}
