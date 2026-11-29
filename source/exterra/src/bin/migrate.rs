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
async fn main() -> Result<(), adastra_exterra::Error> {
    let args = vark::<Args>();
    return adastra_exterra::__private::migrate_cli(&args.terraform_dir, &args.out_dir).await;
}
