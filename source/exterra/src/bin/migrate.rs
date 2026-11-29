use {
    aargvark::{
        Aargvark,
        vark,
    },
    std::path::PathBuf,
};

#[derive(Aargvark)]
struct Args {
    #[vark(flag = "--out")]
    out_dir: PathBuf,
    terraform_dir: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), exterra_adastra::Error> {
    let args = vark::<Args>();
    return exterra_adastra::__private::migrate_cli(&args.terraform_dir, &args.out_dir).await;
}
