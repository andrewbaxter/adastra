use {
    aargvark::{
        Aargvark,
        vark,
    },
    std::path::PathBuf,
};

fn main() -> Result<(), exterra_adastra::Error> {
    #[derive(Aargvark)]
    struct Args {
        add: Option<String>,
        add_signer: Option<()>,
        #[vark(flag = "--download-to")]
        download_to: PathBuf,
        lock: Option<PathBuf>,
        signers: Option<PathBuf>,
    }

    let args = vark::<Args>();
    let default = exterra_adastra::download::Download::default();
    return exterra_adastra::download(exterra_adastra::download::Download {
        lock: args.lock.as_deref().unwrap_or(default.lock),
        download_to: &args.download_to,
        add: args.add.as_deref(),
        signers: args.signers.as_deref(),
        add_signer: args.add_signer.is_some(),
    });
}
