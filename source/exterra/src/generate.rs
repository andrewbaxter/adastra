use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct Generate<'a> {
    pub binary: &'a Path,
    pub id: &'a str,
    pub provider: Provider<'a>,
    pub resources: &'a [Resource<'a>],
}

impl Default for Generate<'_> {
    fn default() -> Self {
        return Generate {
            binary: Path::new(""),
            id: "",
            resources: &[],
            provider: Provider::default(),
        };
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Provider<'a> {
    pub exclude: &'a [&'a str],
    pub include: Option<&'a [&'a str]>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Resource<'a> {
    pub exclude: &'a [&'a str],
    pub id: &'a str,
    pub include: Option<&'a [&'a str]>,
}
