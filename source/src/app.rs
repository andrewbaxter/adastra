use {
    aargvark::{
        Aargvark,
        vark,
    },
    crate::{
        apply::{
            Checkpoint,
            Options,
            apply_with,
            diff_with,
            refresh_with,
        },
        error::ApplyError,
        graph::Graph,
        observe::{
            Event,
            Log,
        },
        render::{
            Kind,
            Lines,
            who,
        },
        resource::Registry,
        state::State,
        store::{
            StateStore,
            StoreError,
            encode,
        },
    },
    std::{
        io::IsTerminal,
        sync::{
            Arc,
            Mutex,
            atomic::{
                AtomicBool,
                Ordering,
            },
        },
    },
};

pub async fn app(
    graph: &Graph,
    registry: &Registry,
    store: &impl StateStore,
    options: &Options,
) -> Result<(), Error> {
    return run(vark::<Command>(), graph, registry, store, options).await;
}

#[derive(Aargvark, Clone, Copy, Debug, PartialEq, Eq)]
#[vark(break_help)]
pub enum Command {
    Apply,
    Destroy,
    Diff,
    Refresh,
    Unlock,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Apply(
        #[from]
        ApplyError,
    ),
    #[error(transparent)]
    Failed(Failures),
    #[error(transparent)]
    Saved(FallbackSave),
    #[error(transparent)]
    Store(
        #[from]
        StoreError,
    ),
    #[error(transparent)]
    Unsaved(LostState),
}

#[derive(Debug, thiserror::Error)]
#[error("operations failed: {count}")]
pub struct Failures {
    pub count: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("{source}; the state was written to {} instead", .fallback.display())]
pub struct FallbackSave {
    pub fallback: std::path::PathBuf,
    pub source: StoreError,
}

#[derive(Debug, thiserror::Error)]
#[error("{source}; writing a copy of the state also failed ({attempts}), so this run's state changes are lost")]
pub struct LostState {
    pub attempts: String,
    pub source: StoreError,
}

pub async fn run(
    command: Command,
    graph: &Graph,
    registry: &Registry,
    store: &impl StateStore,
    options: &Options,
) -> Result<(), Error> {
    match command {
        Command::Unlock => return Ok(store.unlock().await?),
        Command::Diff => {
            let (state, _) = store.load().await?;
            let lines = Lines::diff(&diff_with(graph, &state, registry, options).await?);
            if std::io::stdout().is_terminal() {
                print!("{}", lines.text(std::env::var_os("NO_COLOR").is_none()));
            } else {
                print!("{}", lines.markdown());
            }
            return Ok(());
        },
        Command::Apply | Command::Destroy | Command::Refresh => { },
    }
    let name = match command {
        Command::Apply => "apply",
        Command::Destroy => "destroy",
        _ => "refresh",
    };
    let since =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    store.lock(&serde_json::json!({
        "command": name,
        "pid": std:: process:: id(),
        "since": since,
    }).to_string()).await?;
    let ran = async {
        let (state, revision) = store.load().await?;
        let mut options = options.clone();
        let cancel = options.cancel.get_or_insert_with(|| Arc::new(AtomicBool::new(false))).clone();
        let interrupt = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("interrupted; finishing the operations in progress, then saving the state");
                cancel.store(true, Ordering::SeqCst);
            }
        });
        let (snapshots, mut latest) = tokio::sync::watch::channel(None::<State>);
        let failures = Arc::new(Mutex::new(Lines::default()));
        let user_log = options.log.clone();
        options.log = Log::new({
            let failures = failures.clone();
            move |event, running| {
                if let Event::Failed(failed) = event {
                    failures
                        .lock()
                        .unwrap()
                        .push(
                            Kind::Failure,
                            format!(
                                "{}: {} failed: {}",
                                who(&failed.node, &failed.descriptor, failed.instance),
                                failed.action,
                                failed.error.replace('\n', "\n    ")
                            ),
                        );
                }
                user_log.event(event, running);
            }
        });
        let user = options.checkpoint.take();
        options.checkpoint = Some(Checkpoint::new(move |state| {
            if let Some(c) = &user {
                c.record(state);
            }
            snapshots.send_replace(Some(state.clone()));
        }));
        let running = async move {
            let empty = Graph::new();
            return match command {
                Command::Refresh => {
                    let (state, result) = refresh_with(state, registry, &options).await.into_parts();
                    (state, result.map(|r| r.to_string()))
                },
                _ => {
                    let target = if command == Command::Destroy {
                        &empty
                    } else {
                        graph
                    };
                    let (state, result) = apply_with(target, state, registry, &options).await.into_parts();
                    (state, result.map(|r| r.to_string()))
                },
            };
        };
        let saving = async move {
            let mut revision = revision;
            while latest.changed().await.is_ok() {
                let Some(snapshot) = latest.borrow_and_update().clone() else {
                    continue;
                };
                match store.save(&snapshot, &revision).await {
                    Ok(r) => revision = r,
                    Err(e) => eprintln!("saving the state during the run failed; the final save will retry: {e}"),
                }
            }
            return revision;
        };
        let ((state, result), revision) = futures_util::future::join(running, saving).await;
        interrupt.abort();
        let saved = match store.save(&state, &revision).await {
            Ok(_) => Ok(()),
            Err(source) => {
                let name = format!("errored-state-{}.json", std::process::id());
                let mut attempts = Vec::new();
                let mut fallback = None;
                for dir in [std::path::PathBuf::from("."), std::env::temp_dir()] {
                    let path = dir.join(&name);
                    match tokio::fs::write(&path, encode(&state)).await {
                        Ok(()) => {
                            fallback = Some(path);
                            break;
                        },
                        Err(e) => attempts.push(format!("{}: {e}", path.display())),
                    }
                }
                Err(match fallback {
                    Some(fallback) => Error::Saved(FallbackSave {
                        fallback: fallback,
                        source: source,
                    }),
                    None => Error::Unsaved(LostState {
                        attempts: attempts.join("; "),
                        source: source,
                    }),
                })
            },
        };
        let failures = std::mem::take(&mut *failures.lock().unwrap());
        if !failures.0.is_empty() {
            let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
            eprint!("\nFailed:\n{}", failures.text(color));
        }
        let result = match result {
            Ok(summary) => {
                println!("{summary}");
                Ok(())
            },
            Err(_) if !failures.0.is_empty() => Err(Error::Failed(Failures { count: failures.0.len() })),
            Err(e) => Err(Error::Apply(e)),
        };
        return match (result, saved) {
            (result, Ok(())) => result,
            (Ok(()), Err(e)) => Err(e),
            (Err(a), Err(e)) => {
                eprintln!("{a}");
                Err(e)
            },
        };
    }.await;
    let unlocked = store.unlock().await;
    ran?;
    return Ok(unlocked?);
}
