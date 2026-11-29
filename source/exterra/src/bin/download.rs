use {
    aargvark::{
        Aargvark,
        vark,
    },
    std::path::PathBuf,
};

#[derive(Aargvark)]
struct Args {
    #[vark(flag = "--dir")]
    dir: PathBuf,
    providers: Vec<String>,
}

fn main() -> Result<(), adastra_exterra::Error> {
    let args = vark::<Args>();
    let providers: Vec<&str> = args.providers.iter().map(String::as_str).collect();
    return adastra_exterra::download(&args.dir, &providers);
}
