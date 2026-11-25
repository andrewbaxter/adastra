use std::fmt;
use std::ops::Deref;
use serde::de::DeserializeOwned;
use serde::ser::{
    self,
    Serialize,
    SerializeMap,
    SerializeSeq,
    SerializeStruct,
    Serializer,
};
use serde::{
    Deserialize,
    Deserializer,
};
use crate::node::NodeId;
use crate::value::{
    Expr,
    Json,
    Reference,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input<T> {
    Value(T),
    Expr(Expr),
}

impl<T> Input<T> {
    pub fn value(v: T) -> Input<T> {
        return Input::Value(v);
    }

    pub fn expr(e: Expr) -> Input<T> {
        return Input::Expr(e);
    }

    pub fn reference(r: Reference) -> Input<T> {
        return Input::Expr(Expr::Ref(r));
    }

    pub fn strong(node: impl Into<NodeId>, output: &str) -> Input<T> {
        return Input::Expr(Expr::strong(node, output));
    }

    pub fn weak(node: impl Into<NodeId>, output: &str) -> Input<T> {
        return Input::Expr(Expr::weak(node, output));
    }

    pub fn is_value(&self) -> bool {
        matches!(self, Input::Value(_))
    }

    pub fn get(&self) -> Option<&T> {
        return match self {
            Input::Value(v) => Some(v),
            Input::Expr(_) => None,
        };
    }

    pub fn into_value(self) -> T {
        return match self {
            Input::Value(v) => v,
            Input::Expr(e) => unresolved(&e),
        };
    }
}

fn unresolved(e: &Expr) -> ! {
    panic!("input holds an unresolved expression {e:?}; resources only see resolved inputs")
}

impl<T> Deref for Input<T> {
    type Target = T;

    fn deref(&self) -> &T {
        return match self {
            Input::Value(v) => v,
            Input::Expr(e) => unresolved(e),
        };
    }
}

impl<T> From<T> for Input<T> {
    fn from(v: T) -> Input<T> {
        return Input::Value(v);
    }
}

impl<T: Default> Default for Input<T> {
    fn default() -> Self {
        return Input::Value(T::default());
    }
}

const EXPR_MARKER: &str = "$adastra::Expr";

impl<T: Serialize> Serialize for Input<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        return match self {
            Input::Value(v) => v.serialize(s),
            Input::Expr(e) => s.serialize_newtype_struct(EXPR_MARKER, e),
        };
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Input<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        return T::deserialize(d).map(Input::Value);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprError(pub String);

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}

impl std::error::Error for ExprError { }

impl ser::Error for ExprError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        return ExprError(msg.to_string());
    }
}

pub fn to_expr<T: Serialize + ?Sized>(value: &T) -> Result<Expr, ExprError> {
    return value.serialize(ExprSerializer);
}

pub fn from_json<T: DeserializeOwned>(v: &Json) -> Result<T, serde_json::Error> {
    return T::deserialize(v);
}
struct ExprSerializer;

fn lit(v: impl Into<Json>) -> Result<Expr, ExprError> {
    return Ok(Expr::Lit(v.into()));
}

impl Serializer for ExprSerializer {
    type Ok = Expr;
    type Error = ExprError;
    type SerializeSeq = ListBuilder;
    type SerializeTuple = ListBuilder;
    type SerializeTupleStruct = ListBuilder;
    type SerializeTupleVariant = VariantList;
    type SerializeMap = MapBuilder;
    type SerializeStruct = MapBuilder;
    type SerializeStructVariant = VariantMap;

    fn serialize_bool(self, v: bool) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_i8(self, v: i8) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_i16(self, v: i16) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_i32(self, v: i32) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_i64(self, v: i64) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_u8(self, v: u8) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_u16(self, v: u16) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_u32(self, v: u32) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_u64(self, v: u64) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_f32(self, v: f32) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_f64(self, v: f64) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_char(self, v: char) -> Result<Expr, ExprError> {
        return lit(v.to_string());
    }

    fn serialize_str(self, v: &str) -> Result<Expr, ExprError> {
        return lit(v);
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<Expr, ExprError> {
        return Ok(Expr::List(v.iter().map(|b| Expr::Lit(Json::from(*b))).collect()));
    }

    fn serialize_none(self) -> Result<Expr, ExprError> {
        return lit(Json::Null);
    }

    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<Expr, ExprError> {
        return v.serialize(self);
    }

    fn serialize_unit(self) -> Result<Expr, ExprError> {
        return lit(Json::Null);
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Expr, ExprError> {
        return lit(Json::Null);
    }

    fn serialize_unit_variant(self, _n: &'static str, _i: u32, variant: &'static str) -> Result<Expr, ExprError> {
        return lit(variant);
    }

    fn serialize_newtype_struct<
        T: Serialize + ?Sized,
    >(self, name: &'static str, value: &T) -> Result<Expr, ExprError> {
        if name == EXPR_MARKER {
            let json = serde_json::to_value(value).map_err(|e| ExprError(e.to_string()))?;
            return serde_json::from_value(json).map_err(|e| ExprError(format!("embedded expression: {e}")));
        }
        return value.serialize(self);
    }

    fn serialize_newtype_variant<
        T: Serialize + ?Sized,
    >(self, _n: &'static str, _i: u32, variant: &'static str, value: &T) -> Result<Expr, ExprError> {
        let mut m = std::collections::BTreeMap::new();
        m.insert(variant.to_string(), value.serialize(ExprSerializer)?);
        return Ok(Expr::Map(m));
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<ListBuilder, ExprError> {
        return Ok(ListBuilder(Vec::new()));
    }

    fn serialize_tuple(self, _len: usize) -> Result<ListBuilder, ExprError> {
        return Ok(ListBuilder(Vec::new()));
    }

    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<ListBuilder, ExprError> {
        return Ok(ListBuilder(Vec::new()));
    }

    fn serialize_tuple_variant(
        self,
        _n: &'static str,
        _i: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<VariantList, ExprError> {
        return Ok(VariantList {
            variant: variant,
            items: Vec::new(),
        });
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<MapBuilder, ExprError> {
        return Ok(MapBuilder::default());
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<MapBuilder, ExprError> {
        return Ok(MapBuilder::default());
    }

    fn serialize_struct_variant(
        self,
        _n: &'static str,
        _i: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<VariantMap, ExprError> {
        return Ok(VariantMap {
            variant: variant,
            map: MapBuilder::default(),
        });
    }
}

pub struct ListBuilder(Vec<Expr>);

impl SerializeSeq for ListBuilder {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), ExprError> {
        self.0.push(v.serialize(ExprSerializer)?);
        return Ok(());
    }

    fn end(self) -> Result<Expr, ExprError> {
        return Ok(Expr::List(self.0));
    }
}

impl ser::SerializeTuple for ListBuilder {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), ExprError> {
        return SerializeSeq::serialize_element(self, v);
    }

    fn end(self) -> Result<Expr, ExprError> {
        return SerializeSeq::end(self);
    }
}

impl ser::SerializeTupleStruct for ListBuilder {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), ExprError> {
        return SerializeSeq::serialize_element(self, v);
    }

    fn end(self) -> Result<Expr, ExprError> {
        return SerializeSeq::end(self);
    }
}

pub struct VariantList {
    variant: &'static str,
    items: Vec<Expr>,
}

impl ser::SerializeTupleVariant for VariantList {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), ExprError> {
        self.items.push(v.serialize(ExprSerializer)?);
        return Ok(());
    }

    fn end(self) -> Result<Expr, ExprError> {
        let mut m = std::collections::BTreeMap::new();
        m.insert(self.variant.to_string(), Expr::List(self.items));
        return Ok(Expr::Map(m));
    }
}

#[derive(Default)]
pub struct MapBuilder {
    map: std::collections::BTreeMap<String, Expr>,
    key: Option<String>,
}

impl SerializeMap for MapBuilder {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), ExprError> {
        let k = match key.serialize(ExprSerializer)? {
            Expr::Lit(Json::String(s)) => s,
            Expr::Lit(Json::Number(n)) => n.to_string(),
            Expr::Lit(Json::Bool(b)) => b.to_string(),
            other => {
                return Err(ExprError(format!("map key must be a string, got {other:?}")));
            },
        };
        self.key = Some(k);
        return Ok(());
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), ExprError> {
        let k = self.key.take().ok_or_else(|| ExprError("map value without key".into()))?;
        self.map.insert(k, v.serialize(ExprSerializer)?);
        return Ok(());
    }

    fn end(self) -> Result<Expr, ExprError> {
        return Ok(Expr::Map(self.map));
    }
}

impl SerializeStruct for MapBuilder {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), ExprError> {
        self.map.insert(key.to_string(), v.serialize(ExprSerializer)?);
        return Ok(());
    }

    fn end(self) -> Result<Expr, ExprError> {
        return Ok(Expr::Map(self.map));
    }
}

pub struct VariantMap {
    variant: &'static str,
    map: MapBuilder,
}

impl ser::SerializeStructVariant for VariantMap {
    type Ok = Expr;
    type Error = ExprError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), ExprError> {
        return SerializeStruct::serialize_field(&mut self.map, key, v);
    }

    fn end(self) -> Result<Expr, ExprError> {
        let mut m = std::collections::BTreeMap::new();
        m.insert(self.variant.to_string(), SerializeStruct::end(self.map)?);
        return Ok(Expr::Map(m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{
        Deserialize,
        Serialize,
    };
    use serde_json::json;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "snake_case")]
    enum Kind {
        Plain,
        Sized(u32),
        Named {
            a: Input<String>,
        },
    }

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct Args {
        name: Input<String>,
        size: Input<u32>,
        tags: Vec<Input<String>>,
        nested: Option<Box<Args>>,
        kind: Kind,
        #[serde(skip_serializing_if = "Option::is_none")]
        absent: Option<u8>,
    }

    #[test]
    fn to_expr_mirrors_serde_json_and_embeds_expressions() {
        let args = Args {
            name: "db".to_string().into(),
            size: Input::strong("plan", "size"),
            tags: vec!["a".to_string().into(), Input::weak("other", "tags/0")],
            nested: Some(Box::new(Args {
                name: "inner".to_string().into(),
                size: 3.into(),
                tags: vec![],
                nested: None,
                kind: Kind::Named { a: Input::expr(Expr::map([("x", Expr::strong("n", "y"))])) },
                absent: Some(1),
            })),
            kind: Kind::Sized(2),
            absent: None,
        };
        let e = to_expr(&args).unwrap();
        let Expr::Map(m) = &e else {
            panic!("{e:?}")
        };
        assert_eq!(m["name"], Expr::lit("db"));
        assert_eq!(m["size"], Expr::strong("plan", "size"));
        assert_eq!(m["tags"], Expr::list(vec![Expr::lit("a"), Expr::weak("other", "tags/0")]));
        assert_eq!(m["kind"], Expr::map([("sized", Expr::lit(2))]));
        assert!(!m.contains_key("absent"));
        let Expr::Map(n) = &m["nested"] else {
            panic!()
        };
        assert_eq!(n["nested"], Expr::lit(Json::Null));
        assert_eq!(n["kind"], Expr::map([("named", Expr::map([("a", Expr::map([("x", Expr::strong("n", "y"))]))]))]));
        let nodes: Vec<_> = e.ref_nodes().into_iter().map(|n| n.0).collect();
        assert_eq!(nodes, vec!["n", "other", "plan"]);
        assert_eq!(e.strong_ref_nodes().len(), 2);
        let plain = Args {
            name: "db".to_string().into(),
            size: 1.into(),
            tags: vec!["t".to_string().into()],
            nested: None,
            kind: Kind::Plain,
            absent: None,
        };
        let resolved = resolve(&to_expr(&plain).unwrap());
        assert_eq!(resolved, serde_json::to_value(&plain).unwrap());
        let back: Args = from_json(&resolved).unwrap();
        assert_eq!(back, plain);
        assert_eq!(*back.size, 1);
    }

    #[test]
    fn map_keys_and_bytes() {
        let mut m = std::collections::BTreeMap::new();
        m.insert(3u8, Input::<bool>::strong("x", "y"));
        let e = to_expr(&m).unwrap();
        assert_eq!(e, Expr::map([("3", Expr::strong("x", "y"))]));
        assert_eq!(to_expr(&serde_bytes_like(&[1, 2])).unwrap(), Expr::list(vec![Expr::lit(1), Expr::lit(2)]));
        let mut bad = std::collections::BTreeMap::new();
        bad.insert(vec![1u8], 1);
        assert!(to_expr(&bad).is_err());
        assert_eq!(resolve(&to_expr(&json!({
            "a":[1, null, "s"]
        })).unwrap()), json!({
            "a":[1, null, "s"]
        }));
    }

    fn serde_bytes_like(b: &[u8]) -> Vec<u8> {
        return b.to_vec();
    }

    fn resolve(e: &Expr) -> Json {
        return match e {
            Expr::Lit(v) => v.clone(),
            Expr::Ref(_) => panic!("unresolved"),
            Expr::List(l) => Json::Array(l.iter().map(resolve).collect()),
            Expr::Map(m) => Json::Object(m.iter().map(|(k, v)| (k.clone(), resolve(v))).collect()),
        };
    }
}
