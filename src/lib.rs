pub mod actions;
pub mod automation;
pub mod catalog;
pub mod cli;
pub mod clipboard;
pub mod config;
pub mod daemon;
pub mod doctor;
pub mod input;
pub mod sources;
pub mod visual;
pub mod xremap;

mod schema;
mod stress;

use std::io;

use anyhow::Result;
use clap::CommandFactory;
use clap_complete::generate;

use crate::{
    actions::{Action, Runtime},
    automation::{WorkflowRegistry, migrate_document},
    catalog::{Catalog, CatalogEntry, CatalogKind, WorkflowExplanation},
    cli::{
        CatalogCommand, CatalogKindArg, Cli, Command, DaemonCommand, OverlayCommand,
        SessionCommand, SessionKindArg, XremapCommand, XremapSection,
    },
    clipboard::Sensitivity,
    config::Config,
    visual::{Notification, OverlayOperation, OverlayRequest, OverlayView},
};

pub fn run(cli: Cli) -> Result<()> {
    // `schema` and `doctor` describe the configuration and environment, so
    // they must stay reachable when one of them will not parse.
    if let Command::Schema(args) = &cli.command {
        return match (args.write, args.target.as_deref()) {
            (true, None) => schema::write_all(),
            (false, Some(target)) => schema::print(target),
            // clap enforces both of these on parsed input; `run` is public, so
            // a programmatically built `Cli` must still fail cleanly.
            (true, Some(_)) => anyhow::bail!("--write cannot be combined with TARGET"),
            (false, None) => anyhow::bail!("schema needs a TARGET or --write"),
        };
    }
    // A bridge key is launched per key event by xremap. It needs neither the
    // configuration file nor error notifications (a rejected stale key must
    // not pop a desktop notification), and it must be fast and consistent.
    if let Command::Session(args) = &cli.command
        && let SessionCommand::Key(key) = &args.command
    {
        if cli.standalone {
            anyhow::bail!("--standalone cannot be used with session commands");
        }
        return run_session_key(key);
    }
    if matches!(cli.command, Command::Doctor) {
        return doctor::run(cli.config.as_deref());
    }
    if let Command::Completions(args) = &cli.command {
        let mut command = Cli::command();
        generate(args.shell, &mut command, "xretype", &mut io::stdout());
        return Ok(());
    }

    let config = Config::load(cli.config.as_deref())?;
    let notify_errors = config.feedback.notify_errors;
    let result = dispatch(cli.command, cli.standalone, config);
    if let Err(error) = &result
        && notify_errors
    {
        let _ = visual::notify_error(&error.to_string());
    }
    result
}

fn dispatch(command: Command, standalone: bool, config: Config) -> Result<()> {
    match command {
        Command::Run(args) => {
            let workflow = args.workflow.clone();
            let parameters = args.parameter_map()?;
            if standalone {
                let registry = WorkflowRegistry::load(&config.automation_file())?;
                registry.execute_strings(&workflow, &parameters, &mut Runtime::new(config))
            } else {
                daemon::call(daemon::DaemonRequest::Run {
                    workflow,
                    parameters,
                })?;
                Ok(())
            }
        }
        Command::Validate => {
            let registry = WorkflowRegistry::load(&config.automation_file())?;
            println!(
                "valid: version {}, {} workflow(s), {} snippet(s)",
                registry.version(),
                registry.workflow_count(),
                registry.snippet_count()
            );
            Ok(())
        }
        Command::Migrate(args) => {
            let path = config.automation_file();
            let source = std::fs::read_to_string(&path).map_err(|error| {
                anyhow::anyhow!("could not read automation file {}: {error}", path.display())
            })?;
            let migrated = migrate_document(&source, args.to)?;
            if args.write {
                if migrated == source {
                    println!("{} is already at version {}", path.display(), args.to);
                } else {
                    std::fs::write(&path, &migrated).map_err(|error| {
                        anyhow::anyhow!("could not write {}: {error}", path.display())
                    })?;
                    println!("migrated {} to version {}", path.display(), args.to);
                }
            } else {
                print!("{migrated}");
            }
            Ok(())
        }
        Command::Catalog(args) => {
            match args.command {
                CatalogCommand::List(list) => {
                    let kind = list.kind.map(catalog_kind);
                    let entries = catalog_entries(&config, standalone, kind)?;
                    if list.json {
                        println!("{}", serde_json::to_string_pretty(&entries)?);
                    } else {
                        for entry in &entries {
                            print_catalog_entry(entry);
                        }
                    }
                }
                CatalogCommand::Describe(describe) => {
                    let entry = catalog_describe(&config, standalone, &describe.id)?;
                    if describe.json {
                        println!("{}", serde_json::to_string_pretty(&entry)?);
                    } else {
                        print_catalog_description(&entry);
                    }
                }
            }
            Ok(())
        }
        Command::Explain(args) => {
            let explanation = catalog_explain(&config, standalone, &args.id)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&explanation)?);
            } else {
                print_workflow_explanation(&explanation);
            }
            Ok(())
        }
        Command::Daemon(args) => {
            if standalone {
                anyhow::bail!("--standalone cannot be used with daemon commands");
            }
            let request = match args.command {
                DaemonCommand::Status => daemon::DaemonRequest::Status,
                DaemonCommand::Reload => daemon::DaemonRequest::Reload,
            };
            match daemon::call(request)? {
                daemon::DaemonResponse::Done => println!("ok"),
                daemon::DaemonResponse::Status(status) => print_status(&status),
                _ => anyhow::bail!("xretyped returned an unexpected response"),
            }
            Ok(())
        }
        Command::Session(args) => {
            if standalone {
                anyhow::bail!("--standalone cannot be used with session commands");
            }
            run_session(args.command)
        }
        Command::Xremap(args) => {
            if standalone {
                anyhow::bail!("--standalone is not meaningful for xremap generation commands");
            }
            match args.command {
                XremapCommand::Generate(args) => {
                    let options = xremap::GenerateOptions {
                        root: args.root,
                        section: args.only.map(|section| match section {
                            XremapSection::Layouts => xremap::GenerateSection::Layouts,
                            XremapSection::PersonalInfo => xremap::GenerateSection::PersonalInfo,
                            XremapSection::Session => xremap::GenerateSection::Session,
                        }),
                        dry_run: args.dry_run,
                        check: args.check,
                    };
                    let changed = xremap::generate(&config, &options)?;
                    if !args.dry_run && !args.check {
                        println!("{}", if changed { "updated" } else { "unchanged" });
                    }
                    Ok(())
                }
                XremapCommand::Layouts(args) => {
                    let root = args.root.unwrap_or_else(|| config.xremap_root());
                    for layout in xremap::load_layouts(&root)? {
                        println!(
                            "{}  {:<16} mode={:<18} entries={:>3}  file={}",
                            layout.selector,
                            layout.name,
                            layout.mode,
                            layout.entries.len(),
                            layout.path.display()
                        );
                    }
                    Ok(())
                }
            }
        }
        Command::OverlayHost(args) => visual::run_overlay_host(
            &args.layout,
            match args.view {
                cli::OverlayViewArg::Base => OverlayView::Base,
                cli::OverlayViewArg::Prefix => OverlayView::Prefix,
            },
        ),
        command => {
            let action = command_to_action(command)?;
            if standalone {
                Runtime::new(config).execute(action)
            } else {
                daemon::call(daemon::DaemonRequest::Execute(action))?;
                Ok(())
            }
        }
    }
}

fn run_session_key(args: &cli::SessionKeyArgs) -> Result<()> {
    send_session_key(&args.key, args.tag)
}

/// Forward one key to the active session, stamped with this process's start.
/// Shared by `xretype session key` and the lightweight `xretype-key` client.
pub fn send_session_key(key: &str, tag: Option<u64>) -> Result<()> {
    let key = daemon::BridgeKey::parse(key)?;
    match daemon::call(daemon::DaemonRequest::SessionKey {
        pid: std::process::id(),
        stamp_ns: daemon::process_start_ns(),
        tag,
        key,
    })? {
        daemon::DaemonResponse::Done => Ok(()),
        _ => anyhow::bail!("xretyped returned an unexpected session response"),
    }
}

fn run_session(command: SessionCommand) -> Result<()> {
    use daemon::{DaemonRequest, DaemonResponse, SessionDirection, SessionInput, SessionKind};

    let request = match command {
        SessionCommand::Open(args) => DaemonRequest::SessionOpen {
            kind: match args.kind {
                SessionKindArg::Snippet => SessionKind::Snippet,
                SessionKindArg::Palette => SessionKind::Palette,
            },
            fields: args.fields,
            timeout_ms: args.timeout_ms,
        },
        SessionCommand::Input(args) => DaemonRequest::SessionInput {
            id: args.id,
            seq: args.seq,
            input: match args.backspace {
                Some(count) => SessionInput::Backspace { count },
                None => SessionInput::Text(sources::ValueSource::Stdin.resolve()?),
            },
        },
        SessionCommand::Next(args) => DaemonRequest::SessionNavigate {
            id: args.id,
            direction: SessionDirection::Next,
        },
        SessionCommand::Previous(args) => DaemonRequest::SessionNavigate {
            id: args.id,
            direction: SessionDirection::Previous,
        },
        SessionCommand::Commit(args) => DaemonRequest::SessionCommit { id: args.id },
        SessionCommand::Cancel(args) => DaemonRequest::SessionCancel { id: args.id },
        SessionCommand::Status => DaemonRequest::SessionStatus,
        SessionCommand::Key(args) => return run_session_key(&args),
        SessionCommand::Stress(args) => return stress::run(&args),
    };
    match daemon::call(request)? {
        // Successful input, navigation, and commit are quiet, like actions.
        DaemonResponse::Done => {}
        DaemonResponse::SessionOpened { id } => println!("{id}"),
        DaemonResponse::Cancelled(true) => println!("cancelled"),
        DaemonResponse::Cancelled(false) => println!("no matching session"),
        DaemonResponse::Session(Some(session)) => {
            println!(
                "session {} ({}): field {} of {}, last sequence {}, age {} ms",
                session.id,
                session.kind.label(),
                session.field + 1,
                session.fields,
                session.last_seq,
                session.age_ms
            );
            if session.bridge != daemon::BridgeStats::default() {
                println!("key bridge: {}", stress::describe(&session.bridge));
            }
        }
        DaemonResponse::Session(None) => println!("no active session"),
        _ => anyhow::bail!("xretyped returned an unexpected session response"),
    }
    Ok(())
}

fn catalog_kind(kind: CatalogKindArg) -> CatalogKind {
    match kind {
        CatalogKindArg::Workflow => CatalogKind::Workflow,
        CatalogKindArg::Snippet => CatalogKind::Snippet,
        CatalogKindArg::Layout => CatalogKind::Layout,
        CatalogKindArg::Info => CatalogKind::Info,
    }
}

// Catalog queries prefer the running daemon's live catalog and fall back to a
// local, daemon-independent read when the service is not running. Both paths
// read the same configuration and files, so the result is identical.

fn catalog_entries(
    config: &Config,
    standalone: bool,
    kind: Option<CatalogKind>,
) -> Result<Vec<CatalogEntry>> {
    if !standalone
        && let Some(response) =
            daemon::try_call(daemon::DaemonRequest::Catalog(daemon::CatalogQuery::List {
                kind,
            }))?
    {
        return match response {
            daemon::DaemonResponse::CatalogEntries(entries) => Ok(entries),
            _ => anyhow::bail!("xretyped returned an unexpected catalog response"),
        };
    }
    Ok(Catalog::load(config)?.list(kind).cloned().collect())
}

fn catalog_describe(config: &Config, standalone: bool, id: &str) -> Result<CatalogEntry> {
    if !standalone
        && let Some(response) = daemon::try_call(daemon::DaemonRequest::Catalog(
            daemon::CatalogQuery::Describe { id: id.to_owned() },
        ))?
    {
        return match response {
            daemon::DaemonResponse::CatalogEntry(entry) => Ok(entry),
            _ => anyhow::bail!("xretyped returned an unexpected catalog response"),
        };
    }
    Ok(Catalog::load(config)?.describe(id)?.clone())
}

fn catalog_explain(config: &Config, standalone: bool, id: &str) -> Result<WorkflowExplanation> {
    if !standalone
        && let Some(response) = daemon::try_call(daemon::DaemonRequest::Catalog(
            daemon::CatalogQuery::Explain { id: id.to_owned() },
        ))?
    {
        return match response {
            daemon::DaemonResponse::Explanation(explanation) => Ok(explanation),
            _ => anyhow::bail!("xretyped returned an unexpected catalog response"),
        };
    }
    Catalog::load(config)?.explain_workflow(id)
}

fn print_catalog_entry(entry: &CatalogEntry) {
    println!(
        "{}\t{}\t{}\t{}",
        one_line(&entry.id),
        entry.kind,
        one_line(&entry.label),
        one_line(&entry.summary)
    );
}

fn print_catalog_description(entry: &CatalogEntry) {
    println!("id: {}", entry.id);
    println!("kind: {}", entry.kind);
    println!("label: {}", one_line(&entry.label));
    println!("summary: {}", one_line(&entry.summary));
    println!("source: {}", entry.source.path.display());
    println!("location: {}", entry.source.locator);
}

fn print_workflow_explanation(explanation: &WorkflowExplanation) {
    println!("id: {}", explanation.id);
    println!("summary: {}", one_line(&explanation.summary));
    println!("source: {}", explanation.source.path.display());
    println!("location: {}", explanation.source.locator);
    println!("parameters:");
    if explanation.parameters.is_empty() {
        println!("  none");
    } else {
        for parameter in &explanation.parameters {
            println!(
                "  {}: type={}, required={}, default={}",
                parameter.name,
                parameter.kind,
                parameter.required,
                parameter.default.as_deref().unwrap_or("none")
            );
        }
    }
    println!("actions:");
    for action in &explanation.actions {
        println!(
            "  {}. {}  sensitivity={}  permissions={}  shape={}",
            action.position,
            action.action,
            action.sensitivity,
            if action.permissions.is_empty() {
                "none".to_owned()
            } else {
                action.permissions.join(",")
            },
            action.shape
        );
    }
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn print_status(status: &daemon::DaemonStatus) {
    println!(
        "xretyped {} (pid {}, protocol {})",
        status.version, status.pid, status.protocol_version
    );
    println!(
        "configuration generation: {} ({} workflows)",
        status.config_generation, status.workflow_count
    );
    println!("queue depth: {}", status.queue_depth);
    println!(
        "active workflow: {}",
        status.active_workflow.as_deref().unwrap_or("none")
    );
    println!(
        "active session: {}",
        status.active_session.as_deref().unwrap_or("none")
    );
    println!(
        "active overlay: {}",
        status.active_overlay.as_deref().unwrap_or("none")
    );
    if status.active_jobs.is_empty() {
        println!("active jobs: none");
    } else {
        println!("active jobs:");
        for job in &status.active_jobs {
            println!("  #{} {} ({} ms)", job.id, job.kind, job.age_ms);
        }
    }
    if let Some(error) = &status.last_reload_error {
        println!("last reload error: {error}");
    }
}

fn command_to_action(command: Command) -> Result<Action> {
    match command {
        Command::Type(args) => Ok(Action::Type(args.value.resolve()?)),
        Command::Paste(args) => Ok(Action::Paste {
            text: args.value.resolve()?,
            sensitivity: Sensitivity::from_public(args.public),
            overlay_reset: args.overlay_reset,
        }),
        Command::Info(args) => {
            let path = sources::json::normalize_path(&args.path)?;
            Ok(Action::Info {
                file: args.file,
                path,
                type_text: args.type_text,
                sensitivity: Sensitivity::from_public(args.public),
            })
        }
        Command::Key(args) => Ok(Action::Key(args.key)),
        Command::Combo(args) => Ok(Action::Combo(args.keys)),
        Command::Sleep(args) => Ok(Action::Sleep(args.milliseconds)),
        Command::Notify(args) => Ok(Action::Notify(Notification {
            title: args.title,
            body: args.message,
            timeout_ms: args.timeout_ms,
        })),
        Command::Overlay(args) => {
            let request = match args.command {
                OverlayCommand::Show { name, view } => OverlayRequest {
                    operation: OverlayOperation::Show,
                    name: Some(name),
                    view: match view {
                        cli::OverlayViewArg::Base => OverlayView::Base,
                        cli::OverlayViewArg::Prefix => OverlayView::Prefix,
                    },
                },
                OverlayCommand::Hide { name } => OverlayRequest {
                    operation: OverlayOperation::Hide,
                    name,
                    view: OverlayView::Base,
                },
                OverlayCommand::Toggle { name } => OverlayRequest {
                    operation: OverlayOperation::Toggle,
                    name: Some(name),
                    view: OverlayView::Base,
                },
            };
            Ok(Action::Overlay(request))
        }
        Command::Run(_)
        | Command::Catalog(_)
        | Command::Explain(_)
        | Command::Validate
        | Command::Migrate(_)
        | Command::Schema(_)
        | Command::Doctor
        | Command::Completions(_)
        | Command::Daemon(_)
        | Command::Session(_)
        | Command::Xremap(_)
        | Command::OverlayHost(_) => {
            anyhow::bail!("command is not a primitive action")
        }
    }
}
