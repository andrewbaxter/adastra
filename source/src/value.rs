use std::collections::{
    BTreeMap,
    BTreeSet,
};
use serde::{
    Deserialize,
    Serialize,
};
use crate::node::NodeId;

pub type Json = serde_json::Value;
pub type Path = Vec<String>;

pub fn path(s: &str) -> Path {
    return if s.is_empty() {
        Vec::new()
    } else {
        s.split('/').map(str::to_string).collect()
    };
}

pub fn path_str(p: &[String]) -> String {
    return p.join("/");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub node: NodeId,
    pub path: Path,
    #[serde(default)]
    pub weak: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    Lit(Json),
    Ref(Reference),
    List(Vec<Expr>),
    Map(BTreeMap<String, Expr>),
}

impl From<Json> for Expr {
    fn from(v: Json) -> Expr {
        return Expr::Lit(v);
    }
}

macro_rules! lit_from{
    ($($t: ty), *) => {
        $(impl From <$t > for Expr {
            fn from(v: $t) -> Expr {
                Expr::Lit(Json::from(v))
            }
        }) *
    };
}

lit_from!(&str, String, bool, i64, i32, u64, u32, f64);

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

impl From<BTreeMap<String, Expr>> for Expr {
    fn from(m: BTreeMap<String, Expr>) -> Expr {
        return Expr::Map(m);
    }
}

impl Default for Expr {
    fn default() -> Self {
        return Expr::Map(BTreeMap::new());
    }
}

impl Expr {
    pub fn lit(v: impl Into<Json>) -> Expr {
        return Expr::Lit(v.into());
    }

    pub fn strong(node: impl Into<NodeId>, output: &str) -> Expr {
        return Expr::Ref(Reference {
            node: node.into(),
            path: path(output),
            weak: false,
        });
    }

    pub fn weak(node: impl Into<NodeId>, output: &str) -> Expr {
        return Expr::Ref(Reference {
            node: node.into(),
            path: path(output),
            weak: true,
        });
    }

    pub fn list(items: Vec<Expr>) -> Expr {
        return Expr::List(items);
    }

    pub fn map<const N: usize>(entries: [(&str, Expr); N]) -> Expr {
        return Expr::Map(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
    }

    pub fn refs(&self) -> Vec<(Path, &Reference)> {
        let mut out = Vec::new();
        self.walk_refs(&mut Vec::new(), &mut out);
        return out;
    }

    fn walk_refs<'a>(&'a self, prefix: &mut Path, out: &mut Vec<(Path, &'a Reference)>) {
        match self {
            Expr::Lit(_) => { },
            Expr::Ref(r) => out.push((prefix.clone(), r)),
            Expr::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    prefix.push(i.to_string());
                    item.walk_refs(prefix, out);
                    prefix.pop();
                }
            },
            Expr::Map(m) => {
                for (k, v) in m {
                    prefix.push(k.clone());
                    v.walk_refs(prefix, out);
                    prefix.pop();
                }
            },
        }
    }

    pub fn ref_nodes(&self) -> BTreeSet<NodeId> {
        return self.refs().into_iter().map(|(_, r)| r.node.clone()).collect();
    }

    pub fn strong_ref_nodes(&self) -> BTreeSet<NodeId> {
        return self.refs().into_iter().filter(|(_, r)| !r.weak).map(|(_, r)| r.node.clone()).collect();
    }
}

pub const UNKNOWN_KEY: &str = "$unknown";
pub const REDACTED_KEY: &str = "$redacted";
pub const EXPIRED_KEY: &str = "$expired";
pub const GENERATION_PATH: &str = "$generation";

pub fn unknown() -> Json {
    serde_json::json!({
        UNKNOWN_KEY: true
    })
}

pub fn is_unknown(v: &Json) -> bool {
    return v.as_object().is_some_and(|m| m.len() == 1 && m.contains_key(UNKNOWN_KEY));
}

pub fn redacted_hash(v: &Json) -> Option<&str> {
    return marker_str(v, REDACTED_KEY);
}

pub fn expired_hash(v: &Json) -> Option<&str> {
    return marker_str(v, EXPIRED_KEY);
}

fn marker_str<'a>(v: &'a Json, key: &str) -> Option<&'a str> {
    let m = v.as_object()?;
    if m.len() != 1 {
        return None;
    }
    return m.get(key)?.as_str();
}

pub fn expired(hash: String) -> Json {
    serde_json::json!({
        EXPIRED_KEY: hash
    })
}

pub fn is_marker(v: &Json) -> bool {
    return is_unknown(v) || redacted_hash(v).is_some() || expired_hash(v).is_some();
}

pub fn is_generation_path(p: &[String]) -> bool {
    return p.len() == 1 && p[0] == GENERATION_PATH;
}

pub fn marker_on_path<'a>(v: &'a Json, path: &[String]) -> Option<&'a Json> {
    let mut cur = v;
    for seg in path {
        if is_unknown(cur) || redacted_hash(cur).is_some() {
            return Some(cur);
        }
        cur = match cur {
            Json::Object(m) => m.get(seg)?,
            Json::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    return if is_unknown(cur) || redacted_hash(cur).is_some() {
        Some(cur)
    } else {
        None
    };
}

pub fn json_get<'a>(v: &'a Json, path: &[String]) -> Option<&'a Json> {
    let mut cur = v;
    for seg in path {
        cur = match cur {
            Json::Object(m) => m.get(seg)?,
            Json::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    return Some(cur);
}

pub fn json_set(v: &mut Json, path: &[String], val: Json) -> bool {
    let Some((last, parents)) = path.split_last() else {
        *v = val;
        return true;
    };
    let mut cur = v;
    for seg in parents {
        cur = match cur {
            Json::Object(m) => m.entry(seg.clone()).or_insert_with(|| Json::Object(Default::default())),
            Json::Array(a) => match seg.parse::<usize>().ok().and_then(|i| a.get_mut(i)) {
                Some(x) => x,
                None => return false,
            },
            Json::Null => {
                *cur = Json::Object(Default::default());
                cur.as_object_mut().unwrap().entry(seg.clone()).or_insert(Json::Null)
            },
            _ => return false,
        };
    }
    return match cur {
        Json::Object(m) => {
            m.insert(last.clone(), val);
            true
        },
        Json::Array(a) => match last.parse::<usize>().ok().and_then(|i| a.get_mut(i)) {
            Some(x) => {
                *x = val;
                true
            },
            None => false,
        },
        Json::Null => {
            let mut m = serde_json::Map::new();
            m.insert(last.clone(), val);
            *cur = Json::Object(m);
            true
        },
        _ => false,
    };
}

pub fn json_remove_pattern(v: &mut Json, pattern: &[String]) {
    let Some((first, rest)) = pattern.split_first() else {
        *v = Json::Null;
        return;
    };
    match v {
        Json::Object(m) => {
            if first == "*" {
                if rest.is_empty() {
                    m.clear();
                } else {
                    for child in m.values_mut() {
                        json_remove_pattern(child, rest);
                    }
                }
            } else if rest.is_empty() {
                m.remove(first);
            } else if let Some(child) = m.get_mut(first) {
                json_remove_pattern(child, rest);
            }
        },
        Json::Array(a) => {
            if first == "*" {
                for child in a.iter_mut() {
                    json_remove_pattern(child, rest);
                }
            } else if let Some(child) = first.parse::<usize>().ok().and_then(|i| a.get_mut(i)) {
                json_remove_pattern(child, rest);
            }
        },
        _ => { },
    }
}

pub fn json_set_pattern(v: &mut Json, pattern: &[String], val: &Json) -> bool {
    let Some((first, rest)) = pattern.split_first() else {
        *v = val.clone();
        return true;
    };
    let mut any = false;
    match v {
        Json::Object(m) => {
            if first == "*" {
                for child in m.values_mut() {
                    any |= json_set_pattern(child, rest, val);
                }
            } else if let Some(child) = m.get_mut(first) {
                any |= json_set_pattern(child, rest, val);
            }
        },
        Json::Array(a) => {
            if first == "*" {
                for child in a.iter_mut() {
                    any |= json_set_pattern(child, rest, val);
                }
            } else if let Some(child) = first.parse::<usize>().ok().and_then(|i| a.get_mut(i)) {
                any |= json_set_pattern(child, rest, val);
            }
        },
        _ => { },
    }
    return any;
}

pub fn contains_unknown(v: &Json) -> bool {
    if is_unknown(v) {
        return true;
    }
    return match v {
        Json::Object(m) => m.values().any(contains_unknown),
        Json::Array(a) => a.iter().any(contains_unknown),
        _ => false,
    };
}

pub fn json_leaves(v: &Json) -> Vec<(Path, Json)> {
    fn walk(v: &Json, prefix: &mut Path, out: &mut Vec<(Path, Json)>) {
        if is_marker(v) {
            out.push((prefix.clone(), v.clone()));
            return;
        }
        match v {
            Json::Object(m) if !m.is_empty() => {
                for (k, child) in m {
                    prefix.push(k.clone());
                    walk(child, prefix, out);
                    prefix.pop();
                }
            },
            Json::Array(a) if !a.is_empty() => {
                for (i, child) in a.iter().enumerate() {
                    prefix.push(i.to_string());
                    walk(child, prefix, out);
                    prefix.pop();
                }
            },
            other => out.push((prefix.clone(), other.clone())),
        }
    }

    let mut out = Vec::new();
    walk(v, &mut Vec::new(), &mut out);
    return out;
}

pub fn pattern_covers(pattern: &[String], path: &[String]) -> bool {
    return pattern.len() <= path.len() && pattern.iter().zip(path).all(|(a, b)| a == "*" || a == b);
}

pub fn path_leads_to(path: &[String], pattern: &[String]) -> bool {
    return path.len() <= pattern.len() && pattern.iter().zip(path).all(|(a, b)| a == "*" || a == b);
}
