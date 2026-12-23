use {
    aargvark::{
        Aargvark,
        vark,
    },
    std::path::PathBuf,
};

#[tokio::main]
async fn main() -> Result<(), exterra_adastra::Error> {
    #[derive(Aargvark)]
    struct Args {
        #[vark(flag = "--out")]
        out_dir: PathBuf,
        terraform_dir: PathBuf,
    }

    let args = vark::<Args>();
    return exterra_adastra::migrate(&args.terraform_dir, &args.out_dir).await;
}
