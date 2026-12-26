#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_fields_prefix_their_overrides() {
        let items: Field<Vec<String>> = Field::list([Field::from("a"), Field::from("b").sensitive().inert()]);
        assert_eq!(items.expr, Expr::list(vec![Expr::lit("a"), Expr::lit("b")]));
        assert_eq!(items.overrides, vec![FieldOverride {
            path: Pattern::root().index(1),
            policy: Some(ChangePolicy::Inert),
            sensitive: Some(true),
        }]);
        let map: Field<BTreeMap<String, Vec<String>>> = Field::map([("xs", items)]);
        assert_eq!(map.overrides[0].path, Pattern::from("xs").index(1));
        let weak = Field::<String>::strong(NodeId::new("n"), "out").weak();
        assert_eq!(weak.expr, Expr::weak(NodeId::new("n"), "out"));
        assert_eq!(Field::<Option<String>>::from(None).expr, Expr::lit(Value::Null));
    }

    #[test]
    fn paths_and_patterns_serialize_structurally_and_match_by_segment_kind() {
        let path = Path::from("users").index(3).key("secret");
        assert_eq!(serde_json::to_value(&path).unwrap(), serde_json::json!(["users", 3, "secret"]));
        assert_eq!(serde_json::from_value::<Path>(serde_json::json!(["users", 3, "secret"])).unwrap(), path);
        assert_eq!(serde_json::from_value::<Path>(serde_json::json!(["3"])).unwrap(), Path::from("3"));
        let pattern = Pattern::from("users").any().key("secret");
        assert_eq!(serde_json::to_value(&pattern).unwrap(), serde_json::json!(["users", null, "secret"]));
        assert_eq!(serde_json::from_value::<Pattern>(serde_json::json!(["users", null, "secret"])).unwrap(), pattern);
        assert!(pattern.covers(&path));
        assert!(pattern.covers(&path.join("extra")));
        assert!(pattern.covers(&Path::from("users").key("3").key("secret")));
        assert!(!Pattern::from("users").index(3).covers(&Path::from("users").key("3")));
        assert!(pattern.reachable_from(&Path::from("users")));
        assert!(!pattern.reachable_from(&Path::from("other")));
        assert_eq!(path.to_string(), "users/3/secret");
        assert_eq!(pattern.to_string(), "users/*/secret");
    }
}

#[cfg(test)]
mod value_tests {
    use super::*;

    #[test]
    fn markers_round_trip_and_plain_objects_with_marker_keys_are_escaped() {
        let v =
            Value::Object(
                BTreeMap::from(
                    [
                        ("a".to_string(), Value::Unknown),
                        ("b".to_string(), Value::Ephemeral(Hash("h".into()))),
                        (
                            "c".to_string(),
                            Value::Object(BTreeMap::from([("$unknown".to_string(), Value::Bool(true))])),
                        ),
                        (
                            "d".to_string(),
                            Value::Array(
                                vec![
                                    Value::Redacted(Some(Hash("r".into()))),
                                    Value::Redacted(None),
                                    Value::from(1),
                                ],
                            ),
                        ),
                    ],
                ),
            );
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json, serde_json::json!({
            "a": {
                "$unknown": true
            },
            "b": {
                "$ephemeral": "h"
            },
            "c": {
                "$object": {
                    "$unknown": true
                }
            },
            "d":[{
                "$redacted": "r"
            }, {
                "$redacted": true
            }, 1],
        }));
        assert_eq!(serde_json::from_value::<Value>(json.clone()).unwrap(), v);
        assert!(v.contains_marker());
        assert_eq!(v.to_json(), None);
        assert_eq!(v["c"].to_json(), Some(serde_json::json!({
            "$unknown": true
        })));
        assert_eq!(v.marker_on_path(&Path::from("a").key("deep")), Some(&Value::Unknown));
        assert_eq!(v.leaves().len(), 6);
        assert_eq!(Value::from(serde_json::json!({
            "$unknown": true
        })), v["c"]);
    }
}

use {
    crate::{
        graph::Graph,
        node::{
            ChangePolicy,
            FieldOverride,
            NodeDef,
            NodeId,
        },
    },
    serde::{
        Deserialize,
        Deserializer,
        Serialize,
        Serializer,
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
        },
        fmt,
        marker::PhantomData,
    },
};

macro_rules! field_leaf{
    ($($t: ty), *) => {
        $(impl From <$t > for Field <$t > {
            fn from(v: $t) -> Field <$t > {
                Field::lit(v)
            }
        } impl From <$t > for Field < Option <$t >> {
            fn from(v: $t) -> Field < Option <$t >> {
                Field::lit(v)
            }
        } impl From <$t > for Field < Ephemeral <$t >> {
            fn from(v: $t) -> Field < Ephemeral <$t >> {
                Field::lit(v)
            }
        }) *
    };
}

macro_rules! lit_from{
    ($($t: ty), *) => {
        $(impl From <$t > for Expr {
            fn from(v: $t) -> Expr {
                Expr::Lit(Value::from(v))
            }
        }) *
    };
}

macro_rules! value_from{
    ($($t: ty), *) => {
        $(impl From <$t > for Value {
            fn from(v: $t) -> Value {
                Value::from(Json::from(v))
            }
        }) *
    };
}

field_leaf!(String, bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, Json);

lit_from!(Json, Value, &str, String, bool, i64, i32, u64, u32, f64);

value_from!(&str, String, bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64);

const EPHEMERAL_KEY: &str = "$ephemeral";
static NULL: Value = Value::Null;
const OBJECT_KEY: &str = "$object";
const REDACTED_KEY: &str = "$redacted";
const UNKNOWN_KEY: &str = "$unknown";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ephemeral<T> {
    First(T),
    Nonfirst,
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Ephemeral<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let json = Json::deserialize(d)?;
        if let Json::Object(m) = &json && m.len() == 1 && m.contains_key(EPHEMERAL_KEY) {
            return Ok(Ephemeral::Nonfirst);
        }
        return T::deserialize(json).map(Ephemeral::First).map_err(serde::de::Error::custom);
    }
}

impl<T> Default for Ephemeral<T> {
    fn default() -> Ephemeral<T> {
        return Ephemeral::Nonfirst;
    }
}

impl<T: crate::resource::Shape> crate::resource::Shape for Ephemeral<T> {
    const EPHEMERAL: bool = {
        assert!(
            !T::EPHEMERAL,
            "`Ephemeral<T>` cannot contain another `Ephemeral`; everything within it is already ephemeral"
        );
        true
    };

    fn input_schema(prefix: &Pattern, schema: &mut crate::resource::Schema) {
        const {
            assert!(Self::EPHEMERAL);
        }
        schema.inputs.push((prefix.clone(), crate::resource::InputAttrs {
            ephemeral: true,
            ..Default::default()
        }));
        T::input_schema(prefix, schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut crate::resource::Schema) {
        const {
            assert!(Self::EPHEMERAL);
        }
        schema.outputs.push((prefix.clone(), crate::resource::OutputAttrs {
            ephemeral: true,
            ..Default::default()
        }));
        T::output_schema(prefix, schema);
    }
}

impl<T: Serialize> Serialize for Ephemeral<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        return match self {
            Ephemeral::First(v) => v.serialize(s),
            Ephemeral::Nonfirst => {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry(EPHEMERAL_KEY, &true)?;
                m.end()
            },
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    List(Vec<Expr>),
    Lit(Value),
    Map(BTreeMap<String, Expr>),
    Ref(Reference),
}

impl Expr {
    pub fn generation(node: NodeId) -> Expr {
        return Expr::Ref(Reference {
            node: node,
            target: Target::Generation,
            weak: false,
        });
    }

    pub fn list(items: Vec<Expr>) -> Expr {
        return Expr::List(items);
    }

    pub fn lit(v: impl Into<Value>) -> Expr {
        return Expr::Lit(v.into());
    }

    pub fn map<const N: usize>(entries: [(&str, Expr); N]) -> Expr {
        return Expr::Map(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
    }

    pub fn redacted() -> Expr {
        return Expr::Lit(Value::Redacted(None));
    }

    pub fn ref_nodes(&self) -> BTreeSet<NodeId> {
        return self.refs().into_iter().map(|(_, r)| r.node.clone()).collect();
    }

    pub fn refs(&self) -> Vec<(Path, &Reference)> {
        let mut out = Vec::new();
        self.walk_refs(&mut Path::root(), &mut out);
        return out;
    }

    pub fn strong(node: NodeId, output: impl Into<Path>) -> Expr {
        return Expr::Ref(Reference {
            node: node,
            target: Target::Output(output.into()),
            weak: false,
        });
    }

    pub fn strong_ref_nodes(&self) -> BTreeSet<NodeId> {
        return self.refs().into_iter().filter(|(_, r)| !r.weak).map(|(_, r)| r.node.clone()).collect();
    }

    fn walk_refs<'a>(&'a self, prefix: &mut Path, out: &mut Vec<(Path, &'a Reference)>) {
        match self {
            Expr::Lit(_) => { },
            Expr::Ref(r) => out.push((prefix.clone(), r)),
            Expr::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    prefix.0.push(Seg::Index(i));
                    item.walk_refs(prefix, out);
                    prefix.0.pop();
                }
            },
            Expr::Map(m) => {
                for (k, v) in m {
                    prefix.0.push(Seg::Key(k.clone()));
                    v.walk_refs(prefix, out);
                    prefix.0.pop();
                }
            },
        }
    }

    pub fn weak(node: NodeId, output: impl Into<Path>) -> Expr {
        return Expr::Ref(Reference {
            node: node,
            target: Target::Output(output.into()),
            weak: true,
        });
    }

    pub fn weaken(&mut self) {
        match self {
            Expr::Lit(_) => { },
            Expr::Ref(r) => r.weak = true,
            Expr::List(items) => items.iter_mut().for_each(Expr::weaken),
            Expr::Map(m) => m.values_mut().for_each(Expr::weaken),
        }
    }
}

impl Default for Expr {
    fn default() -> Self {
        return Expr::Map(BTreeMap::new());
    }
}

impl From<BTreeMap<String, Expr>> for Expr {
    fn from(m: BTreeMap<String, Expr>) -> Expr {
        return Expr::Map(m);
    }
}

impl From<Reference> for Expr {
    fn from(r: Reference) -> Expr {
        return Expr::Ref(r);
    }
}

impl From<Vec<Expr>> for Expr {
    fn from(items: Vec<Expr>) -> Expr {
        return Expr::List(items);
    }
}

pub struct Field<T> {
    _t: PhantomData<fn() -> T>,
    pub expr: Expr,
    pub overrides: Vec<FieldOverride>,
}

impl<T> Field<T> {
    pub fn env(graph: &mut Graph, name: &str) -> Field<T>
    where
        T: crate::env::EnvValue {
        let id = NodeId::new("env").child(name);
        graph.add(
            NodeDef::new::<Json>(
                id.clone(),
                format!("environment variable {name}"),
                crate::env::type_id::<T>(),
                Expr::default(),
            ).input::<String>("name", Field::lit(name)),
        );
        return Field::strong(id, "value");
    }

    pub fn expr(e: Expr) -> Field<T> {
        return Field {
            expr: e,
            overrides: Vec::new(),
            _t: PhantomData,
        };
    }

    pub fn generation(node: NodeId) -> Field<u64> {
        return Field::expr(Expr::generation(node));
    }

    pub fn inert(self) -> Field<T> {
        return self.override_root(|o| o.policy = Some(ChangePolicy::Inert));
    }

    pub fn list<I, F>(items: I) -> Field<Vec<T>>
    where
        I: IntoIterator<Item = F>,
        F: Into<Field<T>> {
        let mut out: Field<Vec<T>> = Field::expr(Expr::List(Vec::new()));
        let mut list = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            let item: Field<T> = item.into();
            list.push(item.expr.clone());
            out = out.nested(PatSeg::Index(i), item);
        }
        out.expr = Expr::List(list);
        return out;
    }

    pub fn lit(v: impl Serialize) -> Field<T> {
        return Field::expr(
            Expr::Lit(Value::from(serde_json::to_value(v).expect("a literal input serializes to JSON"))),
        );
    }

    pub fn map<I, K, F>(entries: I) -> Field<BTreeMap<String, T>>
    where
        I: IntoIterator<Item = (K, F)>,
        K: Into<String>,
        F: Into<Field<T>> {
        let mut out: Field<BTreeMap<String, T>> = Field::expr(Expr::default());
        let mut map = BTreeMap::new();
        for (k, item) in entries {
            let k: String = k.into();
            let item: Field<T> = item.into();
            map.insert(k.clone(), item.expr.clone());
            out = out.nested(PatSeg::Key(k), item);
        }
        out.expr = Expr::Map(map);
        return out;
    }

    pub fn nested(mut self, seg: impl Into<PatSeg>, child: Field<impl Sized>) -> Field<T> {
        let seg = seg.into();
        for mut o in child.overrides {
            o.path.0.insert(0, seg.clone());
            self.overrides.push(o);
        }
        return self;
    }

    pub fn null() -> Field<T> {
        return Field::expr(Expr::Lit(Value::Null));
    }

    fn override_root(mut self, f: impl FnOnce(&mut FieldOverride)) -> Field<T> {
        let pos = self.overrides.iter().position(|o| o.path.0.is_empty());
        let o = match pos {
            Some(p) => &mut self.overrides[p],
            None => {
                self.overrides.push(FieldOverride::at(Pattern::root()));
                self.overrides.last_mut().unwrap()
            },
        };
        f(o);
        return self;
    }

    pub fn record() -> Record<T> {
        return Record {
            map: BTreeMap::new(),
            out: Field::expr(Expr::default()),
        };
    }

    pub fn redacted() -> Field<T> {
        return Field::expr(Expr::redacted());
    }

    pub fn reference(r: Reference) -> Field<T> {
        return Field::expr(Expr::Ref(r));
    }

    pub fn replace(self) -> Field<T> {
        return self.override_root(|o| o.policy = Some(ChangePolicy::Replace));
    }

    pub fn sensitive(self) -> Field<T> {
        return self.override_root(|o| o.sensitive = Some(true));
    }

    pub fn set<I, F>(items: I) -> Field<Set<T>>
    where
        I: IntoIterator<Item = F>,
        F: Into<Field<T>> {
        let list = Field::list(items);
        return Field {
            expr: list.expr,
            overrides: list.overrides,
            _t: PhantomData,
        };
    }

    pub fn strong(node: NodeId, output: impl Into<Path>) -> Field<T> {
        return Field::expr(Expr::strong(node, output));
    }

    pub fn to_ephemeral(self) -> Field<Ephemeral<T>> {
        return Field {
            expr: self.expr,
            overrides: self.overrides,
            _t: PhantomData,
        };
    }

    pub fn unknown() -> Field<T> {
        return Field::expr(Expr::Lit(Value::Unknown));
    }

    pub fn weak(mut self) -> Field<T> {
        self.expr.weaken();
        return self;
    }
}

impl<T> Field<Ephemeral<T>> {
    pub fn to_non_ephemeral(self) -> Field<T> {
        return Field {
            expr: self.expr,
            overrides: self.overrides,
            _t: PhantomData,
        };
    }
}

impl From<&str> for Field<Ephemeral<String>> {
    fn from(v: &str) -> Field<Ephemeral<String>> {
        return Field::lit(v);
    }
}

impl From<&String> for Field<Ephemeral<String>> {
    fn from(v: &String) -> Field<Ephemeral<String>> {
        return Field::lit(v.as_str());
    }
}

impl From<Expr> for Field<Json> {
    fn from(e: Expr) -> Field<Json> {
        return Field::expr(e);
    }
}

impl From<&str> for Field<Option<String>> {
    fn from(v: &str) -> Field<Option<String>> {
        return Field::lit(v);
    }
}

impl From<&String> for Field<Option<String>> {
    fn from(v: &String) -> Field<Option<String>> {
        return Field::lit(v.as_str());
    }
}

impl From<&str> for Field<String> {
    fn from(v: &str) -> Field<String> {
        return Field::lit(v);
    }
}

impl From<&String> for Field<String> {
    fn from(v: &String) -> Field<String> {
        return Field::lit(v.as_str());
    }
}

impl<T> Clone for Field<T> {
    fn clone(&self) -> Self {
        return Field {
            expr: self.expr.clone(),
            overrides: self.overrides.clone(),
            _t: PhantomData,
        };
    }
}

impl<T> fmt::Debug for Field<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_struct("Field").field("expr", &self.expr).field("overrides", &self.overrides).finish();
    }
}

impl<T> PartialEq for Field<T> {
    fn eq(&self, other: &Self) -> bool {
        return self.expr == other.expr && self.overrides == other.overrides;
    }
}

impl<T> Default for Field<Option<T>> {
    fn default() -> Self {
        return Field::null();
    }
}

impl<T> From<Field<T>> for Field<Option<T>> {
    fn from(f: Field<T>) -> Field<Option<T>> {
        return Field {
            expr: f.expr,
            overrides: f.overrides,
            _t: PhantomData,
        };
    }
}

impl<T> From<Option<Field<T>>> for Field<Option<T>> {
    fn from(f: Option<Field<T>>) -> Field<Option<T>> {
        return match f {
            Some(f) => f.into(),
            None => Field::null(),
        };
    }
}

impl<T> From<Vec<Field<T>>> for Field<Vec<T>> {
    fn from(items: Vec<Field<T>>) -> Field<Vec<T>> {
        return Field::list(items);
    }
}

impl<T> From<BTreeMap<String, Field<T>>> for Field<BTreeMap<String, T>> {
    fn from(entries: BTreeMap<String, Field<T>>) -> Field<BTreeMap<String, T>> {
        return Field::map(entries);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hash(pub String);

fn is_escaped_key(k: &str) -> bool {
    return [UNKNOWN_KEY, REDACTED_KEY, EPHEMERAL_KEY, OBJECT_KEY].contains(&k);
}

pub type Json = serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Path(pub Vec<Seg>);

impl Path {
    pub fn index(mut self, i: usize) -> Path {
        self.0.push(Seg::Index(i));
        return self;
    }

    pub fn is_empty(&self) -> bool {
        return self.0.is_empty();
    }

    pub fn join(&self, seg: impl Into<Seg>) -> Path {
        let mut out = self.clone();
        out.0.push(seg.into());
        return out;
    }

    pub fn key(mut self, k: impl Into<String>) -> Path {
        self.0.push(Seg::Key(k.into()));
        return self;
    }

    pub fn root() -> Path {
        return Path(Vec::new());
    }

    pub fn starts_with(&self, prefix: &Path) -> bool {
        return self.0.starts_with(&prefix.0);
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("/")?;
            }
            write!(f, "{s}")?;
        }
        return Ok(());
    }
}

impl From<&str> for Path {
    fn from(k: &str) -> Path {
        return Path(vec![Seg::Key(k.to_string())]);
    }
}

impl From<String> for Path {
    fn from(k: String) -> Path {
        return Path(vec![Seg::Key(k)]);
    }
}

impl From<Vec<Seg>> for Path {
    fn from(segs: Vec<Seg>) -> Path {
        return Path(segs);
    }
}

impl<const N: usize> From<[&str; N]> for Path {
    fn from(keys: [&str; N]) -> Path {
        return Path(keys.iter().map(|k| Seg::Key(k.to_string())).collect());
    }
}

impl<const N: usize> From<[Seg; N]> for Path {
    fn from(segs: [Seg; N]) -> Path {
        return Path(segs.into());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PatSeg {
    Any,
    Index(usize),
    Key(String),
}

impl PatSeg {
    pub fn matches(&self, seg: &Seg) -> bool {
        return match (self, seg) {
            (PatSeg::Any, _) => true,
            (PatSeg::Key(a), Seg::Key(b)) => a == b,
            (PatSeg::Index(a), Seg::Index(b)) => a == b,
            _ => false,
        };
    }
}

impl fmt::Display for PatSeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            PatSeg::Key(k) => f.write_str(k),
            PatSeg::Index(i) => write!(f, "{i}"),
            PatSeg::Any => f.write_str("*"),
        };
    }
}

impl From<Seg> for PatSeg {
    fn from(s: Seg) -> PatSeg {
        return match s {
            Seg::Key(k) => PatSeg::Key(k),
            Seg::Index(i) => PatSeg::Index(i),
        };
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Pattern(pub Vec<PatSeg>);

impl Pattern {
    pub fn any(mut self) -> Pattern {
        self.0.push(PatSeg::Any);
        return self;
    }

    pub fn covers(&self, path: &Path) -> bool {
        return self.0.len() <= path.0.len() && self.0.iter().zip(&path.0).all(|(a, b)| a.matches(b));
    }

    pub fn index(mut self, i: usize) -> Pattern {
        self.0.push(PatSeg::Index(i));
        return self;
    }

    pub fn join(&self, seg: PatSeg) -> Pattern {
        let mut out = self.clone();
        out.0.push(seg);
        return out;
    }

    pub fn key(mut self, k: impl Into<String>) -> Pattern {
        self.0.push(PatSeg::Key(k.into()));
        return self;
    }

    pub fn len(&self) -> usize {
        return self.0.len();
    }

    pub fn prefixed(mut self, prefix: &Pattern) -> Pattern {
        let mut out = prefix.0.clone();
        out.append(&mut self.0);
        return Pattern(out);
    }

    pub fn reachable_from(&self, path: &Path) -> bool {
        return path.0.len() <= self.0.len() && self.0.iter().zip(&path.0).all(|(a, b)| a.matches(b));
    }

    pub fn root() -> Pattern {
        return Pattern(Vec::new());
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("/")?;
            }
            write!(f, "{s}")?;
        }
        return Ok(());
    }
}

impl From<&str> for Pattern {
    fn from(k: &str) -> Pattern {
        return Pattern(vec![PatSeg::Key(k.to_string())]);
    }
}

impl From<Path> for Pattern {
    fn from(p: Path) -> Pattern {
        return Pattern(p.0.into_iter().map(PatSeg::from).collect());
    }
}

impl<const N: usize> From<[&str; N]> for Pattern {
    fn from(keys: [&str; N]) -> Pattern {
        return Pattern(keys.iter().map(|k| PatSeg::Key(k.to_string())).collect());
    }
}

pub fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    return Option::<T>::deserialize(d);
}

pub struct Record<T> {
    map: BTreeMap<String, Expr>,
    out: Field<T>,
}

impl<T> Record<T> {
    pub fn field(mut self, key: &str, f: Field<impl Sized>) -> Record<T> {
        if f.expr != Expr::Lit(Value::Null) {
            self.map.insert(key.to_string(), f.expr.clone());
        }
        self.out = self.out.nested(PatSeg::Key(key.to_string()), f);
        return self;
    }

    pub fn finish(mut self) -> Field<T> {
        self.out.expr = Expr::Map(self.map);
        return self.out;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub node: NodeId,
    pub target: Target,
    #[serde(default)]
    pub weak: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Seg {
    Index(usize),
    Key(String),
}

impl Seg {
    pub fn key(k: impl Into<String>) -> Seg {
        return Seg::Key(k.into());
    }
}

impl fmt::Display for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Seg::Key(k) => f.write_str(k),
            Seg::Index(i) => write!(f, "{i}"),
        };
    }
}

impl From<&str> for Seg {
    fn from(k: &str) -> Seg {
        return Seg::Key(k.to_string());
    }
}

impl From<String> for Seg {
    fn from(k: String) -> Seg {
        return Seg::Key(k);
    }
}

impl From<usize> for Seg {
    fn from(i: usize) -> Seg {
        return Seg::Index(i);
    }
}

#[derive(Clone, Debug)]
pub struct Set<T>(pub Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Set<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        return Vec::deserialize(d).map(Set);
    }
}

impl<T> Default for Set<T> {
    fn default() -> Set<T> {
        return Set(Vec::new());
    }
}

impl<T> From<Vec<T>> for Set<T> {
    fn from(items: Vec<T>) -> Set<T> {
        return Set(items);
    }
}

impl<T> FromIterator<T> for Set<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Set<T> {
        return Set(items.into_iter().collect());
    }
}

impl<T: crate::resource::Shape> crate::resource::Shape for Set<T> {
    const EPHEMERAL: bool = T::EPHEMERAL;

    fn input_schema(prefix: &Pattern, schema: &mut crate::resource::Schema) {
        schema.inputs.push((prefix.clone(), crate::resource::InputAttrs {
            unordered: true,
            ..Default::default()
        }));
        T::input_schema(&prefix.join(PatSeg::Any), schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut crate::resource::Schema) {
        T::output_schema(&prefix.join(PatSeg::Any), schema);
    }
}

impl<T: Serialize> Eq for Set<T> { }

impl<T: Serialize> PartialEq for Set<T> {
    fn eq(&self, other: &Set<T>) -> bool {
        let sorted = |items: &[T]| {
            let mut keys: Vec<String> =
                items.iter().map(|i| serde_json::to_string(i).expect("a set element serializes")).collect();
            keys.sort();
            return keys;
        };
        return sorted(&self.0) == sorted(&other.0);
    }
}

impl<T: Serialize> Serialize for Set<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        return self.0.serialize(s);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Generation,
    Output(Path),
}

impl Target {
    pub fn output(&self) -> Option<&Path> {
        return match self {
            Target::Output(p) => Some(p),
            Target::Generation => None,
        };
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Target::Output(p) => write!(f, "{p}"),
            Target::Generation => f.write_str("generation"),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Array(Vec<Value>),
    Bool(bool),
    Ephemeral(Hash),
    Gone,
    Null,
    Number(serde_json::Number),
    Object(BTreeMap<String, Value>),
    Redacted(Option<Hash>),
    String(String),
    Unknown,
}

impl Value {
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        return match self {
            Value::Array(a) => Some(a),
            _ => None,
        };
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        return match self {
            Value::Object(m) => Some(m),
            _ => None,
        };
    }

    pub fn as_object_mut(&mut self) -> Option<&mut BTreeMap<String, Value>> {
        return match self {
            Value::Object(m) => Some(m),
            _ => None,
        };
    }

    pub fn as_str(&self) -> Option<&str> {
        return match self {
            Value::String(s) => Some(s),
            _ => None,
        };
    }

    pub fn at(&self, path: &Path) -> Option<&Value> {
        let mut cur = self;
        for seg in &path.0 {
            cur = cur.step(seg)?;
        }
        return Some(cur);
    }

    pub fn contains_marker(&self) -> bool {
        return match self {
            Value::Array(a) => a.iter().any(Value::contains_marker),
            Value::Object(m) => m.values().any(Value::contains_marker),
            other => other.is_marker(),
        };
    }

    pub fn ephemeral(&self) -> Option<&Hash> {
        return match self {
            Value::Ephemeral(h) => Some(h),
            _ => None,
        };
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        return self.as_object()?.get(key);
    }

    pub fn is_marker(&self) -> bool {
        return matches!(self, Value::Unknown | Value::Redacted(_) | Value::Ephemeral(_) | Value::Gone);
    }

    pub fn is_null(&self) -> bool {
        return matches!(self, Value::Null);
    }

    pub fn is_unknown(&self) -> bool {
        return matches!(self, Value::Unknown);
    }

    pub fn leaves(&self) -> Vec<(Path, Value)> {
        fn walk(v: &Value, prefix: &mut Path, out: &mut Vec<(Path, Value)>) {
            match v {
                Value::Object(m) if !m.is_empty() => {
                    for (k, child) in m {
                        prefix.0.push(Seg::Key(k.clone()));
                        walk(child, prefix, out);
                        prefix.0.pop();
                    }
                },
                Value::Array(a) if !a.is_empty() => {
                    for (i, child) in a.iter().enumerate() {
                        prefix.0.push(Seg::Index(i));
                        walk(child, prefix, out);
                        prefix.0.pop();
                    }
                },
                other => out.push((prefix.clone(), other.clone())),
            }
        }

        let mut out = Vec::new();
        walk(self, &mut Path::root(), &mut out);
        return out;
    }

    pub fn marker_on_path(&self, path: &Path) -> Option<&Value> {
        let mut cur = self;
        for seg in &path.0 {
            if cur.is_unknown() || cur.redacted().is_some() {
                return Some(cur);
            }
            cur = cur.step(seg)?;
        }
        return if cur.is_unknown() || cur.redacted().is_some() {
            Some(cur)
        } else {
            None
        };
    }

    pub fn object() -> Value {
        return Value::Object(BTreeMap::new());
    }

    pub fn redacted(&self) -> Option<Option<&Hash>> {
        return match self {
            Value::Redacted(h) => Some(h.as_ref()),
            _ => None,
        };
    }

    pub fn remove_pattern(&mut self, pattern: &[PatSeg]) {
        let Some((first, rest)) = pattern.split_first() else {
            *self = Value::Null;
            return;
        };
        match (self, first) {
            (Value::Object(m), PatSeg::Any) => {
                if rest.is_empty() {
                    m.clear();
                } else {
                    for child in m.values_mut() {
                        child.remove_pattern(rest);
                    }
                }
            },
            (Value::Object(m), PatSeg::Key(k)) => {
                if rest.is_empty() {
                    m.remove(k);
                } else if let Some(child) = m.get_mut(k) {
                    child.remove_pattern(rest);
                }
            },
            (Value::Array(a), PatSeg::Any) => {
                for child in a.iter_mut() {
                    child.remove_pattern(rest);
                }
            },
            (Value::Array(a), PatSeg::Index(i)) => {
                if let Some(child) = a.get_mut(*i) {
                    child.remove_pattern(rest);
                }
            },
            _ => { },
        }
    }

    pub fn set(&mut self, path: &Path, val: Value) -> bool {
        let Some((last, parents)) = path.0.split_last() else {
            *self = val;
            return true;
        };
        let mut cur = self;
        for seg in parents {
            cur = match (cur, seg) {
                (Value::Object(m), Seg::Key(k)) => m.entry(k.clone()).or_insert_with(Value::object),
                (Value::Array(a), Seg::Index(i)) => match a.get_mut(*i) {
                    Some(x) => x,
                    None => return false,
                },
                (cur @ Value::Null, Seg::Key(k)) => {
                    *cur = Value::object();
                    cur.as_object_mut().unwrap().entry(k.clone()).or_insert(Value::Null)
                },
                _ => return false,
            };
        }
        return match (cur, last) {
            (Value::Object(m), Seg::Key(k)) => {
                m.insert(k.clone(), val);
                true
            },
            (Value::Array(a), Seg::Index(i)) => match a.get_mut(*i) {
                Some(x) => {
                    *x = val;
                    true
                },
                None => false,
            },
            (cur @ Value::Null, Seg::Key(k)) => {
                let mut m = BTreeMap::new();
                m.insert(k.clone(), val);
                *cur = Value::Object(m);
                true
            },
            _ => false,
        };
    }

    fn step(&self, seg: &Seg) -> Option<&Value> {
        return match (self, seg) {
            (Value::Object(m), Seg::Key(k)) => m.get(k),
            (Value::Array(a), Seg::Index(i)) => a.get(*i),
            _ => None,
        };
    }

    pub fn to_json(&self) -> Option<Json> {
        return Some(match self {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(*b),
            Value::Number(n) => Json::Number(n.clone()),
            Value::String(s) => Json::String(s.clone()),
            Value::Array(a) => Json::Array(a.iter().map(Value::to_json).collect::<Option<_>>()?),
            Value::Object(m) => {
                let mut out = serde_json::Map::new();
                for (k, v) in m {
                    out.insert(k.clone(), v.to_json()?);
                }
                Json::Object(out)
            },
            Value::Ephemeral(_) => serde_json::json!({
                EPHEMERAL_KEY: true
            }),
            Value::Unknown | Value::Redacted(_) | Value::Gone => return None,
        });
    }
}

impl Default for Value {
    fn default() -> Value {
        return Value::Null;
    }
}

impl From<Json> for Value {
    fn from(v: Json) -> Value {
        return match v {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(b),
            Json::Number(n) => match n.as_f64() {
                Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9007199254740992.0 => {
                    Value::Number(serde_json::Number::from(f as i64))
                },
                _ => Value::Number(n),
            },
            Json::String(s) => Value::String(s),
            Json::Array(a) => Value::Array(a.into_iter().map(Value::from).collect()),
            Json::Object(m) => Value::Object(m.into_iter().map(|(k, v)| (k, Value::from(v))).collect()),
        };
    }
}

impl PartialEq<Json> for Value {
    fn eq(&self, other: &Json) -> bool {
        return *self == Value::from(other.clone());
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        fn marker<S: Serializer>(s: S, key: &str, v: impl Serialize) -> Result<S::Ok, S::Error> {
            let mut m = s.serialize_map(Some(1))?;
            m.serialize_entry(key, &v)?;
            return m.end();
        }

        return match self {
            Value::Null => s.serialize_unit(),
            Value::Bool(b) => s.serialize_bool(*b),
            Value::Number(n) => n.serialize(s),
            Value::String(v) => s.serialize_str(v),
            Value::Array(a) => a.serialize(s),
            Value::Object(m) => {
                if m.len() == 1 && m.keys().all(|k| is_escaped_key(k)) {
                    struct Plain<'a>(&'a BTreeMap<String, Value>);

                    impl Serialize for Plain<'_> {
                        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                            return self.0.serialize(s);
                        }
                    }

                    return marker(s, OBJECT_KEY, Plain(m));
                }
                return m.serialize(s);
            },
            Value::Unknown => marker(s, UNKNOWN_KEY, true),
            Value::Redacted(Some(h)) => marker(s, REDACTED_KEY, h),
            Value::Redacted(None) => marker(s, REDACTED_KEY, true),
            Value::Ephemeral(h) => marker(s, EPHEMERAL_KEY, h),
            Value::Gone => marker(s, EPHEMERAL_KEY, ()),
        };
    }
}

impl std::ops::Index<&str> for Value {
    type Output = Value;

    fn index(&self, key: &str) -> &Value {
        return self.get(key).unwrap_or(&NULL);
    }
}

impl std::ops::Index<usize> for Value {
    type Output = Value;

    fn index(&self, i: usize) -> &Value {
        return self.as_array().and_then(|a| a.get(i)).unwrap_or(&NULL);
    }
}

impl std::ops::IndexMut<&str> for Value {
    fn index_mut(&mut self, key: &str) -> &mut Value {
        if let Value::Null = self {
            *self = Value::Object(BTreeMap::new());
        }
        let Value::Object(m) = self else {
            panic!("cannot index {self:?} by key");
        };
        return m.entry(key.to_string()).or_insert(Value::Null);
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        fn decode<E: serde::de::Error>(v: Json) -> Result<Value, E> {
            let Json::Object(m) = v else {
                return Ok(match v {
                    Json::Array(a) => Value::Array(a.into_iter().map(decode).collect::<Result<_, E>>()?),
                    other => Value::from(other),
                });
            };
            if m.len() == 1 {
                let (k, inner) = m.iter().next().unwrap();
                match (k.as_str(), inner) {
                    (UNKNOWN_KEY, Json::Bool(true)) => return Ok(Value::Unknown),
                    (REDACTED_KEY, Json::String(h)) => return Ok(Value::Redacted(Some(Hash(h.clone())))),
                    (REDACTED_KEY, Json::Bool(true)) => return Ok(Value::Redacted(None)),
                    (EPHEMERAL_KEY, Json::String(h)) => return Ok(Value::Ephemeral(Hash(h.clone()))),
                    (EPHEMERAL_KEY, Json::Null) => return Ok(Value::Gone),
                    (OBJECT_KEY, Json::Object(inner)) => {
                        return Ok(
                            Value::Object(
                                inner
                                    .iter()
                                    .map(|(k, v)| Ok((k.clone(), decode(v.clone())?)))
                                    .collect::<Result<_, E>>()?,
                            ),
                        );
                    },
                    (k, _) if is_escaped_key(k) => {
                        return Err(E::custom(format!("malformed marker object with key {k}")));
                    },
                    _ => { },
                }
            }
            return Ok(
                Value::Object(m.into_iter().map(|(k, v)| Ok((k, decode(v)?))).collect::<Result<_, E>>()?),
            );
        }

        return decode(Json::deserialize(d)?);
    }
}
