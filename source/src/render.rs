use {
    crate::{
        apply::{
            Action,
            Change,
            CreateAction,
            DiffReport,
        },
        node::{
            NodeId,
            TypeId,
        },
        state::InstanceId,
        value::{
            Seg,
            Value,
        },
    },
    std::fmt::{
        Write,
        self,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Context,
    Create,
    Delete,
    Failure,
    Replace,
    Update,
}

impl Kind {
    pub fn paint(self, text: &str, color: bool) -> String {
        let code = match self {
            Kind::Context => return text.to_string(),
            Kind::Create => "32",
            Kind::Delete => "31",
            Kind::Failure => "1;31",
            Kind::Replace => "35",
            Kind::Update => "33",
        };
        if !color {
            return text.to_string();
        }
        return format!("\x1b[{code}m{text}\x1b[0m");
    }

    pub fn sign(self) -> char {
        return match self {
            Kind::Context => ' ',
            Kind::Create => '+',
            Kind::Delete => '-',
            Kind::Failure => '!',
            Kind::Replace => '±',
            Kind::Update => '~',
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lines(pub Vec<Line>);

impl Lines {
    fn changes(&mut self, changes: &[Change]) {
        let mut sorted: Vec<&Change> = changes.iter().collect();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        let mut shown: &[Seg] = &[];
        for c in sorted {
            let (parents, label) = match c.path.0.split_last() {
                Some((last, parents)) => (parents, Some(last.to_string())),
                None => (&[][..], None),
            };
            let common = shown.iter().zip(parents).take_while(|(a, b)| a == b).count();
            for (i, s) in parents.iter().enumerate().skip(common) {
                self.push(Kind::Context, format!("{}{s}:", "  ".repeat(2 + i)));
            }
            shown = parents;
            if let Some(before) = &c.before {
                self.value(Kind::Delete, 2 + parents.len(), label.clone(), before);
            }
            if let Some(after) = &c.after {
                self.value(Kind::Create, 2 + parents.len(), label, after);
            }
        }
    }

    pub fn diff(report: &DiffReport) -> Lines {
        let mut out = Lines::default();
        if report.actions.is_empty() {
            out.push(Kind::Context, "no changes".to_string());
        }
        for (i, action) in report.actions.iter().enumerate() {
            if i > 0 {
                out.push(Kind::Context, String::new());
            }
            match action {
                Action::Create(
                    CreateAction { node, descriptor, type_id, inputs, changes, replaces: None, forced: false },
                ) if
                    changes.is_empty() => {
                    out.push(Kind::Create, format!("Create {}", Subject {
                        type_id: type_id,
                        descriptor: descriptor,
                        node: node,
                        instance: None,
                    }));
                    out.value(Kind::Create, 2, None, inputs);
                },
                Action::Create(create) => {
                    let forced = if create.forced {
                        " (forced)"
                    } else {
                        ""
                    };
                    out.push(Kind::Replace, format!("Replace{forced} {}", Subject {
                        type_id: &create.type_id,
                        descriptor: &create.descriptor,
                        node: &create.node,
                        instance: create.replaces,
                    }));
                    out.changes(&create.changes);
                },
                Action::Update(update) => {
                    out.push(Kind::Update, format!("Update {}", Subject {
                        type_id: &update.type_id,
                        descriptor: &update.descriptor,
                        node: &update.node,
                        instance: None,
                    }));
                    out.changes(&update.changes);
                },
                Action::Delete(del) => {
                    out.push(Kind::Delete, format!("Delete {}", Subject {
                        type_id: &del.type_id,
                        descriptor: &del.descriptor,
                        node: &del.node,
                        instance: Some(del.instance),
                    }));
                },
                Action::Forget(forget) => {
                    out.push(Kind::Context, format!("Forget {}", Subject {
                        type_id: &forget.type_id,
                        descriptor: &forget.descriptor,
                        node: &forget.node,
                        instance: None,
                    }));
                },
            }
        }
        return out;
    }

    pub fn markdown(&self) -> String {
        let mut body = String::new();
        for line in &self.0 {
            if line.text.is_empty() {
                body.push('\n');
                continue;
            }
            let sign = match line.kind {
                Kind::Update | Kind::Replace => '!',
                k => k.sign(),
            };
            writeln!(body, "{sign} {}", line.text).unwrap();
        }
        let mut longest = 0;
        let mut run = 0;
        for c in body.chars() {
            if c == '`' {
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
        }
        let fence = "`".repeat((longest + 1).max(3));
        return format!("{fence}diff\n{body}{fence}\n");
    }

    pub fn push(&mut self, kind: Kind, text: String) {
        self.0.push(Line {
            kind: kind,
            text: text,
        });
    }

    pub fn text(&self, color: bool) -> String {
        let mut out = String::new();
        for line in &self.0 {
            if line.text.is_empty() {
                out.push('\n');
            } else {
                writeln!(out, "{}", line.kind.paint(&format!("{} {}", line.kind.sign(), line.text), color)).unwrap();
            }
        }
        return out;
    }

    pub fn value(&mut self, kind: Kind, depth: usize, label: Option<String>, v: &Value) {
        let pad = "  ".repeat(depth);
        let leaf = match v {
            Value::Null => Some("null".to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            Value::String(s) => Some(serde_json::to_string(s).expect("a string serializes")),
            Value::Unknown => Some("(known after apply)".to_string()),
            Value::Redacted(_) => Some("(sensitive)".to_string()),
            Value::Ephemeral(_) | Value::Gone => Some("(ephemeral)".to_string()),
            Value::Object(m) if m.is_empty() => Some("{}".to_string()),
            Value::Array(a) if a.is_empty() => Some("[]".to_string()),
            Value::Object(_) | Value::Array(_) => None,
        };
        if let Some(leaf) = leaf {
            self.push(kind, match label {
                Some(l) => format!("{pad}{l}: {leaf}"),
                None => format!("{pad}{leaf}"),
            });
            return;
        }
        let depth = match label {
            Some(l) => {
                self.push(kind, format!("{pad}{l}:"));
                depth + 1
            },
            None => depth,
        };
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    self.value(kind, depth, Some(k.clone()), c);
                }
            },
            Value::Array(a) => {
                for (i, c) in a.iter().enumerate() {
                    self.value(kind, depth, Some(i.to_string()), c);
                }
            },
            _ => unreachable!("scalars are leaves"),
        }
    }
}

pub struct Subject<'a> {
    pub descriptor: &'a str,
    pub instance: Option<InstanceId>,
    pub node: &'a NodeId,
    pub type_id: &'a TypeId,
}

impl fmt::Display for Subject<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({}", self.type_id, self.descriptor, self.node)?;
        if let Some(i) = self.instance {
            write!(f, " {i}")?;
        }
        return f.write_str(")");
    }
}

pub fn use_color(terminal: bool) -> bool {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0");
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if set("FORCE_COLOR") || set("CLICOLOR_FORCE") {
        return true;
    }
    return terminal;
}
