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
        #[vark(flag = "--out")]
        out: PathBuf,
        provider: String,
    }

    let args = vark::<Args>();
    return exterra_adastra::download(&args.provider, &args.out);
}
