use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct Download<'a> {
    pub add: Option<&'a str>,
    pub add_signer: bool,
    pub download_to: &'a Path,
    pub lock: &'a Path,
    pub signers: Option<&'a Path>,
}

impl Default for Download<'_> {
    fn default() -> Self {
        return Download {
            lock: Path::new("adastra-lock.json"),
            download_to: Path::new(""),
            add: None,
            signers: None,
            add_signer: false,
        };
    }
}
