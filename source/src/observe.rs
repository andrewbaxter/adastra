use crate::node::NodeId;
use crate::state::InstanceId;
use crate::value::Json;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Planned {
        node: NodeId,
        descriptor: String,
        plan: String,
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
    Restored {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Created {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Json,
    },
    Updated {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Json,
    },
    Deleted {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Forgot {
        node: NodeId,
        descriptor: String,
    },
    Refreshed {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        drifted: bool,
    },
    Vanished {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Imported {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
}

impl Event {
    pub fn node(&self) -> &NodeId {
        return match self {
            Event::Planned { node, .. } |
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

        return match self {
            Event::Planned { node, descriptor, plan } => write!(f, "plan {}: {plan}", who(node, descriptor)),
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

pub trait Observer {
    fn event(&mut self, event: Event);
}

impl Observer for () {
    fn event(&mut self, _: Event) { }
}

#[derive(Default, Debug)]
pub struct Collect(pub Vec<Event>);

impl Observer for Collect {
    fn event(&mut self, event: Event) {
        self.0.push(event);
    }
}
pub struct Stderr;

impl Observer for Stderr {
    fn event(&mut self, event: Event) {
        eprintln!("{event}");
    }
}
