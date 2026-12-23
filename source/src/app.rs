#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_formats_parse() {
        assert_eq!(parse(&["diff"]), Command::Diff(Output { format: None }));
        assert_eq!(parse(&["diff", "--format", "json"]), Command::Diff(Output { format: Some(Format::Json) }));
        assert_eq!(parse(&["apply", "--format", "json"]), Command::Apply(Output { format: Some(Format::Json) }));
        assert_eq!(parse(&["render-diff", "plan.json", "--format", "markdown"]), Command::RenderDiff(RenderDiffArgs {
            plan: "plan.json".into(),
            format: Some(Format::Markdown),
        }));
        assert_eq!(parse(&["render-diff", "-"]), Command::RenderDiff(RenderDiffArgs {
            plan: "-".into(),
            format: None,
        }));
    }

    fn parse(args: &[&str]) -> Command {
        match aargvark::vark_explicit::<Command>(None, args.iter().map(|a| a.to_string()).collect()) {
            Ok(aargvark::VarkRet::Ok(c)) => return c,
            _ => panic!("{args:?} didn't parse"),
        }
    }
}

use {
    aargvark::{
        Aargvark,
        vark,
    },
    crate::{
        apply::{
            Checkpoint,
            DiffReport,
            Options,
            apply_with,
            diff_with,
            refresh_with,
        },
        error::ApplyError,
        graph::Graph,
        observe::{
            Event,
            FailedEvent,
            Log,
        },
        render::{
            Kind,
            Lines,
            use_color,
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

#[derive(Aargvark, Clone, Debug, PartialEq, Eq)]
#[vark(break_help)]
pub enum Command {
    Apply(Output),
    Destroy(Output),
    Diff(Output),
    Refresh(Output),
    RenderDiff(RenderDiffArgs),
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
    Plan(PlanError),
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

#[derive(Aargvark, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Ansi,
    Json,
    Markdown,
    Plain,
}

#[derive(Debug, thiserror::Error)]
#[error("{source}; writing a copy of the state also failed ({attempts}), so this run's state changes are lost")]
pub struct LostState {
    pub attempts: String,
    pub source: StoreError,
}

#[derive(Aargvark, Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub format: Option<Format>,
}

#[derive(Debug, thiserror::Error)]
#[error("reading the plan {}: {source}", .path.display())]
pub struct PlanError {
    pub path: std::path::PathBuf,
    pub source: std::io::Error,
}

#[derive(Aargvark, Clone, Debug, PartialEq, Eq)]
pub struct RenderDiffArgs {
    pub format: Option<Format>,
    pub plan: std::path::PathBuf,
}

pub async fn run(
    command: Command,
    graph: &Graph,
    registry: &Registry,
    store: &impl StateStore,
    options: &Options,
) -> Result<(), Error> {
    fn print_plan(report: &DiffReport, format: Option<Format>) {
        let lines = || Lines::diff(report);
        match format {
            Some(Format::Json) => println!("{}", serde_json::to_string_pretty(report).expect("plans serialize")),
            Some(Format::Markdown) => print!("{}", lines().markdown()),
            Some(Format::Ansi) => print!("{}", lines().text(true)),
            Some(Format::Plain) => print!("{}", lines().text(false)),
            None => print!("{}", lines().text(use_color(std::io::stdout().is_terminal()))),
        }
    }

    let (name, format) = match &command {
        Command::Unlock => return Ok(store.unlock().await?),
        Command::RenderDiff(args) => {
            let read = if args.plan.as_os_str() == "-" {
                std::io::read_to_string(std::io::stdin())
            } else {
                std::fs::read_to_string(&args.plan)
            };
            let plan =
                read.and_then(|text| serde_json::from_str::<DiffReport>(&text).map_err(std::io::Error::from));
            let plan = plan.map_err(|source| Error::Plan(PlanError {
                path: args.plan.clone(),
                source: source,
            }))?;
            print_plan(&plan, args.format);
            return Ok(());
        },
        Command::Diff(out) => {
            let (state, _) = store.load().await?;
            print_plan(&diff_with(graph, &state, registry, options).await?, out.format);
            return Ok(());
        },
        Command::Apply(out) => ("apply", out.format),
        Command::Destroy(out) => ("destroy", out.format),
        Command::Refresh(out) => ("refresh", out.format),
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
        let failures = Arc::new(Mutex::new(Vec::<FailedEvent>::new()));
        let user_log = options.log.clone();
        options.log = Log::new({
            let failures = failures.clone();
            move |event, running| {
                if let Event::Failed(failed) = event {
                    failures.lock().unwrap().push(failed.clone());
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

            fn parts(r: impl std::fmt::Display + serde::Serialize) -> (String, serde_json::Value) {
                return (r.to_string(), serde_json::to_value(&r).expect("reports serialize"));
            }

            return match name {
                "refresh" => {
                    let (state, result) = refresh_with(state, registry, &options).await.into_parts();
                    (state, result.map(parts))
                },
                _ => {
                    let target = if name == "destroy" {
                        &empty
                    } else {
                        graph
                    };
                    let (state, result) = apply_with(target, state, registry, &options).await.into_parts();
                    (state, result.map(parts))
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
        if !failures.is_empty() {
            let color = match format {
                Some(Format::Ansi) => true,
                Some(Format::Plain | Format::Markdown) => false,
                Some(Format::Json) | None => use_color(std::io::stderr().is_terminal()),
            };
            let mut lines = Lines::default();
            for failed in &failures {
                lines.push(
                    Kind::Failure,
                    format!(
                        "{}: {} failed: {}",
                        who(&failed.node, &failed.descriptor, failed.instance),
                        failed.action,
                        failed.error.replace('\n', "\n    ")
                    ),
                );
            }
            eprint!("\nFailed:\n{}", lines.text(color));
        }
        if format == Some(Format::Json) {
            let out = RunOutput {
                report: result.as_ref().ok().map(|(_, json)| json.clone()),
                failures: failures.clone(),
                error: result.as_ref().err().map(|e| e.to_string()),
            };
            println!("{}", serde_json::to_string_pretty(&out).expect("run output serializes"));
        }
        let result = match result {
            Ok((summary, _)) => {
                if format != Some(Format::Json) {
                    println!("{summary}");
                }
                Ok(())
            },
            Err(_) if !failures.is_empty() => Err(Error::Failed(Failures { count: failures.len() })),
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

#[derive(Debug, serde::Serialize)]
pub struct RunOutput {
    pub error: Option<String>,
    pub failures: Vec<FailedEvent>,
    pub report: Option<serde_json::Value>,
}
