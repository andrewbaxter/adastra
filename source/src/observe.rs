use {
    crate::{
        error::Op,
        node::{
            NodeId,
            TypeId,
        },
        render::{
            Kind,
            Subject,
        },
        state::InstanceId,
        value::Value,
    },
    std::{
        collections::HashMap,
        fmt,
        io::IsTerminal,
        sync::{
            Arc,
            Mutex,
        },
        time::{
            Duration,
            Instant,
            SystemTime,
            UNIX_EPOCH,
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
pub struct CreatedEvent {
    pub descriptor: String,
    pub inputs: Value,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemandedEvent {
    pub descriptor: String,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeposedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created(CreatedEvent),
    Deleted(DeletedEvent),
    Demanded(DemandedEvent),
    Deposed(DeposedEvent),
    Failed(FailedEvent),
    Forgot(ForgotEvent),
    Imported(ImportedEvent),
    Planned(PlannedEvent),
    Refreshed(RefreshedEvent),
    Restored(RestoredEvent),
    Started(StartedEvent),
    Updated(UpdatedEvent),
    Vanished(VanishedEvent),
}

impl Event {
    pub fn node(&self) -> &NodeId {
        return match self {
            Event::Created(e) => &e.node,
            Event::Deleted(e) => &e.node,
            Event::Demanded(e) => &e.node,
            Event::Deposed(e) => &e.node,
            Event::Failed(e) => &e.node,
            Event::Forgot(e) => &e.node,
            Event::Imported(e) => &e.node,
            Event::Planned(e) => &e.node,
            Event::Refreshed(e) => &e.node,
            Event::Restored(e) => &e.node,
            Event::Started(e) => &e.node,
            Event::Updated(e) => &e.node,
            Event::Vanished(e) => &e.node,
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailedEvent {
    pub action: Op,
    pub descriptor: String,
    pub error: String,
    pub instance: Option<InstanceId>,
    pub node: NodeId,
    pub type_id: TypeId,
}

impl FailedEvent {
    pub fn line(&self, took: &str) -> String {
        let action = match self.action {
            Op::Create => "Create",
            Op::Update => "Update",
            Op::Delete => "Delete",
            Op::Refresh => "Refresh",
            Op::Release => "Release",
            Op::Import => "Import",
            Op::Expand => "Expand",
        };
        let subject = Subject {
            type_id: &self.type_id,
            descriptor: &self.descriptor,
            node: &self.node,
            instance: self.instance.filter(|_| self.action.targets_any_instance()),
        };
        return format!("{action} failed {subject}{took}: {}", self.error.replace('\n', "\n    "));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgotEvent {
    pub descriptor: String,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Create,
    Expand,
    Replace(ReplaceIntent),
    Update,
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
        let color = crate::render::use_color(std::io::stderr().is_terminal());
        let started: Mutex<HashMap<(NodeId, Op, Option<InstanceId>), Instant>> = Mutex::new(HashMap::new());
        return Log::new(move |event, running| {
            fn took(
                started: &mut HashMap<(NodeId, Op, Option<InstanceId>), Instant>,
                node: &NodeId,
                action: Op,
                instance: Option<InstanceId>,
            ) -> String {
                let Some(at) = started.remove(&(node.clone(), action, instance)) else {
                    return String::new();
                };
                let d: Duration = at.elapsed();
                let secs = d.as_secs();
                return if secs < 60 {
                    format!(" in {:.1}s", d.as_secs_f64())
                } else if secs < 3600 {
                    format!(" in {}m{:02}s", secs / 60, secs % 60)
                } else {
                    format!(" in {}h{:02}m", secs / 3600, secs / 60 % 60)
                };
            }

            let started = &mut *started.lock().unwrap();
            let (kind, text) = match event {
                Event::Planned(PlannedEvent { node, descriptor, type_id, plan: Intent::Replace(replace) }) => {
                    let subject = Subject {
                        type_id: type_id,
                        descriptor: descriptor,
                        node: node,
                        instance: None,
                    };
                    let text = match (replace.forced, &replace.reason) {
                        (true, _) => format!("Replacing (forced) {subject}"),
                        (false, Some(r)) => format!("Replacing {subject}: {r}"),
                        (false, None) => format!("Replacing {subject}"),
                    };
                    (Kind::Replace, text)
                },
                Event::Planned(_) | Event::Demanded(_) | Event::Deposed(_) | Event::Restored(_) => {
                    return;
                },
                Event::Started(start) => {
                    started.insert((start.node.clone(), start.action, start.instance), Instant::now());
                    let (kind, verb) = match start.action {
                        Op::Create => (Kind::Create, "Creating"),
                        Op::Update => (Kind::Update, "Updating"),
                        Op::Delete => (Kind::Delete, "Deleting"),
                        Op::Refresh => (Kind::Context, "Refreshing"),
                        Op::Release => (Kind::Context, "Releasing"),
                        Op::Import => (Kind::Context, "Importing"),
                        Op::Expand => (Kind::Context, "Expanding"),
                    };
                    (kind, format!("{verb} {}", Subject {
                        type_id: &start.type_id,
                        descriptor: &start.descriptor,
                        node: &start.node,
                        instance: start.instance.filter(|_| start.action.targets_any_instance()),
                    }))
                },
                Event::Created(created) => {
                    let took = took(started, &created.node, Op::Create, None);
                    (Kind::Create, format!("Created {}{took}", Subject {
                        type_id: &created.type_id,
                        descriptor: &created.descriptor,
                        node: &created.node,
                        instance: None,
                    }))
                },
                Event::Updated(updated) => {
                    let took = took(started, &updated.node, Op::Update, Some(updated.instance));
                    (Kind::Update, format!("Updated {}{took}", Subject {
                        type_id: &updated.type_id,
                        descriptor: &updated.descriptor,
                        node: &updated.node,
                        instance: None,
                    }))
                },
                Event::Deleted(deleted) => {
                    let took = took(started, &deleted.node, Op::Delete, Some(deleted.instance));
                    (Kind::Delete, format!("Deleted {}{took}", Subject {
                        type_id: &deleted.type_id,
                        descriptor: &deleted.descriptor,
                        node: &deleted.node,
                        instance: Some(deleted.instance),
                    }))
                },
                Event::Refreshed(refreshed) => {
                    let took = took(started, &refreshed.node, Op::Refresh, Some(refreshed.instance));
                    let subject = Subject {
                        type_id: &refreshed.type_id,
                        descriptor: &refreshed.descriptor,
                        node: &refreshed.node,
                        instance: Some(refreshed.instance),
                    };
                    if refreshed.drifted {
                        (Kind::Update, format!("Refreshed {subject}{took}, drifted"))
                    } else {
                        (Kind::Context, format!("Refreshed {subject}{took}"))
                    }
                },
                Event::Vanished(vanished) => {
                    let took = took(started, &vanished.node, Op::Refresh, Some(vanished.instance));
                    (Kind::Delete, format!("Vanished {}{took}", Subject {
                        type_id: &vanished.type_id,
                        descriptor: &vanished.descriptor,
                        node: &vanished.node,
                        instance: Some(vanished.instance),
                    }))
                },
                Event::Imported(imported) => {
                    let took = took(started, &imported.node, Op::Import, None);
                    (Kind::Context, format!("Imported {}{took}", Subject {
                        type_id: &imported.type_id,
                        descriptor: &imported.descriptor,
                        node: &imported.node,
                        instance: None,
                    }))
                },
                Event::Failed(failed) => {
                    let took = took(started, &failed.node, failed.action, failed.instance);
                    (Kind::Failure, failed.line(&took))
                },
                Event::Forgot(forgot) => {
                    (Kind::Context, format!("Forgot {}", Subject {
                        type_id: &forgot.type_id,
                        descriptor: &forgot.descriptor,
                        node: &forgot.node,
                        instance: None,
                    }))
                },
            };
            let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) % 86400;
            let clock = format!("{:02}:{:02}:{:02}Z [{running} running]", secs / 3600, secs / 60 % 60, secs % 60);
            let clock = if color {
                format!("\x1b[2m{clock}\x1b[0m")
            } else {
                clock
            };
            eprintln!("{clock} {}", kind.paint(&format!("{} {text}", kind.sign()), color));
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedEvent {
    pub descriptor: String,
    pub node: NodeId,
    pub plan: Intent,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshedEvent {
    pub descriptor: String,
    pub drifted: bool,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceIntent {
    pub forced: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedEvent {
    pub action: Op,
    pub descriptor: String,
    pub instance: Option<InstanceId>,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatedEvent {
    pub descriptor: String,
    pub inputs: Value,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VanishedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}
