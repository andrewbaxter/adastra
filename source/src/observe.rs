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
        plan: Intent,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Create,
    Expand,
    Replace {
        forced: bool,
        reason: Option<String>,
    },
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
        let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let started: Mutex<HashMap<(NodeId, Op, Option<InstanceId>), Instant>> = Mutex::new(HashMap::new());
        return Log::new(move |event, running| {
            let started = &mut *started.lock().unwrap();
            let (kind, text) = match event {
                Event::Planned { node, descriptor, plan: Intent::Replace { forced, reason } } => {
                    let why = match (forced, reason) {
                        (true, _) => " (forced)".to_string(),
                        (false, Some(r)) => format!(" ({r})"),
                        (false, None) => String::new(),
                    };
                    (Kind::Replace, format!("{}: replacing{why}", who(node, descriptor, None)))
                },
                Event::Planned { .. } | Event::Demanded { .. } | Event::Deposed { .. } | Event::Restored { .. } => {
                    return;
                },
                Event::Started { node, descriptor, action, instance } => {
                    started.insert((node.clone(), *action, *instance), Instant::now());
                    let (kind, verb) = match action {
                        Op::Create => (Kind::Create, "creating"),
                        Op::Update => (Kind::Update, "updating"),
                        Op::Delete => (Kind::Delete, "deleting"),
                        Op::Refresh => (Kind::Context, "refreshing"),
                        Op::Fetch => (Kind::Context, "fetching"),
                        Op::Import => (Kind::Context, "importing"),
                        Op::Expand => (Kind::Context, "expanding"),
                    };
                    (kind, format!("{}: {verb}", who(node, descriptor, *instance)))
                },
                Event::Created { node, descriptor, instance, .. } => {
                    let took = took(started, node, Op::Create, None);
                    (Kind::Create, format!("{}: created{took}", who(node, descriptor, Some(*instance))))
                },
                Event::Updated { node, descriptor, instance, .. } => {
                    let took = took(started, node, Op::Update, Some(*instance));
                    (Kind::Update, format!("{}: updated{took}", who(node, descriptor, Some(*instance))))
                },
                Event::Deleted { node, descriptor, instance } => {
                    let took = took(started, node, Op::Delete, Some(*instance));
                    (Kind::Delete, format!("{}: deleted{took}", who(node, descriptor, Some(*instance))))
                },
                Event::Refreshed { node, descriptor, instance, drifted } => {
                    let took = took(started, node, Op::Refresh, Some(*instance));
                    let who = who(node, descriptor, Some(*instance));
                    if *drifted {
                        (Kind::Update, format!("{who}: refreshed{took}, drifted"))
                    } else {
                        (Kind::Context, format!("{who}: refreshed{took}"))
                    }
                },
                Event::Vanished { node, descriptor, instance } => {
                    let took = took(started, node, Op::Refresh, Some(*instance));
                    (Kind::Delete, format!("{}: vanished{took}", who(node, descriptor, Some(*instance))))
                },
                Event::Imported { node, descriptor, instance } => {
                    let took = took(started, node, Op::Import, None);
                    (Kind::Context, format!("{}: imported{took}", who(node, descriptor, Some(*instance))))
                },
                Event::Failed { node, descriptor, action, instance, error } => {
                    let took = took(started, node, *action, *instance);
                    (
                        Kind::Failure,
                        format!(
                            "{}: {action} failed{took}: {}",
                            who(node, descriptor, *instance),
                            error.replace('\n', "\n    ")
                        ),
                    )
                },
                Event::Forgot { node, descriptor } => {
                    (Kind::Context, format!("{}: forgotten", who(node, descriptor, None)))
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
