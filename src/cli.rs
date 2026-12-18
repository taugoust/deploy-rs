// SPDX-FileCopyrightText: 2020 Serokell <https://serokell.io/>
// SPDX-FileCopyrightText: 2021 Yannik Sander <contact@ysndr.de>
//
// SPDX-License-Identifier: MPL-2.0

use std::collections::HashMap;
use std::io::{stdin, stdout, IsTerminal, Write};
use std::time::Duration;

use clap::{ArgMatches, FromArgMatches, Parser};
use indicatif::{MultiProgress, ProgressBar, ProgressState, ProgressStyle};
use tokio::join;

use crate as deploy;
use crate::command;

use self::deploy::{DeployFlake, ParseFlakeError};
use futures_util::stream::{StreamExt, TryStreamExt};
use log::{debug, error, info, warn};
use serde::Serialize;
use std::path::PathBuf;
use std::process::Stdio;
use thiserror::Error;
use tokio::process::Command;
use tokio::task::JoinSet;

/// Simple Rust rewrite of a simple Nix Flake deployment tool
#[derive(Parser, Debug, Clone)]
#[command(version, author = "Serokell <https://serokell.io/>")]
pub struct Opts {
    /// The flake to deploy
    #[arg(group = "deploy")]
    target: Option<String>,

    /// A list of flakes to deploy alternatively
    #[arg(long, group = "deploy", num_args = 1..)]
    targets: Option<Vec<String>>,
    /// Treat targets as files instead of flakes
    #[clap(short, long)]
    file: Option<String>,
    /// Check signatures when using `nix copy`
    #[arg(short, long)]
    checksigs: bool,
    /// Use the interactive prompt before deployment
    #[arg(short, long)]
    interactive: bool,
    /// Extra arguments to be passed to nix build
    #[arg(last = true)]
    extra_build_args: Vec<String>,

    /// Print detailed deployment output
    #[arg(short, long)]
    verbose: bool,
    /// Print debug logs to output
    #[arg(short, long)]
    debug_logs: bool,
    /// Directory to print logs to (including the background activation process)
    #[arg(long)]
    log_dir: Option<String>,
    /// Disable the progress bars shown for concurrent builds (multiple remote
    /// hosts) on a terminal, letting nix write its output directly — e.g. to
    /// pipe deploy into nix-output-monitor or capture clean CI logs.
    #[arg(long)]
    no_progress: bool,
    /// Disable prefixing lines coming from the remote server with an emoji.
    /// Use this if a script or another tool parses deploy's output and the
    /// prefix would interfere with it.
    #[arg(long)]
    no_demarcate_output: bool,

    /// Keep the build outputs of each built profile
    #[arg(short, long)]
    keep_result: bool,
    /// Location to keep outputs from built profiles in
    #[arg(short, long)]
    result_path: Option<String>,

    /// Skip the automatic pre-build checks
    #[arg(short, long)]
    skip_checks: bool,

    /// Build on remote host
    #[arg(long)]
    remote_build: bool,
    /// Build each system once. Profiles for this machine's system build here,
    /// and so do other systems whose node sets `remoteBuild = false`. Each
    /// other system builds on the answering target holding the most expected
    /// outputs, breaking ties by load per core (first on equal load). With
    /// --builder-group, all known systems use the same rule among answering
    /// builders in that group instead, never here. Results are copied to targets.
    #[arg(long, conflicts_with = "remote_build")]
    build_per_system: bool,
    /// Choose builders from this group, excluding remoteBuild = false nodes.
    /// Prefer cached outputs, then lowest load. Builders need not be deployed.
    /// A system with no answering builder fails.
    #[arg(long, requires = "build_per_system", value_name = "GROUP")]
    builder_group: Option<String>,
    /// Fail a node whose copy takes longer than this many seconds
    #[arg(long)]
    copy_timeout: Option<u64>,

    /// Override the SSH user with the given value
    #[arg(long)]
    ssh_user: Option<String>,
    /// Override the profile user with the given value
    #[arg(long)]
    profile_user: Option<String>,
    /// Override the SSH options used
    #[arg(long, allow_hyphen_values = true)]
    ssh_opts: Option<String>,
    /// Filter profiles by group (merged from profile/node/deploy)
    #[arg(long, num_args = 1..)]
    groups: Option<Vec<String>>,
    /// Override if the connecting to the target node should be considered fast
    #[arg(long)]
    fast_connection: Option<bool>,
    /// Override if a rollback should be attempted if activation fails
    #[arg(long)]
    auto_rollback: Option<bool>,
    /// Override hostname used for the node
    #[arg(long)]
    hostname: Option<String>,
    /// Make activation wait for confirmation, or roll back after a period of time
    #[arg(long)]
    magic_rollback: Option<bool>,
    /// How long activation should wait for confirmation (if using magic-rollback)
    #[arg(long)]
    confirm_timeout: Option<u16>,
    /// How long we should wait for profile activation
    #[arg(long)]
    activation_timeout: Option<u16>,
    /// Where to store temporary files (only used by magic-rollback)
    #[arg(long)]
    temp_path: Option<PathBuf>,
    /// Show what will be activated on the machines
    #[arg(long, conflicts_with_all = ["test", "boot"])]
    dry_activate: bool,
    /// Don't activate, but update the boot loader to boot into the new profile
    #[arg(long, conflicts_with_all = ["test", "dry_activate"])]
    boot: bool,
    /// Activate the configuration, but don't update the boot loader
    #[arg(long, conflicts_with_all = ["boot", "dry_activate"])]
    test: bool,
    /// Revoke all previously succeeded deploys when deploying multiple profiles
    #[arg(long)]
    rollback_succeeded: Option<bool>,
    /// Keep deploying the other nodes when a node fails to build, push or
    /// activate. Failed nodes are listed at the end and the exit code is
    /// non-zero. Nothing is rolled back because another node failed.
    #[arg(long)]
    keep_going: bool,
    /// Which sudo command to use. Must accept at least two arguments: user name to execute commands as and the rest is the command to execute
    #[arg(long)]
    sudo: Option<String>,
    /// Prompt for sudo password during activation.
    #[arg(long)]
    interactive_sudo: Option<bool>,
}

/// Returns if the available Nix installation supports flakes
async fn test_flake_support() -> Result<bool, std::io::Error> {
    debug!("Checking for flake support");

    Ok(Command::new("nix")
        .arg("eval")
        .arg("--expr")
        .arg("builtins.getFlake")
        // This will error on some machines "intentionally", and we don't really need that printing
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?
        .success())
}

#[derive(Error, Debug)]
pub enum NixCheckError {}

impl command::HasCommandError for NixCheckError {
    fn title() -> String {
        "Nix checking".to_string()
    }
}

#[derive(Error, Debug)]
pub enum CheckDeploymentError {
    #[error("{0}")]
    NixCheck(#[from] command::CommandError<NixCheckError>),
}

async fn check_deployment(
    supports_flakes: bool,
    repo: &str,
    extra_build_args: &[String],
) -> Result<(), CheckDeploymentError> {
    info!("Running checks for flake in {}", repo);

    let mut check_command = match supports_flakes {
        true => Command::new("nix"),
        false => Command::new("nix-build"),
    };

    if supports_flakes {
        check_command.arg("flake").arg("check").arg(repo);
    } else {
        check_command.arg("-E")
                .arg("--no-out-link")
                .arg(format!("let r = import {}/.; x = (if builtins.isFunction r then (r {{}}) else r); in if x ? checks then x.checks.${{builtins.currentSystem}} else {{}}", repo));
    }

    check_command.args(extra_build_args);

    command::Command::new(check_command)
        .status()
        .await
        .map_err(CheckDeploymentError::NixCheck)?;

    Ok(())
}

#[derive(Error, Debug)]
pub enum NixEvalError {}

impl command::HasCommandError for NixEvalError {
    fn title() -> String {
        "Nix eval".to_string()
    }
}

#[derive(Error, Debug)]
pub enum GetDeploymentDataError {
    #[error("{0}")]
    NixEval(#[from] command::CommandError<NixEvalError>),
    #[error("Error converting evaluation output to utf8: {0}")]
    DecodeUtf8(#[from] std::string::FromUtf8Error),
    #[error("Error decoding the JSON from evaluation: {0}")]
    DecodeJson(#[from] serde_json::error::Error),
    #[error("Impossible happened: profile is set but node is not")]
    ProfileNoNode,
}

/// Quotes `s` as a Nix string literal
fn nix_string(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$");
    format!("\"{}\"", escaped)
}

#[test]
fn test_nix_string() {
    assert_eq!(nix_string("web"), r#""web""#);
    assert_eq!(nix_string(r#"a"b\c${d}"#), r#""a\"b\\c\${d}""#);
}

/// Evaluation selection with builder-only profiles reduced to connection data.
fn builder_selection(flake: &DeployFlake<'_>, groups: Option<&[String]>, group: &str) -> String {
    let optional = |value: Option<&str>| value.map(nix_string).unwrap_or_else(|| "null".into());
    let groups = groups
        .map(|groups| {
            format!(
                "[ {} ]",
                groups
                    .iter()
                    .map(|g| nix_string(g))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        })
        .unwrap_or_else(|| "null".into());
    format!(
        "deploy: ({}) (({}) {{ filterGroups = ({}); groups = {}; builderGroup = {}; node = {}; profile = {}; }} deploy)",
        include_str!("../nix/transform-deploy.nix"),
        include_str!("../nix/select-builders.nix"),
        include_str!("../nix/filter-groups.nix"),
        groups, nix_string(group), optional(flake.node.as_deref()), optional(flake.profile.as_deref())
    )
}

/// Evaluates the Nix in the given `repo` and return the processed Data from it
async fn get_deployment_data(
    supports_flakes: bool,
    flakes: &[deploy::DeployFlake<'_>],
    extra_build_args: &[String],
    groups: Option<&[String]>,
    builder_group: Option<&str>,
) -> Result<Vec<deploy::data::Data>, GetDeploymentDataError> {
    // With --groups, nodes that can't match are dropped before evaluation;
    // see `nix/filter-groups.nix`. The binary still filters each profile.
    let patch_deploy = match groups.filter(|_| builder_group.is_none()) {
        Some(groups) => format!(
            "deploy: ({}) (({}) [ {} ] deploy)",
            include_str!("../nix/transform-deploy.nix"),
            include_str!("../nix/filter-groups.nix"),
            groups
                .iter()
                .map(|g| nix_string(g))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        None => include_str!("../nix/transform-deploy.nix").to_string(),
    };
    let patch_deploy = &patch_deploy;

    futures_util::stream::iter(flakes).then(|flake| async move {

    info!("Evaluating flake in {}", flake.repo);

    let mut eval_command = if supports_flakes {
        Command::new("nix")
    } else {
        Command::new("nix-instantiate")
    };

    // `patch_deploy` auto-extracts `drvPath` for profiles whose `path` is a
    // derivation, so the binary can resolve content-addressed and
    // floating-output derivations whose eval-time `outPath` is a placeholder.
    // The Nix file is a self-contained function from `deploy` to `deploy`; see
    // `nix/transform-deploy.nix`.

    if supports_flakes {
        eval_command
            .arg("eval")
            .arg("--json")
            .arg(format!("{}#deploy", flake.repo))
            // We use --apply instead of --expr so that we don't have to deal with builtins.getFlake
            .arg("--apply");
        if let Some(builder_group) = builder_group {
            eval_command.arg(builder_selection(flake, groups, builder_group))
        } else {
        match (&flake.node, &flake.profile) {
            (Some(node), Some(profile)) => {
                // Ignore all nodes and all profiles but the one we're evaluating
                eval_command.arg(format!(
                    r#"
                      deploy:
                      let patchDeploy = ({2}); in
                      patchDeploy (deploy // {{
                        nodes = {{
                          "{0}" = deploy.nodes."{0}" // {{
                            profiles = {{
                              inherit (deploy.nodes."{0}".profiles) "{1}";
                            }};
                          }};
                        }};
                      }})
                     "#,
                    node, profile, patch_deploy
                ))
            }
            (Some(node), None) => {
                // Ignore all nodes but the one we're evaluating
                eval_command.arg(format!(
                    r#"
                      deploy:
                      let patchDeploy = ({1}); in
                      patchDeploy (deploy // {{
                        nodes = {{
                          inherit (deploy.nodes) "{0}";
                        }};
                      }})
                    "#,
                    node, patch_deploy
                ))
            }
            (None, None) => {
                // We need to evaluate all profiles of all nodes anyway, so just do it strictly
                eval_command.arg(format!("deploy: ({}) deploy", patch_deploy))
            }
            (None, Some(_)) => return Err(GetDeploymentDataError::ProfileNoNode),
        }
        }
    } else {
        eval_command
            .arg("--strict")
            .arg("--read-write-mode")
            .arg("--json")
            .arg("--eval")
            .arg("-E")
            .arg(format!(
                "({1}) (let r = import {0}/.; in if builtins.isFunction r then (r {{}}).deploy else r.deploy)",
                flake.repo, builder_group.map(|group| builder_selection(flake, groups, group)).as_deref().unwrap_or(patch_deploy)
            ))
    };

    eval_command.args(extra_build_args).stdout(Stdio::piped());

    let build_child = eval_command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|err| GetDeploymentDataError::NixEval(command::CommandError::RunError(err)))?;

    let build_output = build_child
        .wait_with_output()
        .await
        .map_err(|err| GetDeploymentDataError::NixEval(command::CommandError::RunError(err)))?;

    match build_output.status.code() {
        Some(0) => (),
        _exit_code => {
            return Err(GetDeploymentDataError::NixEval(
                command::CommandError::Exit(build_output, format!("{:?}", eval_command)),
            ))
        }
    }

    let data_json = String::from_utf8(build_output.stdout)?;

    Ok(serde_json::from_str(&data_json)?)
}).try_collect().await
}

#[derive(Serialize)]
struct PromptPart<'a> {
    user: &'a str,
    ssh_user: &'a str,
    path: &'a str,
    hostname: &'a str,
    ssh_opts: &'a [String],
}

fn output_summary(message: impl std::fmt::Display) {
    eprintln!("🚀 ℹ️ [deploy] [INFO] {}", message);
}

fn host_names(
    parts: &[(
        &deploy::DeployFlake<'_>,
        deploy::DeployData,
        deploy::DeployDefs,
    )],
) -> Vec<String> {
    let mut hosts: Vec<String> = parts
        .iter()
        .map(|(_, data, _)| data.node_name.clone())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

fn concise_reason(reason: &str) -> &str {
    reason.lines().next().unwrap_or(reason).trim()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HostOutcome {
    Activated,
    DryRunComplete,
    ReadyForNextBoot,
    Failed(String),
    Skipped(String),
}

fn format_host_outcome(host: &str, outcome: &HostOutcome) -> String {
    match outcome {
        HostOutcome::Activated => format!("{} activated", host),
        HostOutcome::DryRunComplete => format!("{} dry-run complete", host),
        HostOutcome::ReadyForNextBoot => format!("{} ready for next boot", host),
        HostOutcome::Failed(reason) => {
            format!("{} failed: {}", host, concise_reason(reason))
        }
        HostOutcome::Skipped(reason) => {
            format!("{} skipped: {}", host, concise_reason(reason))
        }
    }
}

struct DeploymentOutput {
    hosts: Vec<String>,
    outcomes: HashMap<String, HostOutcome>,
    failed_hosts: Vec<String>,
    reported_hosts: std::collections::HashSet<String>,
    abort_reason: Option<String>,
    defer_success: bool,
    finalized: bool,
}

impl DeploymentOutput {
    fn new(hosts: Vec<String>, defer_success: bool) -> Self {
        Self {
            hosts,
            outcomes: HashMap::new(),
            failed_hosts: Vec::new(),
            reported_hosts: std::collections::HashSet::new(),
            abort_reason: None,
            defer_success,
            finalized: false,
        }
    }

    fn completed(&mut self, host: &str, dry_activate: bool, boot: bool) {
        let outcome = if dry_activate {
            HostOutcome::DryRunComplete
        } else if boot {
            HostOutcome::ReadyForNextBoot
        } else {
            HostOutcome::Activated
        };
        self.outcomes.entry(host.to_string()).or_insert(outcome);
        self.report_host(host);
    }

    fn failed(&mut self, host: &str, reason: String) {
        if !self.failed_hosts.iter().any(|failed| failed == host) {
            self.failed_hosts.push(host.to_string());
        }
        self.outcomes
            .insert(host.to_string(), HostOutcome::Failed(reason));
        self.abort_reason = Some(format!("deployment stopped after {} failed", host));
        self.report_host(host);
    }

    fn skipped(&mut self, host: &str, reason: String) {
        self.outcomes
            .insert(host.to_string(), HostOutcome::Skipped(reason));
        self.report_host(host);
    }

    fn skipped_failure(&mut self, host: &str, reason: String) {
        if !self.failed_hosts.iter().any(|failed| failed == host) {
            self.failed_hosts.push(host.to_string());
        }
        self.outcomes
            .insert(host.to_string(), HostOutcome::Skipped(reason));
        self.report_host(host);
    }

    fn report_host(&mut self, host: &str) {
        if self.reported_hosts.contains(host) {
            return;
        }
        let Some(outcome) = self.outcomes.get(host) else {
            return;
        };
        let is_success = matches!(
            outcome,
            HostOutcome::Activated | HostOutcome::DryRunComplete | HostOutcome::ReadyForNextBoot
        );
        if self.defer_success && is_success {
            return;
        }
        self.reported_hosts.insert(host.to_string());
        output_summary(format_host_outcome(host, outcome));
    }

    fn render_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.hosts.len() + 1);
        let mut activated = 0;
        let mut dry_run = 0;
        let mut ready_for_boot = 0;
        let mut skipped_hosts = Vec::new();
        for host in &self.hosts {
            let outcome = self.outcomes.get(host);
            match outcome {
                Some(HostOutcome::Activated) => activated += 1,
                Some(HostOutcome::DryRunComplete) => dry_run += 1,
                Some(HostOutcome::ReadyForNextBoot) => ready_for_boot += 1,
                Some(HostOutcome::Failed(_)) => {}
                Some(HostOutcome::Skipped(_)) => {
                    if !self.failed_hosts.iter().any(|failed| failed == host) {
                        skipped_hosts.push(host.clone());
                    }
                }
                None => skipped_hosts.push(host.clone()),
            }
            let fallback = HostOutcome::Skipped(
                self.abort_reason
                    .as_deref()
                    .unwrap_or("deployment stopped before this host completed")
                    .to_string(),
            );
            lines.push(format_host_outcome(host, outcome.unwrap_or(&fallback)));
        }
        let mut summary_parts = Vec::new();
        if activated > 0 {
            summary_parts.push(format!("{} activated", activated));
        }
        if dry_run > 0 {
            summary_parts.push(format!("{} dry-run complete", dry_run));
        }
        if ready_for_boot > 0 {
            summary_parts.push(format!("{} ready for next boot", ready_for_boot));
        }
        if !self.failed_hosts.is_empty() {
            summary_parts.push(format!(
                "{} failed ({})",
                self.failed_hosts.len(),
                self.failed_hosts.join(", ")
            ));
        }
        if !skipped_hosts.is_empty() {
            summary_parts.push(format!(
                "{} skipped ({})",
                skipped_hosts.len(),
                skipped_hosts.join(", ")
            ));
        }
        let summary = format!("Deployment finished: {}", summary_parts.join(", "));
        lines.push(summary);
        lines
    }

    fn finish(&mut self) {
        if self.finalized {
            return;
        }
        let lines = self.render_lines();
        for (host, line) in self.hosts.iter().zip(lines.iter()) {
            if self.reported_hosts.insert(host.clone()) {
                output_summary(line);
            }
        }
        if let Some(summary) = lines.last() {
            output_summary(summary);
        }
        self.finalized = true;
    }
}

impl Drop for DeploymentOutput {
    fn drop(&mut self) {
        self.finish();
    }
}

fn host_count_label(count: usize) -> &'static str {
    if count == 1 {
        "host"
    } else {
        "hosts"
    }
}

fn profile_summary(
    parts: &[(
        &deploy::DeployFlake<'_>,
        deploy::DeployData,
        deploy::DeployDefs,
    )],
) -> String {
    let profiles: std::collections::HashSet<&str> = parts
        .iter()
        .map(|(_, data, _)| data.profile_name.as_str())
        .collect();
    if profiles.len() == 1 {
        parts[0].1.profile_name.clone()
    } else {
        "deployment".to_string()
    }
}

fn print_deployment(
    parts: &[(
        &deploy::DeployFlake<'_>,
        deploy::DeployData,
        deploy::DeployDefs,
    )],
) -> Result<(), toml::ser::Error> {
    let mut part_map: HashMap<String, HashMap<String, PromptPart>> = HashMap::new();

    for (_, data, defs) in parts {
        let settings = &data.profile.profile_settings;
        // Pre-build, a floating-output profile's `path` is just an opaque
        // placeholder. Show the `.drv` instead so the preview is meaningful.
        let displayed_path: &str = if settings.path.starts_with("/nix/store/") {
            &settings.path
        } else {
            settings.drv_path.as_deref().unwrap_or(&settings.path)
        };
        part_map
            .entry(data.node_name.to_string())
            .or_default()
            .insert(
                data.profile_name.to_string(),
                PromptPart {
                    user: &defs.profile_user,
                    ssh_user: &defs.ssh_user,
                    path: displayed_path,
                    hostname: &data.node.node_settings.hostname,
                    ssh_opts: &data.merged_settings.ssh_opts,
                },
            );
    }

    let toml = toml::to_string(&part_map)?;

    output_summary(format!(
        "The following profiles are going to be deployed:\n{}",
        toml
    ));

    Ok(())
}
#[derive(Error, Debug)]
pub enum PromptDeploymentError {
    #[error("Failed to make printable TOML of deployment: {0}")]
    TomlFormat(#[from] toml::ser::Error),
    #[error("Failed to flush stdout prior to query: {0}")]
    StdoutFlush(std::io::Error),
    #[error("Failed to read line from stdin: {0}")]
    StdinRead(std::io::Error),
    #[error("User cancelled deployment")]
    Cancelled,
}

fn prompt_deployment(
    parts: &[(
        &deploy::DeployFlake<'_>,
        deploy::DeployData,
        deploy::DeployDefs,
    )],
) -> Result<(), PromptDeploymentError> {
    print_deployment(parts)?;

    output_summary("Are you sure you want to deploy these profiles?");
    print!("> ");

    stdout()
        .flush()
        .map_err(PromptDeploymentError::StdoutFlush)?;

    let mut s = String::new();
    stdin()
        .read_line(&mut s)
        .map_err(PromptDeploymentError::StdinRead)?;

    if !yn::yes(&s) {
        if yn::is_somewhat_yes(&s) {
            output_summary(concat!(
                "Sounds like you might want to continue, to be more clear please just ",
                "say \"yes\". Do you want to deploy these profiles?"
            ));
            print!("> ");

            stdout()
                .flush()
                .map_err(PromptDeploymentError::StdoutFlush)?;

            let mut s = String::new();
            stdin()
                .read_line(&mut s)
                .map_err(PromptDeploymentError::StdinRead)?;

            if !yn::yes(&s) {
                return Err(PromptDeploymentError::Cancelled);
            }
        } else {
            if !yn::no(&s) {
                output_summary(concat!(
                    "That was unclear, but sounded like a no to me. Please say ",
                    "yes or no to be more clear."
                ));
            }

            return Err(PromptDeploymentError::Cancelled);
        }
    }

    Ok(())
}

#[derive(Error, Debug)]
pub enum RunDeployError {
    #[error("Failed to deploy profile {0} to node {1}: {2}")]
    DeployProfile(String, String, deploy::deploy::DeployProfileError),
    #[error("Failed to build profile {0} on node {1}: {2}")]
    BuildProfile(String, String, deploy::push::PushProfileError),
    #[error("Failed to push profile {0} to node {1}: {2}")]
    PushProfile(String, String, deploy::push::PushProfileError),
    #[error("No profile named `{0}` was found")]
    ProfileNotFound(String),
    #[error("No node named `{0}` was found")]
    NodeNotFound(String),
    #[error("Profile was provided without a node name")]
    ProfileWithoutNode,
    #[error("Error processing deployment definitions: {0}")]
    DeployDataDefs(#[from] deploy::DeployDataDefsError),
    #[error("{0}")]
    BuildPlan(#[from] deploy::build_plan::BuildPlanError),
    #[error("Node {0} did not answer over SSH")]
    Unreachable(String),
    #[error("Failed to make printable TOML of deployment: {0}")]
    TomlFormat(#[from] toml::ser::Error),
    #[error("{0}")]
    PromptDeployment(#[from] PromptDeploymentError),
    #[error("Failed to revoke profile {0} for node {1}: {2}")]
    RevokeProfile(String, String, deploy::deploy::RevokeProfileError),
    #[error("Deployment to node {0} failed, rolled back to previous generation")]
    Rollback(String),
    #[error("{} of {} nodes failed: {}", .0.len(), .1, .0.join(", "))]
    NodesFailed(Vec<String>, usize),
}

impl RunDeployError {
    /// The node a build, push or activation error belongs to.
    fn node_name(&self) -> Option<&str> {
        match self {
            RunDeployError::DeployProfile(_, node, _)
            | RunDeployError::BuildProfile(_, node, _)
            | RunDeployError::PushProfile(_, node, _) => Some(node),
            RunDeployError::Unreachable(node) => Some(node),
            _ => None,
        }
    }
}

type ToDeploy<'a> = Vec<(
    &'a deploy::DeployFlake<'a>,
    deploy::data::Data,
    (&'a str, &'a deploy::data::Node),
    (&'a str, &'a deploy::data::Profile),
)>;

// (node_name, profile_name, closure) for a profile that finished building.
type BuiltProfile = (String, String, String);
// Per-host build results from the async remote-build pipeline: one Vec of
// BuiltProfile per host, with failures attributed to individual nodes.
type RemoteBuildResults = Vec<Vec<Result<BuiltProfile, RunDeployError>>>;
// Per-profile build+push results from the async local-build pipeline.
type LocalBuildResults = Vec<Result<BuiltProfile, RunDeployError>>;

fn profile_build_results(
    profiles: impl IntoIterator<Item = (String, String)>,
    builds: Vec<Result<String, deploy::push::PushProfileError>>,
) -> Vec<Result<BuiltProfile, RunDeployError>> {
    profiles
        .into_iter()
        .zip(builds)
        .map(|((node, profile), result)| {
            result
                .map(|closure| (node.clone(), profile.clone(), closure))
                .map_err(|error| RunDeployError::BuildProfile(profile, node, error))
        })
        .collect()
}

fn should_use_progress(
    verbose: bool,
    no_progress: bool,
    remote_build_hosts: usize,
    stderr_is_terminal: bool,
) -> bool {
    verbose && !no_progress && remote_build_hosts > 1 && stderr_is_terminal
}

fn separator(_state: &ProgressState, w: &mut dyn std::fmt::Write) {
    let _ = write!(w, "│");
}

fn profile_matches_groups(
    settings: &deploy::data::GenericSettings,
    groups: Option<&[String]>,
) -> bool {
    groups.is_none_or(|groups| settings.groups.iter().any(|g| groups.contains(g)))
}

#[allow(clippy::too_many_arguments)]
async fn run_deploy(
    deploy_flakes: Vec<deploy::DeployFlake<'_>>,
    data: Vec<deploy::data::Data>,
    supports_flakes: bool,
    check_sigs: bool,
    interactive: bool,
    cmd_overrides: &deploy::CmdOverrides,
    keep_result: bool,
    result_path: Option<&str>,
    extra_build_args: &[String],
    debug_logs: bool,
    dry_activate: bool,
    boot: bool,
    test: bool,
    log_dir: &Option<String>,
    rollback_succeeded: bool,
    keep_going: bool,
    no_progress: bool,
    demarcate_output: bool,
    verbose: bool,
    copy_timeout: Option<u64>,
    mp: MultiProgress,
) -> Result<(), RunDeployError> {
    let to_deploy: ToDeploy = deploy_flakes
        .iter()
        .zip(&data)
        .map(|(deploy_flake, data)| {
            let to_deploys: ToDeploy = match (&deploy_flake.node, &deploy_flake.profile) {
                (Some(node_name), Some(profile_name)) => {
                    let node = match data.nodes.get(node_name) {
                        Some(x) => x,
                        None => return Err(RunDeployError::NodeNotFound(node_name.clone())),
                    };
                    let profile = match node.node_settings.profiles.get(profile_name) {
                        Some(x) => x,
                        None => return Err(RunDeployError::ProfileNotFound(profile_name.clone())),
                    };

                    vec![(
                        deploy_flake,
                        data.clone(),
                        (node_name.as_str(), node),
                        (profile_name.as_str(), profile),
                    )]
                }
                (Some(node_name), None) => {
                    let node = match data.nodes.get(node_name) {
                        Some(x) => x,
                        None => return Err(RunDeployError::NodeNotFound(node_name.clone())),
                    };

                    let mut profiles_list: Vec<(&str, &deploy::data::Profile)> = Vec::new();

                    for profile_name in [
                        node.node_settings.profiles_order.iter().collect(),
                        node.node_settings.profiles.keys().collect::<Vec<&String>>(),
                    ]
                    .concat()
                    {
                        let profile = match node.node_settings.profiles.get(profile_name) {
                            Some(x) => x,
                            None => {
                                return Err(RunDeployError::ProfileNotFound(profile_name.clone()));
                            }
                        };

                        if !profiles_list.iter().any(|(n, _)| n == profile_name) {
                            profiles_list.push((profile_name, profile));
                        }
                    }

                    profiles_list
                        .into_iter()
                        .map(|x| (deploy_flake, data.clone(), (node_name.as_str(), node), x))
                        .collect()
                }
                (None, None) => {
                    let mut l = Vec::new();

                    for (node_name, node) in &data.nodes {
                        let mut profiles_list: Vec<(&str, &deploy::data::Profile)> = Vec::new();

                        for profile_name in [
                            node.node_settings.profiles_order.iter().collect(),
                            node.node_settings.profiles.keys().collect::<Vec<&String>>(),
                        ]
                        .concat()
                        {
                            let profile = match node.node_settings.profiles.get(profile_name) {
                                Some(x) => x,
                                None => {
                                    return Err(RunDeployError::ProfileNotFound(
                                        profile_name.clone(),
                                    ));
                                }
                            };

                            if !profiles_list.iter().any(|(n, _)| n == profile_name) {
                                profiles_list.push((profile_name, profile));
                            }
                        }

                        let ll: ToDeploy = profiles_list
                            .into_iter()
                            .map(|x| (deploy_flake, data.clone(), (node_name.as_str(), node), x))
                            .collect();

                        l.extend(ll);
                    }

                    l
                }
                (None, Some(_)) => return Err(RunDeployError::ProfileWithoutNode),
            };
            Ok(to_deploys)
        })
        .collect::<Result<Vec<ToDeploy>, RunDeployError>>()?
        .into_iter()
        .flatten()
        .collect();

    let builders = cmd_overrides
        .builder_group
        .as_deref()
        .map(|group| deploy::build_plan::builder_candidates(&data, cmd_overrides, group));

    let mut parts: Vec<(
        &deploy::DeployFlake<'_>,
        deploy::DeployData,
        deploy::DeployDefs,
    )> = Vec::new();

    for (deploy_flake, data, (node_name, node), (profile_name, profile)) in to_deploy {
        let deploy_data = deploy::make_deploy_data(
            &data.generic_settings,
            node,
            node_name.to_string(),
            profile,
            profile_name.to_string(),
            cmd_overrides,
            debug_logs,
            log_dir.clone(),
        );

        if !profile_matches_groups(
            &deploy_data.merged_settings,
            cmd_overrides.groups.as_deref(),
        ) {
            continue;
        }

        let mut deploy_defs = deploy_data.defs()?;

        if deploy_data
            .merged_settings
            .interactive_sudo
            .unwrap_or(false)
        {
            warn!(
                "Interactive sudo is enabled! Using a sudo password is less secure than correctly configured SSH keys.\nPlease use keys in production environments."
            );

            if deploy_data.merged_settings.sudo.is_some() {
                warn!(
                    "Custom sudo commands should be configured to accept password input from stdin when using the 'interactive sudo' option. Deployment may fail if the custom command ignores stdin."
                );
            } else {
                // this configures sudo to hide the password prompt and accept input from stdin
                // at the time of writing, deploy_defs.sudo defaults to 'sudo -u root' when using user=root and sshUser as non-root
                let original = deploy_defs.sudo.unwrap_or("sudo".to_string());
                deploy_defs.sudo = Some(format!("{} -S -p \"\"", original));
            }

            info!(
                "You will now be prompted for the sudo password for {}.",
                node.node_settings.hostname
            );
            let sudo_password = rpassword::prompt_password(format!(
                "(sudo for {}) Password: ",
                node.node_settings.hostname
            ))
            .unwrap_or("".to_string());

            deploy_defs.sudo_password = Some(sudo_password);
        }

        parts.push((deploy_flake, deploy_data, deploy_defs));
    }

    if parts.is_empty() {
        output_summary("No profiles matched selection.");
        return Ok(());
    }

    if interactive {
        prompt_deployment(&parts[..])?;
    } else if verbose || debug_logs {
        print_deployment(&parts[..])?;
    }
    let defer_success =
        !keep_going && rollback_succeeded && cmd_overrides.auto_rollback.unwrap_or(true);
    let mut output = DeploymentOutput::new(host_names(&parts), defer_success);
    if !verbose {
        output_summary(format!(
            "Deploying {} to {} {}",
            profile_summary(&parts),
            output.hosts.len(),
            host_count_label(output.hosts.len())
        ));
    }

    let mut push_data: Vec<deploy::push::PushProfileData> = parts
        .iter()
        .map(
            |(deploy_flake, deploy_data, deploy_defs)| deploy::push::PushProfileData {
                supports_flakes,
                check_sigs,
                repo: deploy_flake.repo.to_string(),
                deploy_data: deploy_data.clone(),
                deploy_defs: deploy_defs.clone(),
                keep_result,
                result_path: result_path.map(str::to_string),
                extra_build_args: extra_build_args.to_vec(),
                verbose: verbose || debug_logs,
                build_host: None,
                copy_timeout: copy_timeout.map(std::time::Duration::from_secs),
            },
        )
        .collect();

    // Nodes that didn't answer, failed before anything is built for them
    let mut unreachable: Vec<String> = Vec::new();
    if cmd_overrides.build_per_system {
        unreachable =
            deploy::build_plan::assign_build_hosts(&mut push_data, builders.as_deref()).await?;
        for node in &unreachable {
            let error = RunDeployError::Unreachable(node.clone());
            output.skipped_failure(node, error.to_string());
        }
        if !unreachable.is_empty() && !keep_going {
            return Err(RunDeployError::Unreachable(unreachable[0].clone()));
        }
        push_data.retain(|data| !unreachable.contains(&data.deploy_data.node_name));
    }

    let (remote_builds, local_builds): (Vec<_>, Vec<_>) = push_data.into_iter().partition(|data| {
        data.build_host.is_some()
            || data
                .deploy_data
                .merged_settings
                .remote_build
                .unwrap_or_default()
    });

    // One batch per builder. Nix schedules shared dependencies and preserves
    // dependency ordering between a node's profiles.
    let remote_build_map: HashMap<deploy::push::BuildHost, Vec<_>> = remote_builds
        .into_iter()
        .fold(HashMap::new(), |mut accum, elem| {
            let key = elem
                .build_host
                .clone()
                .unwrap_or_else(|| deploy::push::BuildHost::of_node(&elem));
            accum.entry(key).or_default().push(elem);
            accum
        });

    // Show multi-host progress only in detailed mode on a terminal. Quiet mode
    // leaves Nix copy output native so its transfer progress remains visible.
    let use_progress = should_use_progress(
        verbose,
        no_progress,
        remote_build_map.len(),
        std::io::stderr().is_terminal(),
    );

    // show progress information
    let remote_mp = mp.clone();
    let spinner_style = ProgressStyle::with_template("{spinner:.blue} {prefix} {sep:.blue} {msg}")
        .expect("invalid template")
        .with_key("sep", separator)
        .tick_strings(&["⢎ ", "⠎⠁", "⠊⠑", "⠈⠱", " ⡱", "⢀⡰", "⢄⡠", "⢆⡀"]);
    let finish_style = || {
        ProgressStyle::with_template("✅ {prefix} {sep:.blue} {msg}")
            .expect("invalid template")
            .with_key("sep", separator)
    };
    let finish_style_error = || {
        ProgressStyle::with_template("❌ {prefix} {sep:.blue} {msg}")
            .expect("invalid template")
            .with_key("sep", separator)
    };
    let new_spinner = || ProgressBar::new_spinner().with_style(spinner_style.clone());

    // Build (and, for local profiles, push) phase. Each profile's build yields
    // its realised /nix/store/... path, which every subsequent step needs:
    // push, activate, confirm, and revoke. The async pipeline below reorders
    // and regroups profiles by host, so closures are keyed by (node, profile)
    // instead of threaded through a parallel Vec.
    let (remote_results, local_results): (RemoteBuildResults, LocalBuildResults) = join!(
        // remote builds can be run asynchronously
        async move {
            let mut set = JoinSet::new();

            #[allow(clippy::iter_kv_map)]
            for (_, profiles) in remote_build_map {
                // spawn one future for each host
                let pb = if use_progress {
                    let pb = remote_mp.add(new_spinner());
                    pb.enable_steady_tick(Duration::from_millis(80));
                    Some(pb)
                } else {
                    None
                };

                set.spawn(async move {
                    let mut results = Vec::new();
                    let mut pushes = JoinSet::new();
                    let mut profiles = profiles;
                    if let Some(pb) = &pb {
                        let host = profiles[0]
                            .build_host
                            .clone()
                            .unwrap_or_else(|| deploy::push::BuildHost::of_node(&profiles[0]));
                        pb.set_prefix(format!(
                            "Building {} profiles on host '{}'",
                            profiles.len(),
                            host.hostname
                        ));
                        pb.set_message("...");
                        for profile in &mut profiles {
                            profile.deploy_data.progressbar = Some(pb.clone());
                        }
                    }
                    let builds = profile_build_results(
                        profiles.iter().map(|p| {
                            (
                                p.deploy_data.node_name.clone(),
                                p.deploy_data.profile_name.clone(),
                            )
                        }),
                        deploy::push::build_profiles(&profiles).await,
                    );
                    for (profile, build) in profiles.into_iter().zip(builds) {
                        let nodename = profile.deploy_data.node_name.clone();
                        let profilename = profile.deploy_data.profile_name.clone();
                        match build {
                            // Successful profiles are pushed even if another build failed.
                            Ok((_, _, closure)) => {
                                pushes.spawn(async move {
                                    deploy::push::push_profile(&profile, &closure)
                                        .await
                                        .map(|()| (nodename.clone(), profilename.clone(), closure))
                                        .map_err(|e| {
                                            RunDeployError::PushProfile(profilename, nodename, e)
                                        })
                                });
                            }
                            Err(e) => results.push(Err(e)),
                        }
                    }
                    results.extend(pushes.join_all().await);

                    if let Some(pb) = &pb {
                        match results.iter().find_map(|r| r.as_ref().err()) {
                            None => {
                                pb.set_style(finish_style());
                                pb.finish_with_message("Done!");
                            }
                            Some(e) => {
                                pb.set_style(finish_style_error());
                                pb.finish_with_message(format!("Error: {}", e));
                            }
                        }
                    }

                    results
                });
            }

            set.join_all().await
        },
        // run local builds synchronously to prevent hardware deadlocks
        async move {
            let mut set = JoinSet::new();

            // Keep local work in one sequential stream: one Nix invocation,
            // not competing per-profile invocations.
            let mut local_builds = local_builds;
            let pb = if use_progress && !local_builds.is_empty() {
                let pb = mp.add(new_spinner());
                pb.enable_steady_tick(Duration::from_millis(80));
                pb.set_prefix(format!("Building {} profiles locally", local_builds.len()));
                pb.set_message("...");
                for data in &mut local_builds {
                    data.deploy_data.progressbar = Some(pb.clone());
                }
                Some(pb)
            } else {
                None
            };
            let builds = if local_builds.is_empty() {
                Vec::new()
            } else {
                deploy::push::build_profiles(&local_builds).await
            };
            let builds = profile_build_results(
                local_builds.iter().map(|p| {
                    (
                        p.deploy_data.node_name.clone(),
                        p.deploy_data.profile_name.clone(),
                    )
                }),
                builds,
            );
            let mut results = Vec::new();
            if let Some(pb) = &pb {
                pb.set_prefix("Pushing local profiles");
            }
            for (data, build_result) in local_builds.into_iter().zip(builds) {
                let node_name = data.deploy_data.node_name.to_string();
                let profile_name = data.deploy_data.profile_name.to_string();
                match build_result {
                    Ok((_, _, closure)) => {
                        set.spawn(async move {
                            let res =
                                deploy::push::push_profile(&data, &closure)
                                    .await
                                    .map_err(|e| {
                                        RunDeployError::PushProfile(
                                            profile_name.clone(),
                                            node_name.clone(),
                                            e,
                                        )
                                    });
                            res.map(|()| (node_name, profile_name, closure))
                        });
                    }
                    Err(e) => results.push(Err(e)),
                }
            }
            results.extend(set.join_all().await);
            if let Some(pb) = &pb {
                match results.iter().find_map(|r| r.as_ref().err()) {
                    None => {
                        pb.set_style(finish_style());
                        pb.finish_with_message("Done!");
                    }
                    Some(e) => {
                        pb.set_style(finish_style_error());
                        pb.finish_with_message(format!("Error: {}", e));
                    }
                }
            }
            results
        }
    );

    // Collect the realised closure for every profile that made it through.
    // A failed build or push aborts here, unless --keep-going is set, in which
    // case the node is reported and left out of activation.
    let mut closures: HashMap<(String, String), String> = HashMap::new();
    // Failed nodes, in the order they failed
    let mut failed_nodes: Vec<String> = Vec::new();
    for node in unreachable {
        let error = RunDeployError::Unreachable(node.clone());
        error!("{}", error);
        if !failed_nodes.iter().any(|failed| failed == &node) {
            failed_nodes.push(node);
        }
    }
    let mut record_failure = |e: RunDeployError| -> Result<(), RunDeployError> {
        match e.node_name() {
            Some(node) => {
                error!("{}", e);
                output.failed(node, e.to_string());
                if keep_going {
                    if !failed_nodes.iter().any(|failed| failed == node) {
                        failed_nodes.push(node.to_string());
                    }
                    Ok(())
                } else {
                    Err(e)
                }
            }
            _ => Err(e),
        }
    };
    for result in remote_results.into_iter().flatten() {
        match result {
            Ok((node_name, profile_name, closure)) => {
                closures.insert((node_name, profile_name), closure);
            }
            Err(e) => record_failure(e)?,
        }
    }
    for result in local_results {
        match result {
            Ok((node_name, profile_name, closure)) => {
                closures.insert((node_name, profile_name), closure);
            }
            Err(e) => record_failure(e)?,
        }
    }

    // Run all activations
    // In case of an error, rollback any previoulsy made deployment.
    // Rollbacks adhere to the global seeting to auto_rollback and secondary
    // the profile's configuration
    let mut succeeded: Vec<(&deploy::DeployData, &deploy::DeployDefs, &str)> = vec![];
    for (index, (_, deploy_data, deploy_defs)) in parts.iter().enumerate() {
        // A node whose build failed, or whose earlier profile failed to
        // activate, is skipped entirely
        if failed_nodes.contains(&deploy_data.node_name) {
            continue;
        }
        let closure = closures
            .get(&(
                deploy_data.node_name.clone(),
                deploy_data.profile_name.clone(),
            ))
            .expect("every profile should have a build closure recorded");
        if let Err(e) = deploy::deploy::deploy_profile(
            deploy_data,
            deploy_defs,
            closure,
            dry_activate,
            boot,
            test,
            demarcate_output,
            verbose,
        )
        .await
        {
            error!("{}", e);
            output.failed(&deploy_data.node_name, e.to_string());
            if keep_going {
                failed_nodes.push(deploy_data.node_name.clone());
                continue;
            }
            if dry_activate {
                info!("dry run, not rolling back");
            }
            if rollback_succeeded && cmd_overrides.auto_rollback.unwrap_or(true) {
                info!("Revoking previous deploys");
                let mut rollback_complete = HashMap::new();
                let mut retained_hosts = std::collections::HashSet::new();
                let mut rollback_error = None;
                for (index, (previous_data, previous_defs, previous_closure)) in
                    succeeded.iter().enumerate()
                {
                    if !previous_data.merged_settings.auto_rollback.unwrap_or(true) {
                        retained_hosts.insert(previous_data.node_name.clone());
                        continue;
                    }
                    rollback_complete
                        .entry(previous_data.node_name.clone())
                        .or_insert(true);
                    if let Err(error) = deploy::deploy::revoke(
                        previous_data,
                        previous_defs,
                        previous_closure,
                        demarcate_output,
                    )
                    .await
                    {
                        let error = RunDeployError::RevokeProfile(
                            previous_data.profile_name.to_string(),
                            previous_data.node_name.to_string(),
                            error,
                        );
                        rollback_complete.insert(previous_data.node_name.clone(), false);
                        output.failed(&previous_data.node_name, error.to_string());
                        for (pending_data, _, _) in succeeded.iter().skip(index + 1) {
                            if pending_data.merged_settings.auto_rollback.unwrap_or(true) {
                                rollback_complete.insert(pending_data.node_name.clone(), false);
                            } else {
                                retained_hosts.insert(pending_data.node_name.clone());
                            }
                        }
                        rollback_error = Some(error);
                        break;
                    }
                }

                for (host, rollback_succeeded) in rollback_complete {
                    if matches!(output.outcomes.get(&host), Some(HostOutcome::Failed(_))) {
                        continue;
                    }
                    if retained_hosts.contains(&host) {
                        output.failed(&host, "rollback left some profiles active".into());
                    } else if rollback_succeeded {
                        output.skipped(&host, "rolled back after another host failed".into());
                    } else {
                        output.failed(&host, "rollback did not restore all profiles".into());
                    }
                }
                if let Some(error) = rollback_error {
                    return Err(error);
                }
                return Err(RunDeployError::Rollback(deploy_data.node_name.to_string()));
            }
            return Err(RunDeployError::DeployProfile(
                deploy_data.profile_name.to_string(),
                deploy_data.node_name.to_string(),
                e,
            ));
        }
        succeeded.push((deploy_data, deploy_defs, closure.as_str()));
        let has_more_profiles = parts
            .iter()
            .skip(index + 1)
            .any(|(_, next_data, _)| next_data.node_name == deploy_data.node_name);
        if !has_more_profiles {
            output.completed(&deploy_data.node_name, dry_activate, boot);
        }
    }

    if !failed_nodes.is_empty() {
        let mut nodes: Vec<&str> = parts
            .iter()
            .map(|(_, data, _)| data.node_name.as_str())
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        return Err(RunDeployError::NodesFailed(failed_nodes, nodes.len()));
    }

    Ok(())
}

#[derive(Error, Debug)]
pub enum RunError {
    #[error("Failed to deploy profile: {0}")]
    DeployProfile(#[from] deploy::deploy::DeployProfileError),
    #[error("Failed to push profile: {0}")]
    PushProfile(#[from] deploy::push::PushProfileError),
    #[error("Failed to test for flake support: {0}")]
    FlakeTest(std::io::Error),
    #[error("Failed to check deployment: {0}")]
    CheckDeployment(#[from] CheckDeploymentError),
    #[error("Failed to evaluate deployment data: {0}")]
    GetDeploymentData(#[from] GetDeploymentDataError),
    #[error("Error parsing flake: {0}")]
    ParseFlake(#[from] deploy::ParseFlakeError),
    #[error("Error parsing arguments: {0}")]
    ParseArgs(#[from] clap::Error),
    #[error("Error initiating logger: {0}")]
    Logger(#[from] flexi_logger::FlexiLoggerError),
    #[error("{0}")]
    RunDeploy(#[from] RunDeployError),
}

pub async fn run(args: Option<&ArgMatches>) -> Result<(), RunError> {
    let opts = match args {
        Some(o) => <Opts as FromArgMatches>::from_arg_matches(o)?,
        None => Opts::parse(),
    };

    let (mp, _handle) = deploy::init_logger_with_quiet(
        opts.debug_logs,
        opts.log_dir.as_deref(),
        &deploy::LoggerType::Deploy,
        !opts.verbose && !opts.debug_logs,
    )?;

    let deploys = opts
        .clone()
        .targets
        .unwrap_or_else(|| vec![opts.clone().target.unwrap_or_else(|| ".".to_string())]);

    let deploy_flakes: Vec<DeployFlake> = if let Some(file) = &opts.file {
        deploys
            .iter()
            .map(|f| deploy::parse_file(file.as_str(), f.as_str()))
            .collect::<Result<Vec<DeployFlake>, ParseFlakeError>>()?
    } else {
        deploys
            .iter()
            .map(|f| deploy::parse_flake(f.as_str()))
            .collect::<Result<Vec<DeployFlake>, ParseFlakeError>>()?
    };

    let cmd_overrides = deploy::CmdOverrides {
        ssh_user: opts.ssh_user,
        profile_user: opts.profile_user,
        ssh_opts: opts.ssh_opts,
        groups: opts.groups,
        fast_connection: opts.fast_connection,
        auto_rollback: opts.auto_rollback,
        hostname: opts.hostname,
        magic_rollback: opts.magic_rollback,
        temp_path: opts.temp_path,
        confirm_timeout: opts.confirm_timeout,
        activation_timeout: opts.activation_timeout,
        dry_activate: opts.dry_activate,
        remote_build: opts.remote_build,
        build_per_system: opts.build_per_system,
        builder_group: opts.builder_group,
        sudo: opts.sudo,
        interactive_sudo: opts.interactive_sudo,
    };

    let supports_flakes = test_flake_support().await.map_err(RunError::FlakeTest)?;
    let do_not_want_flakes = opts.file.is_some();

    if !supports_flakes {
        warn!(
            "A Nix version without flakes support was detected, support for this is work in progress"
        );
    }

    if do_not_want_flakes {
        warn!("The --file option for deployments without flakes is experimental");
    }

    let using_flakes = supports_flakes && !do_not_want_flakes;

    if !opts.skip_checks {
        let mut set = std::collections::HashSet::new();
        deploy_flakes.iter().for_each(|item| {
            set.insert(item.repo);
        });

        for path in set {
            check_deployment(using_flakes, path, &opts.extra_build_args).await?;
        }
    }
    let result_path = opts.result_path.as_deref();
    let data = get_deployment_data(
        using_flakes,
        &deploy_flakes,
        &opts.extra_build_args,
        cmd_overrides.groups.as_deref(),
        cmd_overrides.builder_group.as_deref(),
    )
    .await?;
    run_deploy(
        deploy_flakes,
        data,
        using_flakes,
        opts.checksigs,
        opts.interactive,
        &cmd_overrides,
        opts.keep_result,
        result_path,
        &opts.extra_build_args,
        opts.debug_logs,
        opts.dry_activate,
        opts.boot,
        opts.test,
        &opts.log_dir,
        opts.rollback_succeeded.unwrap_or(true),
        opts.keep_going,
        opts.no_progress,
        !opts.no_demarcate_output,
        opts.verbose || opts.debug_logs,
        opts.copy_timeout,
        mp,
    )
    .await?;

    Ok(())
}

#[cfg(test)]
mod output_tests {
    use super::DeploymentOutput;
    use clap::Parser;

    #[test]
    fn partial_batch_failure_is_attributed_only_to_its_node() {
        let profiles = [
            ("bad".into(), "first".into()),
            ("good".into(), "system".into()),
            ("bad".into(), "later".into()),
            ("also-good".into(), "system".into()),
        ];
        let results = super::profile_build_results(
            profiles,
            vec![
                Err(crate::push::PushProfileError::BuildExit(Some(1))),
                Ok("/nix/store/shared".into()),
                Ok("/nix/store/later".into()),
                Ok("/nix/store/shared".into()),
            ],
        );
        let failed: Vec<_> = results
            .iter()
            .filter_map(|r| r.as_ref().err().and_then(|e| e.node_name()))
            .collect();
        assert_eq!(failed, ["bad"]);
        let succeeded: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
        assert_eq!(
            succeeded,
            [
                ("good".into(), "system".into(), "/nix/store/shared".into()),
                ("bad".into(), "later".into(), "/nix/store/later".into()),
                (
                    "also-good".into(),
                    "system".into(),
                    "/nix/store/shared".into()
                ),
            ]
        );
    }

    #[test]
    fn batch_failures_keep_their_own_node_and_profile() {
        let results = super::profile_build_results(
            [("a".into(), "system".into()), ("b".into(), "home".into())],
            vec![
                Err(crate::push::PushProfileError::BuildExit(Some(1))),
                Err(crate::push::PushProfileError::BuildExit(Some(1))),
            ],
        );
        for (result, (node, profile)) in results.into_iter().zip([("a", "system"), ("b", "home")]) {
            match result {
                Err(super::RunDeployError::BuildProfile(p, n, _)) => {
                    assert_eq!(n, node);
                    assert_eq!(p, profile);
                }
                _ => panic!("expected a per-profile build failure"),
            }
        }
    }

    #[test]
    fn builder_only_profiles_are_not_selected_for_deployment() {
        let profiles: Vec<(&str, crate::data::GenericSettings)> = vec![
            (
                "target",
                serde_json::from_value(serde_json::json!({"groups": "deploy"})).unwrap(),
            ),
            (
                "builder",
                serde_json::from_value(serde_json::json!({"groups": "builders"})).unwrap(),
            ),
        ];
        let groups = ["deploy".into()];
        let selected: Vec<_> = profiles
            .iter()
            .filter(|(_, settings)| super::profile_matches_groups(settings, Some(&groups)))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(selected, ["target"]);
        assert!(profiles
            .iter()
            .all(|(_, settings)| super::profile_matches_groups(settings, None)));
    }

    #[test]
    fn builder_group_requires_build_per_system() {
        assert!(super::Opts::try_parse_from(["deploy", "--builder-group", "builders"]).is_err());
        let opts = super::Opts::try_parse_from([
            "deploy",
            "--build-per-system",
            "--builder-group",
            "builders",
        ])
        .unwrap();
        assert_eq!(opts.builder_group.as_deref(), Some("builders"));
        assert!(
            super::Opts::try_parse_from(["deploy", "--build-per-system"])
                .unwrap()
                .builder_group
                .is_none()
        );
    }

    #[test]
    fn host_error_status_is_one_line() {
        let status = super::format_host_outcome(
            "bad",
            &super::HostOutcome::Failed("failure\nssh command details".into()),
        );
        assert!(!status.contains('\n'));
        assert!(status.contains("failure"));
        assert!(!status.contains("ssh command details"));
    }

    #[test]
    fn deploy_start_uses_singular_host_label() {
        assert_eq!(super::host_count_label(1), "host");
        assert_eq!(super::host_count_label(2), "hosts");
    }

    #[test]
    fn concurrent_tty_progress_is_limited_to_detailed_output() {
        assert!(!super::should_use_progress(false, false, 2, true));
        assert!(super::should_use_progress(true, false, 2, true));
    }

    #[test]
    fn failfast_build_failure_reports_failed_and_unvisited_hosts() {
        let mut output =
            DeploymentOutput::new(vec!["build-failed".into(), "not-started".into()], false);
        output.failed("build-failed", "build failed".into());
        let lines = output.render_lines();
        assert!(lines[0].contains("failed"));
        assert!(lines[1].contains("skipped"));
        assert!(lines.last().unwrap().contains("build-failed"));
        assert!(lines.last().unwrap().contains("not-started"));
    }

    #[test]
    fn failfast_activation_failure_reports_failed_and_unvisited_hosts() {
        let mut output = DeploymentOutput::new(
            vec!["activation-failed".into(), "not-started".into()],
            false,
        );
        output.failed("activation-failed", "activation failed".into());
        let lines = output.render_lines();
        assert!(lines[0].contains("activation failed"));
        assert!(lines[1].contains("skipped"));
        assert!(lines.last().unwrap().contains("activation-failed"));
        assert!(lines.last().unwrap().contains("not-started"));
    }

    #[test]
    fn normal_summary_omits_zero_outcome_categories() {
        let mut output = DeploymentOutput::new(vec!["alpha".into(), "beta".into()], false);
        output.completed("alpha", false, false);
        output.completed("beta", false, false);
        let summary = output.render_lines().last().unwrap().clone();
        assert!(summary.contains("2 activated"));
        assert!(!summary.contains("0 dry-run complete"));
        assert!(!summary.contains("0 ready for next boot"));
    }

    #[test]
    fn dry_run_and_boot_report_non_activation_outcomes() {
        let mut output = DeploymentOutput::new(vec!["dry".into(), "boot".into()], false);
        output.completed("dry", true, false);
        output.completed("boot", false, true);
        let lines = output.render_lines();
        assert!(lines[0].contains("dry-run complete"));
        assert!(lines[1].contains("next boot"));
        let summary = lines.last().unwrap();
        assert!(summary.contains("1 dry-run complete"));
        assert!(summary.contains("1 ready for next boot"));
    }

    #[test]
    fn rollback_disabled_leaves_completed_host_activated() {
        let mut output = DeploymentOutput::new(vec!["retained".into()], true);
        output.completed("retained", false, false);
        let lines = output.render_lines();
        assert!(lines[0].contains("activated"));
        assert!(lines.last().unwrap().contains("1 activated"));
        assert!(!lines.last().unwrap().contains("failed"));
    }

    #[test]
    fn rollback_possible_defers_success_until_truthful_final_state() {
        let mut output = DeploymentOutput::new(vec!["alpha".into()], true);
        output.completed("alpha", false, false);
        assert!(!output.reported_hosts.contains("alpha"));
        output.skipped("alpha", "rolled back after another host failed".into());
        let lines = output.render_lines();
        assert!(lines[0].contains("rolled back"));
        assert!(lines.last().unwrap().contains("1 skipped (alpha)"));
    }

    #[test]
    fn unreachable_hosts_are_skipped_and_included_in_failed_summary() {
        let mut output = DeploymentOutput::new(vec!["silent".into(), "ready".into()], false);
        output.skipped_failure("silent", "did not answer".into());
        output.completed("ready", false, false);
        let lines = output.render_lines();
        assert!(lines[0].contains("skipped"));
        assert!(lines[1].contains("activated"));
        let summary = lines.last().unwrap();
        assert!(summary.contains("silent"));
        assert!(summary.contains("1 activated"));
        assert!(summary.contains("1 failed"));
    }
}
