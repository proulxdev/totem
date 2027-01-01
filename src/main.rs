use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde_json::json;
use totem::{
    CommandOutcome, DEFAULT_CONFIG_PATH, DehydrateOptions, Diagnostic, EXIT_FAILURE,
    HydrateOptions, InitOptions, OutputFormat, PromoteOptions, TotemConfig, ValidateOptions,
    dehydrate, hydrate, init, promote, validate,
};

#[derive(Debug, Parser)]
#[command(
    name = "totem",
    version,
    about = "Build-time .rbxm prefab links for Rojo without Roblox Packages or runtime scripts"
)]
struct Cli {
    /// Path to totem.toml configuration file
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Output format (text or json)
    #[arg(long, global = true, value_name = "FORMAT", default_value = "text")]
    format: OutputFormat,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Scaffold a default commented totem.toml in the current directory
    Init(InitArgs),
    /// Hydrate prefab markers in a place file into full models
    Hydrate(HydrateArgs),
    /// Collapse hydrated prefab instances back into canonical pivot stubs
    Dehydrate(DehydrateArgs),
    /// Promote an in-context placed prefab back to its canonical .rbxm file
    Promote(PromoteArgs),
    /// Validate place and model files against banned classes, prefab cycles, missing prefabs, and ref integrity
    Validate(ValidateArgs),
}

#[derive(Debug, Args)]
struct InitArgs {
    /// Overwrite existing totem.toml if present
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct HydrateArgs {
    #[arg(long, value_name = "RAW_RBXL")]
    input: PathBuf,
    #[arg(long, value_name = "GAME_RBXL")]
    output: PathBuf,
    #[arg(long)]
    release: bool,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct DehydrateArgs {
    #[arg(long, value_name = "GAME_RBXL")]
    input: PathBuf,
    #[arg(long, value_name = "DEHYDRATED_RBXL")]
    output: PathBuf,
    #[arg(long)]
    force: bool,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct PromoteArgs {
    #[arg(long, value_name = "GAME_RBXL")]
    input: PathBuf,
    #[arg(long, value_name = "INSTANCE_PATH")]
    instance: String,
    #[arg(long, value_name = "PREFAB_ID")]
    id: Option<String>,
    #[arg(long)]
    keep_root_overrides: bool,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct ValidateArgs {
    #[arg(long, value_name = "FILE_OR_DIR")]
    input: Option<PathBuf>,
    #[arg(value_name = "PATHS")]
    paths: Vec<PathBuf>,
}

fn command_name(cmd: &Commands) -> &'static str {
    match cmd {
        Commands::Init(_) => "init",
        Commands::Hydrate(_) => "hydrate",
        Commands::Dehydrate(_) => "dehydrate",
        Commands::Promote(_) => "promote",
        Commands::Validate(_) => "validate",
    }
}

fn dispatch(cli: Cli) -> (i32, String) {
    let format = cli.format;
    let cmd_name = command_name(&cli.command);

    let outcome = match &cli.command {
        Commands::Init(args) => init(&InitOptions {
            path: cli
                .config
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH)),
            force: args.force,
        }),
        other => match TotemConfig::load(cli.config.as_deref()) {
            Err(err) => CommandOutcome::failure(
                EXIT_FAILURE,
                cmd_name,
                json!({}),
                vec![Diagnostic::error(
                    "CONFIG_ERROR",
                    cli.config
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| DEFAULT_CONFIG_PATH.to_string()),
                    err.to_string(),
                )],
            ),
            Ok(config) => match other {
                Commands::Hydrate(args) => hydrate(
                    &HydrateOptions {
                        input: args.input.clone(),
                        output: args.output.clone(),
                        release: args.release,
                        dry_run: args.dry_run,
                    },
                    &config,
                ),
                Commands::Dehydrate(args) => dehydrate(
                    &DehydrateOptions {
                        input: args.input.clone(),
                        output: args.output.clone(),
                        force: args.force,
                        dry_run: args.dry_run,
                    },
                    &config,
                ),
                Commands::Promote(args) => promote(
                    &PromoteOptions {
                        input: args.input.clone(),
                        instance: args.instance.clone(),
                        id: args.id.clone(),
                        keep_root_overrides: args.keep_root_overrides,
                        dry_run: args.dry_run,
                    },
                    &config,
                ),
                Commands::Validate(args) => {
                    let mut paths = Vec::new();
                    if let Some(input) = &args.input {
                        paths.push(input.clone());
                    }
                    paths.extend(args.paths.iter().cloned());
                    validate(&ValidateOptions { paths }, &config)
                }
                Commands::Init(_) => unreachable!(),
            },
        },
    };

    let rendered = outcome.render(format);
    (outcome.exit_code, rendered)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let (exit_code, rendered) = dispatch(cli);
    if !rendered.is_empty() {
        println!("{rendered}");
    }
    ExitCode::from(exit_code as u8)
}
