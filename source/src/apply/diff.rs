use {
    crate::value::Value,
    std::collections::BTreeMap,
};

pub(super) enum Partial {
    Known(Value),
    List(Vec<Partial>),
    Map(BTreeMap<String, Partial>),
    Skip,
    Unknown,
}
