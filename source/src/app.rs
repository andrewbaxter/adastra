use {
    aargvark::{
        Aargvark,
        vark,
    },
    crate::{
        apply::{
            Options,
            apply_with,
            plan_with,
            refresh_with,
        },
        error::ApplyError,
        graph::Graph,
        resource::Registry,
        store::{
            StateStore,
            StoreError,
            encode,
            holder,
        },
    },
    std::sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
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
    Plan,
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
    #[error("{source}; the state was written to {} instead", .fallback.display())]
    Saved {
        fallback: std::path::PathBuf,
        source: StoreError,
    },
    #[error(transparent)]
    Store(
        #[from]
        StoreError,
    ),
    #[error("{source}; writing the state to {fallback} also failed, so it was printed above")]
    Unsaved {
        fallback: String,
        source: StoreError,
    },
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
        Command::Plan => {
            let (state, _) = store.load().await?;
            println!("{}", plan_with(graph, &state, registry, options).await?);
            return Ok(());
        },
        Command::Apply | Command::Destroy | Command::Refresh => { },
    }
    let name = match command {
        Command::Apply => "apply",
        Command::Destroy => "destroy",
        _ => "refresh",
    };
    store.lock(&holder(name)).await?;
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
        let empty = Graph::new();
        let (state, result) = match command {
            Command::Refresh => {
                let (state, result) = refresh_with(state, registry, &options).await.into_parts();
                (state, result.map(|r| format!("{r:?}")))
            },
            _ => {
                let target = if command == Command::Destroy {
                    &empty
                } else {
                    graph
                };
                let (state, result) = apply_with(target, state, registry, &options).await.into_parts();
                (state, result.map(|r| format!("{r:?}")))
            },
        };
        interrupt.abort();
        let saved = match store.save(&state, &revision).await {
            Ok(_) => Ok(()),
            Err(source) => {
                let fallback = std::path::PathBuf::from(format!("errored-state-{}.json", std::process::id()));
                Err(match tokio::fs::write(&fallback, encode(&state)).await {
                    Ok(()) => Error::Saved {
                        fallback: fallback,
                        source: source,
                    },
                    Err(e) => {
                        eprintln!("{}", String::from_utf8_lossy(&encode(&state)));
                        Error::Unsaved {
                            fallback: format!("{}: {e}", fallback.display()),
                            source: source,
                        }
                    },
                })
            },
        };
        return match (result, saved) {
            (Ok(summary), Ok(())) => {
                println!("{summary}");
                Ok(())
            },
            (Err(e), Ok(())) => Err(Error::Apply(e)),
            (result, Err(e)) => {
                match result {
                    Ok(summary) => println!("{summary}"),
                    Err(a) => eprintln!("{a}"),
                }
                Err(e)
            },
        };
    }.await;
    let unlocked = store.unlock().await;
    ran?;
    return Ok(unlocked?);
}
