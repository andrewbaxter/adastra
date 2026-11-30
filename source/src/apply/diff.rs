use {
    crate::{
        sanitize::salted_hash,
        state::Redaction,
        value::{
            Path,
            Seg,
            Value,
        },
    },
    std::collections::BTreeMap,
    super::Change,
};

struct Align(Option<usize>, Option<usize>);

fn align(n: usize, m: usize, eq: impl Fn(usize, usize) -> bool) -> Vec<Align> {
    let mut lcs = vec![
        vec![
            0usize;
            m + 1
        ];
        n + 1
    ];
    for i in (0 .. n).rev() {
        for j in (0 .. m).rev() {
            lcs[i][j] = if eq(i, j) {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let mut removed: Vec<usize> = Vec::new();
    let mut inserted: Vec<usize> = Vec::new();
    let flush = |removed: &mut Vec<usize>, inserted: &mut Vec<usize>, out: &mut Vec<Align>| {
        let pairs = removed.len().min(inserted.len());
        for k in 0 .. pairs {
            out.push(Align(Some(removed[k]), Some(inserted[k])));
        }
        for &i in &removed[pairs..] {
            out.push(Align(Some(i), None));
        }
        for &j in &inserted[pairs..] {
            out.push(Align(None, Some(j)));
        }
        removed.clear();
        inserted.clear();
    };
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if eq(i, j) {
            flush(&mut removed, &mut inserted, &mut out);
            out.push(Align(Some(i), Some(j)));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            removed.push(i);
            i += 1;
        } else {
            inserted.push(j);
            j += 1;
        }
    }
    removed.extend(i .. n);
    inserted.extend(j .. m);
    flush(&mut removed, &mut inserted, &mut out);
    return out;
}

fn change(path: &Path, before: Option<&Value>, after: Option<Value>) -> Change {
    return Change {
        path: path.clone(),
        before: before.cloned(),
        after: after,
        sensitive: false,
    };
}

pub(super) fn diff(salts: &Salts, stored: Option<&Value>, new: &Partial, path: &mut Path, out: &mut Vec<Change>) {
    if let Some(s) = stored && s.redacted().is_some() {
        let same = match fully_known(new) {
            Some(v) => salts.same_redacted(s, &v),
            None => false,
        };
        if !same {
            out.push(change(path, stored, Some(partial_value(new))));
        }
        return;
    }
    if let Some(s) = stored && s.expired().is_some() {
        if matches!(new, Partial::Skip) {
            return;
        }
        let same = match fully_known(new) {
            Some(v) => salts.same_expired(s, &v),
            None => false,
        };
        if !same {
            out.push(change(path, stored, Some(partial_value(new))));
        }
        return;
    }
    match new {
        Partial::Skip => { },
        Partial::Unknown => out.push(change(path, stored, Some(Value::Unknown))),
        Partial::Known(v) => match stored {
            Some(s) => diff_json(salts, s, v, path, out),
            None => out.push(change(path, None, Some(v.clone()))),
        },
        Partial::List(items) => match stored {
            Some(Value::Array(a)) if a.len() == items.len() => {
                for (i, item) in items.iter().enumerate() {
                    path.0.push(Seg::Index(i));
                    diff(salts, a.get(i), item, path, out);
                    path.0.pop();
                }
            },
            Some(Value::Array(a)) => {
                let known: Vec<Option<Value>> = items.iter().map(fully_known).collect();
                for al in align(a.len(), items.len(), |i, j| known[j].as_ref() == Some(&a[i])) {
                    match al {
                        Align(Some(i), Some(j)) => {
                            path.0.push(Seg::Index(j));
                            diff(salts, Some(&a[i]), &items[j], path, out);
                            path.0.pop();
                        },
                        Align(Some(i), None) => {
                            path.0.push(Seg::Index(i));
                            out.push(change(path, Some(&a[i]), None));
                            path.0.pop();
                        },
                        Align(None, Some(j)) => {
                            path.0.push(Seg::Index(j));
                            out.push(change(path, None, Some(partial_value(&items[j]))));
                            path.0.pop();
                        },
                        Align(None, None) => { },
                    }
                }
            },
            _ => out.push(change(path, stored, Some(partial_value(new)))),
        },
        Partial::Map(m) => match stored {
            Some(Value::Object(o)) => {
                for (k, item) in m {
                    path.0.push(Seg::Key(k.clone()));
                    diff(salts, o.get(k), item, path, out);
                    path.0.pop();
                }
                for (k, v) in o.iter().filter(|(k, _)| !m.contains_key(*k)) {
                    path.0.push(Seg::Key(k.clone()));
                    out.push(change(path, Some(v), None));
                    path.0.pop();
                }
            },
            _ => out.push(change(path, stored, Some(partial_value(new)))),
        },
    }
}

fn diff_json(salts: &Salts, a: &Value, b: &Value, path: &mut Path, out: &mut Vec<Change>) {
    if a.redacted().is_some() {
        if !salts.same_redacted(a, b) {
            out.push(change(path, Some(a), Some(b.clone())));
        }
        return;
    }
    if a.expired().is_some() {
        if !salts.same_expired(a, b) {
            out.push(change(path, Some(a), Some(b.clone())));
        }
        return;
    }
    if b.is_unknown() {
        out.push(change(path, Some(a), Some(b.clone())));
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, vb) in y {
                path.0.push(Seg::Key(k.clone()));
                match x.get(k) {
                    Some(va) => diff_json(salts, va, vb, path, out),
                    None => out.push(change(path, None, Some(vb.clone()))),
                }
                path.0.pop();
            }
            for (k, va) in x.iter().filter(|(k, _)| !y.contains_key(*k)) {
                path.0.push(Seg::Key(k.clone()));
                out.push(change(path, Some(va), None));
                path.0.pop();
            }
        },
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                path.0.push(Seg::Index(i));
                diff_json(salts, va, vb, path, out);
                path.0.pop();
            }
        },
        (Value::Array(x), Value::Array(y)) => {
            for al in align(x.len(), y.len(), |i, j| x[i] == y[j]) {
                match al {
                    Align(Some(i), Some(j)) => {
                        path.0.push(Seg::Index(j));
                        diff_json(salts, &x[i], &y[j], path, out);
                        path.0.pop();
                    },
                    Align(Some(i), None) => {
                        path.0.push(Seg::Index(i));
                        out.push(change(path, Some(&x[i]), None));
                        path.0.pop();
                    },
                    Align(None, Some(j)) => {
                        path.0.push(Seg::Index(j));
                        out.push(change(path, None, Some(y[j].clone())));
                        path.0.pop();
                    },
                    Align(None, None) => { },
                }
            }
        },
        _ => {
            if a != b {
                out.push(change(path, Some(a), Some(b.clone())));
            }
        },
    }
}

fn fully_known(p: &Partial) -> Option<Value> {
    return match p {
        Partial::Known(v) => Some(v.clone()),
        Partial::Unknown | Partial::Skip => None,
        Partial::List(items) => items.iter().map(fully_known).collect::<Option<Vec<_>>>().map(Value::Array),
        Partial::Map(m) => {
            let mut out = BTreeMap::new();
            for (k, v) in m {
                out.insert(k.clone(), fully_known(v)?);
            }
            Some(Value::Object(out))
        },
    };
}

pub(crate) fn mirror_outputs(prior: &Value, inputs: &Value) -> Value {
    let mut outs = prior.clone();
    for (p, v) in inputs.leaves() {
        if prior.at(&p).is_some() {
            outs.set(&p, v);
        }
    }
    return outs;
}

pub(super) enum Partial {
    Known(Value),
    List(Vec<Partial>),
    Map(BTreeMap<String, Partial>),
    Skip,
    Unknown,
}

pub(super) fn partial_value(p: &Partial) -> Value {
    return match p {
        Partial::Known(v) => v.clone(),
        Partial::Unknown | Partial::Skip => Value::Unknown,
        Partial::List(items) => Value::Array(items.iter().map(partial_value).collect()),
        Partial::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), partial_value(v))).collect()),
    };
}

pub(super) struct Salts<'a> {
    pub red: Option<&'a Redaction>,
    pub salt: &'a str,
}

impl Salts<'_> {
    fn same_expired(&self, marker: &Value, v: &Value) -> bool {
        let Some(h) = marker.expired() else {
            return false;
        };
        return v.expired() == Some(h) || salted_hash(self.salt, v) == *h;
    }

    fn same_redacted(&self, marker: &Value, v: &Value) -> bool {
        if v.redacted().is_some() {
            return marker.redacted() == v.redacted();
        }
        return self.red.is_some_and(|r| marker.redacted().is_some_and(|h| *h == r.hash(v)));
    }
}
