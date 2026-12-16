use std::{collections::BTreeMap, path::PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

use crate::sources::ValueSource;

#[derive(Debug, Parser)]
#[command(
    name = "xretype",
    version,
    about = "Typing automation and protected paste helper for xremap"
)]
pub struct Cli {
    /// Read settings from this TOML file.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Execute locally instead of contacting xretyped.
    #[arg(long, global = true)]
    pub standalone: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Type text directly through Enigo/libei.
    Type(TextArgs),
    /// Put text on the clipboard and inject Ctrl+V.
    Paste(PasteArgs),
    /// Resolve a JSON path and paste the scalar value.
    Info(InfoArgs),
    /// Click one named key.
    Key(KeyArgs),
    /// Press a key combination, such as `ctrl shift t`.
    Combo(ComboArgs),
    /// Pause for a number of milliseconds.
    Sleep(SleepArgs),
    /// Show a desktop notification.
    Notify(NotifyArgs),
    /// Manage the native keyboard-layout overlay.
    Overlay(OverlayArgs),
    /// Run a named workflow from automations.yml.
    Run(RunArgs),
    /// Inspect discoverable workflows, layout entries, and personal-information paths.
    Catalog(CatalogArgs),
    /// Explain a workflow without revealing its values.
    Explain(ExplainArgs),
    /// Parse and validate the automation file without executing it.
    Validate,
    /// Migrate the automation file to a newer schema version.
    Migrate(MigrateArgs),
    /// Print a machine-readable JSON Schema for a configuration file.
    Schema(SchemaArgs),
    /// Inspect the local environment and report what is working.
    Doctor,
    /// Generate a shell completion script on standard output.
    Completions(CompletionsArgs),
    /// Inspect or reload the persistent service.
    Daemon(DaemonArgs),
    /// Drive the daemon's single interactive session.
    Session(SessionArgs),
    /// Generate or inspect the xremap integration.
    Xremap(XremapArgs),
    /// Internal native overlay renderer.
    #[command(name = "overlay-host", hide = true)]
    OverlayHost(OverlayHostArgs),
}

#[derive(Debug, Args)]
pub struct CatalogArgs {
    #[command(subcommand)]
    pub command: CatalogCommand,
}

#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// List catalog metadata.
    List(CatalogListArgs),
    /// Describe one catalog entry by its stable ID.
    Describe(CatalogDescribeArgs),
}

#[derive(Debug, Args)]
pub struct CatalogListArgs {
    /// Restrict results to one catalog kind.
    #[arg(long, value_enum)]
    pub kind: Option<CatalogKindArg>,

    /// Emit a JSON array instead of human-readable rows.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct CatalogDescribeArgs {
    /// Stable namespaced catalog ID.
    pub id: String,

    /// Emit a JSON object instead of labeled fields.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ExplainArgs {
    /// Workflow catalog ID, such as workflow:delayed-paste.
    pub id: String,

    /// Emit a JSON object instead of labeled fields.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CatalogKindArg {
    Workflow,
    Snippet,
    Layout,
    Info,
}

#[derive(Debug, Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub command: SessionCommand,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Open the interactive session and print its ID.
    Open(SessionOpenArgs),
    /// Send input to the active field. Text is read from standard input so it
    /// never appears in process arguments.
    Input(SessionInputArgs),
    /// Move to the next field.
    Next(SessionIdArgs),
    /// Move to the previous field.
    Previous(SessionIdArgs),
    /// Close the session with one protected paste of its text.
    Commit(SessionIdArgs),
    /// Discard the session and its text.
    Cancel(SessionIdArgs),
    /// Show the active session without revealing its text.
    Status,
    /// Forward one key to the active session. This is what generated xremap
    /// session mappings launch; it needs no session ID.
    Key(SessionKeyArgs),
    /// Launch many key clients the way xremap does and verify that the daemon
    /// received every key exactly once, in order. The bridge release gate.
    Stress(SessionStressArgs),
}

#[derive(Debug, Args)]
pub struct SessionKeyArgs {
    /// One printable character, or one of: space, enter, backspace, tab,
    /// shift-tab, commit, cancel.
    #[arg(allow_hyphen_values = true)]
    pub key: String,

    /// Test-only counter the daemon uses to prove ordering without reading
    /// what was typed.
    #[arg(long)]
    pub tag: Option<u64>,
}

#[derive(Debug, Args)]
pub struct SessionStressArgs {
    /// How many key clients to launch.
    #[arg(long, default_value_t = 2000)]
    pub keys: u64,

    /// Microseconds to wait between launches; 0 launches as fast as possible.
    #[arg(long, default_value_t = 0)]
    pub gap_us: u64,

    /// Most clients allowed to run at once.
    #[arg(long, default_value_t = 64)]
    pub max_in_flight: usize,

    /// Launch `xretype session key` instead of the lightweight `xretype-key`
    /// client, to measure how much its start-up cost matters.
    #[arg(long)]
    pub full_cli: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SessionKindArg {
    Snippet,
    Palette,
}

#[derive(Debug, Args)]
pub struct SessionOpenArgs {
    #[arg(long, value_enum, default_value_t = SessionKindArg::Snippet)]
    pub kind: SessionKindArg,

    /// Number of fields the session buffers.
    #[arg(long, default_value_t = 1)]
    pub fields: u32,

    /// Idle lifetime in milliseconds; the daemon applies its default and cap.
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Args)]
pub struct SessionIdArgs {
    /// The ID printed by `session open`.
    #[arg(long)]
    pub id: String,
}

#[derive(Debug, Args)]
pub struct SessionInputArgs {
    /// The ID printed by `session open`.
    #[arg(long)]
    pub id: String,

    /// Sequence number: exactly one past the last accepted input, starting at 1.
    #[arg(long)]
    pub seq: u64,

    /// Remove this many trailing characters instead of reading text from
    /// standard input.
    #[arg(long, value_name = "COUNT")]
    pub backspace: Option<u32>,
}

#[derive(Debug, Args)]
pub struct MigrateArgs {
    /// Target schema version. Only 2 is available.
    #[arg(long = "to", value_name = "VERSION", default_value_t = 2)]
    pub to: u32,

    /// Write the migrated document back to the automation file instead of
    /// printing it to standard output.
    #[arg(long)]
    pub write: bool,
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Shell whose completion script should be generated.
    #[arg(value_enum)]
    pub shell: Shell,
}

#[derive(Debug, Args)]
pub struct SchemaArgs {
    /// Which document to describe: `automations` or `config`.
    #[arg(value_name = "TARGET", required_unless_present = "write")]
    pub target: Option<String>,

    /// Regenerate every committed schema under `schemas/` instead of printing.
    #[arg(long, conflicts_with = "target")]
    pub write: bool,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    pub workflow: String,

    /// Bind a workflow parameter as NAME=VALUE. Repeat for multiple values.
    #[arg(long = "param", value_name = "NAME=VALUE", value_parser = parse_parameter)]
    pub parameters: Vec<(String, String)>,
}

impl RunArgs {
    pub fn parameter_map(self) -> anyhow::Result<BTreeMap<String, String>> {
        let mut values = BTreeMap::new();
        for (name, value) in self.parameters {
            if values.insert(name.clone(), value).is_some() {
                anyhow::bail!("parameter '{name}' was supplied more than once");
            }
        }
        Ok(values)
    }
}

fn parse_parameter(value: &str) -> Result<(String, String), String> {
    let (name, value) = value
        .split_once('=')
        .ok_or_else(|| "expected NAME=VALUE".to_owned())?;
    if name.is_empty() {
        return Err("parameter name cannot be empty".to_owned());
    }
    Ok((name.to_owned(), value.to_owned()))
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonCommand,
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    Status,
    Reload,
}

#[derive(Debug, Args)]
pub struct XremapArgs {
    #[command(subcommand)]
    pub command: XremapCommand,
}

#[derive(Debug, Subcommand)]
pub enum XremapCommand {
    /// Regenerate marked blocks in config.yml.
    Generate(XremapGenerateArgs),
    /// List discovered layouts.
    Layouts(XremapRootArgs),
}

#[derive(Debug, Args)]
pub struct XremapRootArgs {
    /// Override the xremap configuration root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct XremapGenerateArgs {
    /// Override the xremap configuration root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Regenerate only one marked block.
    #[arg(long, value_enum)]
    pub only: Option<XremapSection>,

    /// Print the resulting complete config without writing it.
    #[arg(long, conflicts_with = "check")]
    pub dry_run: bool,

    /// Fail when generated content differs from config.yml.
    #[arg(long, conflicts_with = "dry_run")]
    pub check: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum XremapSection {
    Layouts,
    PersonalInfo,
    /// The experimental session mode; needs its own marker pair.
    Session,
}

#[derive(Debug, Args)]
pub struct OverlayHostArgs {
    pub layout: PathBuf,

    #[arg(long, value_enum, default_value_t = OverlayViewArg::Base)]
    pub view: OverlayViewArg,
}

#[derive(Debug, Args)]
pub struct TextArgs {
    #[command(flatten)]
    pub value: ValueArgs,
}

#[derive(Debug, Args)]
pub struct PasteArgs {
    #[command(flatten)]
    pub value: ValueArgs,

    /// Allow the value to be retained in normal clipboard history.
    #[arg(long)]
    pub public: bool,

    /// Return this layout overlay to its base view before pasting.
    #[arg(long, value_name = "LAYOUT")]
    pub overlay_reset: Option<String>,
}

#[derive(Debug, Args)]
pub struct ValueArgs {
    /// Literal text. Omit this when using --stdin.
    #[arg(
        value_name = "TEXT",
        required_unless_present = "stdin",
        conflicts_with = "stdin"
    )]
    pub text: Option<String>,

    /// Read the text from standard input.
    #[arg(long)]
    pub stdin: bool,
}

impl ValueArgs {
    pub fn resolve(self) -> anyhow::Result<String> {
        if self.stdin {
            ValueSource::Stdin.resolve()
        } else {
            ValueSource::Literal(self.text.unwrap_or_default()).resolve()
        }
    }
}

#[derive(Debug, Args)]
pub struct InfoArgs {
    /// Override the configured personal-information JSON file.
    #[arg(long, value_name = "FILE")]
    pub file: Option<PathBuf>,

    /// Type directly instead of using the clipboard.
    #[arg(long = "type", conflicts_with = "public")]
    pub type_text: bool,

    /// Allow the resolved value to be retained in clipboard history.
    #[arg(long)]
    pub public: bool,

    /// Nested keys, as separate arguments or a dotted path.
    #[arg(required = true, value_name = "PATH")]
    pub path: Vec<String>,
}

#[derive(Debug, Args)]
pub struct KeyArgs {
    pub key: String,
}

#[derive(Debug, Args)]
pub struct ComboArgs {
    #[arg(required = true, num_args = 1.., value_name = "KEY")]
    pub keys: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SleepArgs {
    pub milliseconds: u64,
}

#[derive(Debug, Args)]
pub struct NotifyArgs {
    pub message: String,

    #[arg(long, default_value = "xretype")]
    pub title: String,

    #[arg(long, default_value_t = 1500)]
    pub timeout_ms: u32,
}

#[derive(Debug, Args)]
pub struct OverlayArgs {
    #[command(subcommand)]
    pub command: OverlayCommand,
}

#[derive(Debug, Subcommand)]
pub enum OverlayCommand {
    Show {
        name: String,

        #[arg(long, value_enum, default_value_t = OverlayViewArg::Base)]
        view: OverlayViewArg,
    },
    Hide {
        name: Option<String>,
    },
    Toggle {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum OverlayViewArg {
    #[default]
    Base,
    Prefix,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{CatalogCommand, CatalogKindArg, Cli, Command, OverlayCommand, OverlayViewArg};

    #[test]
    fn clap_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn paste_is_sensitive_unless_public_is_present() {
        let cli = Cli::try_parse_from(["xretype", "paste", "secret"]).unwrap();
        let Command::Paste(args) = cli.command else {
            panic!("expected paste command");
        };
        assert!(!args.public);

        let cli = Cli::try_parse_from(["xretype", "paste", "--public", "ordinary"]).unwrap();
        let Command::Paste(args) = cli.command else {
            panic!("expected paste command");
        };
        assert!(args.public);
    }

    #[test]
    fn parses_catalog_filter_and_json_output() {
        let cli =
            Cli::try_parse_from(["xretype", "catalog", "list", "--kind", "workflow", "--json"])
                .unwrap();
        let Command::Catalog(args) = cli.command else {
            panic!("expected catalog command");
        };
        let CatalogCommand::List(args) = args.command else {
            panic!("expected catalog list command");
        };
        assert!(matches!(args.kind, Some(CatalogKindArg::Workflow)));
        assert!(args.json);
    }

    #[test]
    fn paste_can_reset_a_layout_overlay() {
        let cli =
            Cli::try_parse_from(["xretype", "paste", "--overlay-reset", "logic", "∀"]).unwrap();
        let Command::Paste(args) = cli.command else {
            panic!("expected paste command");
        };
        assert_eq!(args.overlay_reset.as_deref(), Some("logic"));
    }

    #[test]
    fn overlay_show_accepts_the_prefix_view() {
        let cli = Cli::try_parse_from(["xretype", "overlay", "show", "logic", "--view", "prefix"])
            .unwrap();
        let Command::Overlay(args) = cli.command else {
            panic!("expected overlay command");
        };
        let OverlayCommand::Show { name, view } = args.command else {
            panic!("expected overlay show command");
        };
        assert_eq!(name, "logic");
        assert!(matches!(view, OverlayViewArg::Prefix));
    }

    #[test]
    fn input_must_be_literal_or_stdin_but_not_both() {
        assert!(Cli::try_parse_from(["xretype", "type"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "type", "text", "--stdin"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "type", "--stdin"]).is_ok());
    }

    #[test]
    fn workflow_parameters_require_name_value_pairs() {
        assert!(Cli::try_parse_from(["xretype", "run", "demo", "--param", "name=value"]).is_ok());
        assert!(Cli::try_parse_from(["xretype", "run", "demo", "--param", "broken"]).is_err());
    }

    #[test]
    fn migrate_defaults_to_version_two_and_prints_unless_write() {
        let cli = Cli::try_parse_from(["xretype", "migrate"]).unwrap();
        let Command::Migrate(args) = cli.command else {
            panic!("expected migrate command");
        };
        assert_eq!(args.to, 2);
        assert!(!args.write);

        let cli = Cli::try_parse_from(["xretype", "migrate", "--to", "2", "--write"]).unwrap();
        let Command::Migrate(args) = cli.command else {
            panic!("expected migrate command");
        };
        assert!(args.write);
    }

    #[test]
    fn session_commands_take_an_id_and_never_text_arguments() {
        assert!(Cli::try_parse_from(["xretype", "session", "open"]).is_ok());
        assert!(
            Cli::try_parse_from(["xretype", "session", "input", "--id", "s1", "--seq", "1"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["xretype", "session", "input", "--id", "s1"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "session", "commit"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "session", "cancel", "--id", "s1"]).is_ok());
        assert!(Cli::try_parse_from(["xretype", "session", "status"]).is_ok());
        // Punctuation keys start with a hyphen and still parse as the key.
        let parsed = Cli::try_parse_from(["xretype", "session", "key", "--tag", "3", "-"]);
        assert!(parsed.is_ok());
        assert!(Cli::try_parse_from(["xretype", "session", "key"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "session", "stress", "--keys", "10"]).is_ok());
    }

    #[test]
    fn completions_require_a_supported_shell() {
        assert!(Cli::try_parse_from(["xretype", "completions", "bash"]).is_ok());
        assert!(Cli::try_parse_from(["xretype", "completions"]).is_err());
        assert!(Cli::try_parse_from(["xretype", "completions", "unsupported"]).is_err());
    }
}
