use {
    crate::{
        error::Op,
        node::NodeId,
        state::InstanceId,
        value::Value,
    },
    std::{
        fmt,
        sync::{
            Arc,
            Mutex,
        },
    },
};

#[derive(Clone, Default, Debug)]
pub struct Collect(Arc<Mutex<Vec<(Event, usize)>>>);

impl Collect {
    pub fn entries(&self) -> Vec<(Event, usize)> {
        return self.0.lock().unwrap().clone();
    }

    pub fn events(&self) -> Vec<Event> {
        return self.entries().into_iter().map(|(e, _)| e).collect();
    }

    pub fn log(&self) -> Log {
        let sink = self.0.clone();
        return Log::new(move |event, in_progress| sink.lock().unwrap().push((event.clone(), in_progress)));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Value,
    },
    Deleted {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Demanded {
        node: NodeId,
        descriptor: String,
    },
    Deposed {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Failed {
        node: NodeId,
        descriptor: String,
        action: Op,
        instance: Option<InstanceId>,
        error: String,
    },
    Forgot {
        node: NodeId,
        descriptor: String,
    },
    Imported {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Planned {
        node: NodeId,
        descriptor: String,
        plan: String,
    },
    Refreshed {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        drifted: bool,
    },
    Restored {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Started {
        node: NodeId,
        descriptor: String,
        action: Op,
        instance: Option<InstanceId>,
    },
    Updated {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Value,
    },
    Vanished {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
}

impl Event {
    pub fn node(&self) -> &NodeId {
        return match self {
            Event::Planned { node, .. } |
            Event::Started { node, .. } |
            Event::Failed { node, .. } |
            Event::Demanded { node, .. } |
            Event::Deposed { node, .. } |
            Event::Restored { node, .. } |
            Event::Created { node, .. } |
            Event::Updated { node, .. } |
            Event::Deleted { node, .. } |
            Event::Forgot { node, .. } |
            Event::Refreshed { node, .. } |
            Event::Vanished { node, .. } |
            Event::Imported { node, .. } => node,
        };
    }
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn who(node: &NodeId, d: &str) -> String {
            return if d.is_empty() {
                node.to_string()
            } else {
                format!("{node} ({d})")
            };
        }

        fn at(instance: &Option<InstanceId>) -> String {
            return instance.map(|i| i.to_string()).unwrap_or_default();
        }

        return match self {
            Event::Planned { node, descriptor, plan } => write!(f, "plan {}: {plan}", who(node, descriptor)),
            Event::Started { node, descriptor, action, instance } => {
                write!(f, "{action} {}{} started", who(node, descriptor), at(instance))
            },
            Event::Failed { node, descriptor, action, instance, error } => {
                write!(f, "{action} {}{} failed: {error}", who(node, descriptor), at(instance))
            },
            Event::Demanded { node, descriptor } => write!(f, "demand {}", who(node, descriptor)),
            Event::Deposed { node, descriptor, instance } => {
                write!(f, "depose {}{instance}", who(node, descriptor))
            },
            Event::Restored { node, descriptor, instance } => {
                write!(f, "restore {}{instance}", who(node, descriptor))
            },
            Event::Created { node, descriptor, instance, inputs } => {
                write!(f, "create {}{instance} {inputs}", who(node, descriptor))
            },
            Event::Updated { node, descriptor, instance, inputs } => {
                write!(f, "update {}{instance} {inputs}", who(node, descriptor))
            },
            Event::Deleted { node, descriptor, instance } => {
                write!(f, "delete {}{instance}", who(node, descriptor))
            },
            Event::Forgot { node, descriptor } => write!(f, "forget {}", who(node, descriptor)),
            Event::Refreshed { node, descriptor, instance, drifted } => {
                let note = if *drifted {
                    " (drifted)"
                } else {
                    ""
                };
                write!(f, "refresh {}{instance}{note}", who(node, descriptor))
            },
            Event::Vanished { node, descriptor, instance } => {
                write!(f, "vanished {}{instance}", who(node, descriptor))
            },
            Event::Imported { node, descriptor, instance } => {
                write!(f, "import {}{instance}", who(node, descriptor))
            },
        };
    }
}

#[derive(Clone)]
pub struct Log(Arc<dyn Fn(&Event, usize) + Send + Sync>);

impl Log {
    pub fn event(&self, event: &Event, in_progress: usize) {
        (self.0)(event, in_progress);
    }

    pub fn new(f: impl Fn(&Event, usize) + Send + Sync + 'static) -> Log {
        return Log(Arc::new(f));
    }

    pub fn silent() -> Log {
        return Log::new(|_, _| { });
    }

    pub fn stderr() -> Log {
        return Log::new(|event, in_progress| {
            if in_progress == 0 {
                eprintln!("{event}");
            } else {
                eprintln!("[{in_progress} in progress] {event}");
            }
        });
    }
}

impl Default for Log {
    fn default() -> Log {
        return Log::stderr();
    }
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str("Log");
    }
}
