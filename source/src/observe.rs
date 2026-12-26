use {
    crate::{
        error::Op,
        node::NodeId,
        render::{
            Kind,
            who,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemandedEvent {
    pub descriptor: String,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeposedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgotEvent {
    pub descriptor: String,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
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
                Event::Planned(PlannedEvent { node, descriptor, plan: Intent::Replace(replace) }) => {
                    let why = match (replace.forced, &replace.reason) {
                        (true, _) => " (forced)".to_string(),
                        (false, Some(r)) => format!(" ({r})"),
                        (false, None) => String::new(),
                    };
                    (Kind::Replace, format!("{}: replacing{why}", who(node, descriptor, None)))
                },
                Event::Planned(_) | Event::Demanded(_) | Event::Deposed(_) | Event::Restored(_) => {
                    return;
                },
                Event::Started(start) => {
                    started.insert((start.node.clone(), start.action, start.instance), Instant::now());
                    let (kind, verb) = match start.action {
                        Op::Create => (Kind::Create, "creating"),
                        Op::Update => (Kind::Update, "updating"),
                        Op::Delete => (Kind::Delete, "deleting"),
                        Op::Refresh => (Kind::Context, "refreshing"),
                        Op::Release => (Kind::Context, "releasing"),
                        Op::Import => (Kind::Context, "importing"),
                        Op::Expand => (Kind::Context, "expanding"),
                    };
                    (kind, format!("{}: {verb}", who(&start.node, &start.descriptor, start.instance)))
                },
                Event::Created(created) => {
                    let took = took(started, &created.node, Op::Create, None);
                    (
                        Kind::Create,
                        format!("{}: created{took}", who(&created.node, &created.descriptor, Some(created.instance))),
                    )
                },
                Event::Updated(updated) => {
                    let took = took(started, &updated.node, Op::Update, Some(updated.instance));
                    (
                        Kind::Update,
                        format!("{}: updated{took}", who(&updated.node, &updated.descriptor, Some(updated.instance))),
                    )
                },
                Event::Deleted(deleted) => {
                    let took = took(started, &deleted.node, Op::Delete, Some(deleted.instance));
                    (
                        Kind::Delete,
                        format!("{}: deleted{took}", who(&deleted.node, &deleted.descriptor, Some(deleted.instance))),
                    )
                },
                Event::Refreshed(refreshed) => {
                    let took = took(started, &refreshed.node, Op::Refresh, Some(refreshed.instance));
                    let who = who(&refreshed.node, &refreshed.descriptor, Some(refreshed.instance));
                    if refreshed.drifted {
                        (Kind::Update, format!("{who}: refreshed{took}, drifted"))
                    } else {
                        (Kind::Context, format!("{who}: refreshed{took}"))
                    }
                },
                Event::Vanished(vanished) => {
                    let took = took(started, &vanished.node, Op::Refresh, Some(vanished.instance));
                    (
                        Kind::Delete,
                        format!(
                            "{}: vanished{took}",
                            who(&vanished.node, &vanished.descriptor, Some(vanished.instance))
                        ),
                    )
                },
                Event::Imported(imported) => {
                    let took = took(started, &imported.node, Op::Import, None);
                    (
                        Kind::Context,
                        format!(
                            "{}: imported{took}",
                            who(&imported.node, &imported.descriptor, Some(imported.instance))
                        ),
                    )
                },
                Event::Failed(failed) => {
                    let took = took(started, &failed.node, failed.action, failed.instance);
                    (
                        Kind::Failure,
                        format!(
                            "{}: {} failed{took}: {}",
                            who(&failed.node, &failed.descriptor, failed.instance),
                            failed.action,
                            failed.error.replace('\n', "\n    ")
                        ),
                    )
                },
                Event::Forgot(forgot) => {
                    (Kind::Context, format!("{}: forgotten", who(&forgot.node, &forgot.descriptor, None)))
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshedEvent {
    pub descriptor: String,
    pub drifted: bool,
    pub instance: InstanceId,
    pub node: NodeId,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedEvent {
    pub action: Op,
    pub descriptor: String,
    pub instance: Option<InstanceId>,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatedEvent {
    pub descriptor: String,
    pub inputs: Value,
    pub instance: InstanceId,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VanishedEvent {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
}
