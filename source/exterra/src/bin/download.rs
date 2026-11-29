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
    out: PathBuf,
    provider: String,
}

fn main() -> Result<(), exterra_adastra::Error> {
    let args = vark::<Args>();
    return exterra_adastra::download(&args.provider, &args.out);
}
