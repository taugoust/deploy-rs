// SPDX-FileCopyrightText: 2020 Serokell <https://serokell.io/>
// SPDX-FileCopyrightText: 2020 Andreas Fuchs <asf@boinkor.net>
// SPDX-FileCopyrightText: 2021 Yannik Sander <contact@ysndr.de>
//
// SPDX-License-Identifier: MPL-2.0

use log::{debug, info, trace, warn};
use std::path::Path;
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::{command, DeployDataDefsError, DeployDefs, ProfileInfo};

struct ActivateCommandData<'a> {
    sudo: &'a Option<String>,
    profile_info: &'a ProfileInfo,
    closure: &'a str,
    auto_rollback: bool,
    temp_path: &'a Path,
    confirm_timeout: u16,
    magic_rollback: bool,
    debug_logs: bool,
    log_dir: Option<&'a str>,
    dry_activate: bool,
    boot: bool,
    test: bool,
}

fn build_activate_command(data: &ActivateCommandData) -> String {
    let mut self_activate_command = format!("{}/activate-rs", data.closure);

    if data.debug_logs {
        self_activate_command = format!("{} --debug-logs", self_activate_command);
    }

    if let Some(log_dir) = data.log_dir {
        self_activate_command = format!("{} --log-dir {}", self_activate_command, log_dir);
    }

    self_activate_command = format!(
        "{} activate '{}' {} --temp-path '{}'",
        self_activate_command,
        data.closure,
        match data.profile_info {
            ProfileInfo::ProfilePath { profile_path } =>
                format!("--profile-path '{}'", profile_path),
            ProfileInfo::ProfileUserAndName {
                profile_user,
                profile_name,
            } => format!(
                "--profile-user {} --profile-name {}",
                profile_user, profile_name
            ),
        },
        data.temp_path.display()
    );

    self_activate_command = format!(
        "{} --confirm-timeout {}",
        self_activate_command, data.confirm_timeout
    );

    if data.magic_rollback {
        self_activate_command = format!("{} --magic-rollback", self_activate_command);
    }

    if data.auto_rollback {
        self_activate_command = format!("{} --auto-rollback", self_activate_command);
    }

    if data.dry_activate {
        self_activate_command = format!("{} --dry-activate", self_activate_command);
    }

    if data.boot {
        self_activate_command = format!("{} --boot", self_activate_command);
    }

    if data.test {
        self_activate_command = format!("{} --test", self_activate_command);
    }

    if let Some(sudo_cmd) = &data.sudo {
        self_activate_command = format!("{} {}", sudo_cmd, self_activate_command);
    } else if let ProfileInfo::ProfilePath { profile_path } = data.profile_info {
        // nix-env refuses to set a profile in a directory that doesn't exist.
        // activate-rs on the host may come from another deploy-rs build, so
        // create the directory here before activating.
        if let Some(parent) = Path::new(profile_path).parent() {
            if !data.dry_activate && parent != Path::new("/") {
                self_activate_command = format!(
                    "mkdir -p '{}' && {}",
                    parent.display(),
                    self_activate_command
                );
            }
        }
    }

    self_activate_command
}

#[test]
fn test_activation_command_creates_profile_directory() {
    let profile_info = &ProfileInfo::ProfilePath {
        profile_path: "/scratch/user/profiles/home".to_string(),
    };
    let no_sudo: Option<String> = None;
    let sudo = Some("sudo -u root".to_string());
    let build = |sudo: &Option<String>, dry_activate: bool| {
        build_activate_command(&ActivateCommandData {
            sudo,
            profile_info,
            closure: "/nix/store/blah/etc",
            auto_rollback: true,
            temp_path: Path::new("/tmp"),
            confirm_timeout: 30,
            magic_rollback: true,
            debug_logs: false,
            log_dir: None,
            dry_activate,
            boot: false,
            test: false,
        })
    };
    assert!(build(&no_sudo, false).starts_with("mkdir -p '/scratch/user/profiles' && "));
    assert!(!build(&no_sudo, true).contains("mkdir"));
    assert!(!build(&sudo, false).contains("mkdir"));
}

#[test]
fn test_activation_command_builder() {
    let sudo = Some("sudo -u test".to_string());
    let profile_info = &ProfileInfo::ProfilePath {
        profile_path: "/blah/profiles/test".to_string(),
    };
    let closure = "/nix/store/blah/etc";
    let auto_rollback = true;
    let dry_activate = false;
    let boot = false;
    let test = false;
    let temp_path = Path::new("/tmp");
    let confirm_timeout = 30;
    let magic_rollback = true;
    let debug_logs = true;
    let log_dir = Some("/tmp/something.txt");

    assert_eq!(
        build_activate_command(&ActivateCommandData {
            sudo: &sudo,
            profile_info,
            closure,
            auto_rollback,
            temp_path,
            confirm_timeout,
            magic_rollback,
            debug_logs,
            log_dir,
            dry_activate,
            boot,
            test,
        }),
        "sudo -u test /nix/store/blah/etc/activate-rs --debug-logs --log-dir /tmp/something.txt activate '/nix/store/blah/etc' --profile-path '/blah/profiles/test' --temp-path '/tmp' --confirm-timeout 30 --magic-rollback --auto-rollback"
            .to_string(),
    );
}

struct WaitCommandData<'a> {
    sudo: &'a Option<String>,
    closure: &'a str,
    temp_path: &'a Path,
    activation_timeout: Option<u16>,
    debug_logs: bool,
    log_dir: Option<&'a str>,
}

fn build_wait_command(data: &WaitCommandData) -> String {
    let mut self_activate_command = format!("{}/activate-rs", data.closure);

    if data.debug_logs {
        self_activate_command = format!("{} --debug-logs", self_activate_command);
    }

    if let Some(log_dir) = data.log_dir {
        self_activate_command = format!("{} --log-dir {}", self_activate_command, log_dir);
    }

    self_activate_command = format!(
        "{} wait '{}' --temp-path '{}'",
        self_activate_command,
        data.closure,
        data.temp_path.display(),
    );
    if let Some(activation_timeout) = data.activation_timeout {
        self_activate_command = format!(
            "{} --activation-timeout {}",
            self_activate_command, activation_timeout
        );
    }

    if let Some(sudo_cmd) = &data.sudo {
        self_activate_command = format!("{} {}", sudo_cmd, self_activate_command);
    }

    self_activate_command
}

#[test]
fn test_wait_command_builder() {
    let sudo = Some("sudo -u test".to_string());
    let closure = "/nix/store/blah/etc";
    let temp_path = Path::new("/tmp");
    let activation_timeout = Some(600);
    let debug_logs = true;
    let log_dir = Some("/tmp/something.txt");

    assert_eq!(
        build_wait_command(&WaitCommandData {
            sudo: &sudo,
            closure,
            temp_path,
            activation_timeout,
            debug_logs,
            log_dir
        }),
        "sudo -u test /nix/store/blah/etc/activate-rs --debug-logs --log-dir /tmp/something.txt wait '/nix/store/blah/etc' --temp-path '/tmp' --activation-timeout 600"
            .to_string(),
    );
}

struct RevokeCommandData<'a> {
    sudo: &'a Option<String>,
    closure: &'a str,
    profile_info: ProfileInfo,
    debug_logs: bool,
    log_dir: Option<&'a str>,
}

fn build_revoke_command(data: &RevokeCommandData) -> String {
    let mut self_activate_command = format!("{}/activate-rs", data.closure);

    if data.debug_logs {
        self_activate_command = format!("{} --debug-logs", self_activate_command);
    }

    if let Some(log_dir) = data.log_dir {
        self_activate_command = format!("{} --log-dir {}", self_activate_command, log_dir);
    }

    self_activate_command = format!(
        "{} revoke {}",
        self_activate_command,
        match &data.profile_info {
            ProfileInfo::ProfilePath { profile_path } =>
                format!("--profile-path '{}'", profile_path),
            ProfileInfo::ProfileUserAndName {
                profile_user,
                profile_name,
            } => format!(
                "--profile-user {} --profile-name {}",
                profile_user, profile_name
            ),
        }
    );

    if let Some(sudo_cmd) = &data.sudo {
        self_activate_command = format!("{} {}", sudo_cmd, self_activate_command);
    }

    self_activate_command
}

#[test]
fn test_revoke_command_builder() {
    let sudo = Some("sudo -u test".to_string());
    let closure = "/nix/store/blah/etc";
    let profile_info = ProfileInfo::ProfilePath {
        profile_path: "/nix/var/nix/per-user/user/profile".to_string(),
    };
    let debug_logs = true;
    let log_dir = Some("/tmp/something.txt");

    assert_eq!(
        build_revoke_command(&RevokeCommandData {
            sudo: &sudo,
            closure,
            profile_info,
            debug_logs,
            log_dir
        }),
        "sudo -u test /nix/store/blah/etc/activate-rs --debug-logs --log-dir /tmp/something.txt revoke --profile-path '/nix/var/nix/per-user/user/profile'"
            .to_string(),
    );
}

async fn handle_sudo_stdin(
    ssh_activate_child: &mut tokio::process::Child,
    deploy_defs: &DeployDefs,
) -> Result<(), std::io::Error> {
    match ssh_activate_child.stdin.as_mut() {
        Some(stdin) => {
            let _ = stdin
                .write_all(
                    format!(
                        "{}\n",
                        deploy_defs.sudo_password.clone().unwrap_or("".to_string())
                    )
                    .as_bytes(),
                )
                .await;
            Ok(())
        }
        None => Err(std::io::Error::other(
            "Failed to open stdin for sudo command",
        )),
    }
}

#[derive(Error, Debug)]
pub enum SSHConfirmError {}

impl command::HasCommandError for SSHConfirmError {
    fn title() -> String {
        "SSH confirmation command (the server should roll back)".to_string()
    }
}

#[derive(Error, Debug)]
pub enum ConfirmProfileError {
    #[error("{0}")]
    SSHConfirm(#[from] command::CommandError<SSHConfirmError>),
}

pub async fn confirm_profile(
    deploy_data: &super::DeployData,
    deploy_defs: &super::DeployDefs,
    temp_path: &Path,
    ssh_addr: &str,
    closure: &str,
) -> Result<(), ConfirmProfileError> {
    let mut ssh_confirm_command = Command::new("ssh");
    ssh_confirm_command
        .arg(ssh_addr)
        .stdin(std::process::Stdio::piped());

    for ssh_opt in &deploy_data.merged_settings.ssh_opts {
        ssh_confirm_command.arg(ssh_opt);
    }

    let lock_path = super::make_lock_path(temp_path, closure);

    let mut confirm_command = format!("rm {}", lock_path.display());
    if let Some(sudo_cmd) = &deploy_defs.sudo {
        confirm_command = format!("{} {}", sudo_cmd, confirm_command);
    }

    debug!(
        "Attempting to run command to confirm deployment: {}",
        confirm_command
    );

    let mut ssh_confirm_child = ssh_confirm_command
        .arg(confirm_command)
        .spawn()
        .map_err(|e| ConfirmProfileError::SSHConfirm(command::CommandError::RunError(e)))?;

    if deploy_data
        .merged_settings
        .interactive_sudo
        .unwrap_or(false)
    {
        trace!("[confirm] Piping in sudo password");
        handle_sudo_stdin(&mut ssh_confirm_child, deploy_defs)
            .await
            .map_err(|err| ConfirmProfileError::SSHConfirm(command::CommandError::RunError(err)))?;
    }

    let ssh_confirm_exit_status = ssh_confirm_child
        .wait()
        .await
        .map_err(|err| ConfirmProfileError::SSHConfirm(command::CommandError::RunError(err)))?;

    match ssh_confirm_exit_status.code() {
        Some(0) => (),
        _exit_code => {
            return Err(ConfirmProfileError::SSHConfirm(
                command::CommandError::ExitStatus(
                    ssh_confirm_exit_status,
                    format!("{:?}", ssh_confirm_command),
                ),
            ))
        }
    };

    info!("Deployment confirmed.");

    Ok(())
}

#[derive(Error, Debug)]
pub enum SSHActivateError {
    #[error("Failed to spawn activation command over SSH: {0}")]
    OtherError(std::io::Error),
    #[error("Failed to pipe to child stdin: {0}")]
    PipeError(std::io::Error),
    #[error("Activating over SSH resulted in a bad exit code: {0:?}")]
    Timeout(tokio::sync::oneshot::error::RecvError),
}

impl command::HasCommandError for SSHActivateError {
    fn title() -> String {
        "SSH activation command".to_string()
    }
}

#[derive(Error, Debug)]
pub enum SSHWaitError {}

impl command::HasCommandError for SSHWaitError {
    fn title() -> String {
        "SSH wait command".to_string()
    }
}

#[derive(Error, Debug)]
pub enum DeployProfileError {
    #[error("{0}")]
    SSHActivate(#[from] command::CommandError<SSHActivateError>),

    #[error("{0}")]
    SSHWait(#[from] command::CommandError<SSHWaitError>),

    #[error("Error confirming deployment: {0}")]
    Confirm(#[from] ConfirmProfileError),
    #[error("Deployment data invalid: {0}")]
    InvalidDeployDataDefs(#[from] DeployDataDefsError),
}

async fn forward_reader<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    mut reader: R,
    mut writer: W,
) -> std::io::Result<()> {
    const BUF_SIZE: usize = 65536;
    let prefix = &'📠'.to_string().into_bytes();
    let mut buf = [0u8; BUF_SIZE];

    // We could instead use None, but having '\n' here is simpler and has the same effect.
    let mut previous_byte = b'\n';
    let mut out = Vec::with_capacity(BUF_SIZE);
    loop {
        let num_bytes_read = reader.read(&mut buf[..]).await?;
        if num_bytes_read == 0 {
            return Ok(());
        }

        out.clear();
        buf[..num_bytes_read].iter().for_each(|current_byte| {
            if previous_byte == b'\n' {
                out.extend_from_slice(prefix);
                out.push(b' ');
            }
            out.push(*current_byte);
            previous_byte = *current_byte;
        });

        if let Err(err) = writer.write_all(&out[..]).await {
            // Keep draining the reader so the child on the other end of the
            // pipe never blocks trying to write more than its OS pipe buffer
            // holds, even though we can no longer show its output.
            while reader.read(&mut buf[..]).await? != 0 {}
            return Err(err);
        }
    }
}

fn warn_stdstream_task_err(stream_name: &str, stdstream_task_result: Result<(), std::io::Error>) {
    if let Err(err) = stdstream_task_result {
        warn!("Error while decoding {}: {}", stream_name, err)
    }
}

async fn read_remote_process_child(
    mut process_child: tokio::process::Child,
    demarcate: bool,
) -> Result<std::process::ExitStatus, std::io::Error> {
    if !demarcate {
        return process_child.wait().await;
    }

    let stdout = process_child.stdout.take().expect("stdout piped");
    let stderr = process_child.stderr.take().expect("stderr piped");

    let stdout_task = forward_reader(stdout, tokio::io::stdout());
    let stderr_task = forward_reader(stderr, tokio::io::stderr());

    let (result, stdout_task_result, stderr_task_result) =
        tokio::join!(process_child.wait(), stdout_task, stderr_task);

    warn_stdstream_task_err("stdout", stdout_task_result);
    warn_stdstream_task_err("stderr", stderr_task_result);

    result
}

#[derive(Default)]
struct CapturedOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    replayed_stdout: usize,
    replayed_stderr: usize,
    passthrough: bool,
}

impl CapturedOutput {
    fn replay_pending(&mut self, demarcate: bool) {
        use std::io::Write;
        let stdout_bytes = format_output(&self.stdout[self.replayed_stdout..], demarcate);
        let stderr_bytes = format_output(&self.stderr[self.replayed_stderr..], demarcate);
        self.replayed_stdout = self.stdout.len();
        self.replayed_stderr = self.stderr.len();
        let _ = std::io::stdout().write_all(&stdout_bytes);
        let _ = std::io::stderr().write_all(&stderr_bytes);
    }

    fn replay_then_passthrough(&mut self, demarcate: bool) {
        self.replay_pending(demarcate);
        self.passthrough = true;
    }
}

fn replay_wait_failure(
    activation: &std::sync::Arc<std::sync::Mutex<CapturedOutput>>,
    wait: &std::sync::Arc<std::sync::Mutex<CapturedOutput>>,
    demarcate: bool,
) {
    activation
        .lock()
        .expect("activation output lock")
        .replay_then_passthrough(demarcate);
    wait.lock()
        .expect("wait output lock")
        .replay_pending(demarcate);
}

fn bytes_after_replay(line: &[u8], line_start: usize, replayed_through: usize) -> (&[u8], bool) {
    let skip = replayed_through.saturating_sub(line_start).min(line.len());
    (&line[skip..], skip == 0)
}

fn format_output(bytes: &[u8], demarcate: bool) -> Vec<u8> {
    if demarcate {
        bytes
            .split_inclusive(|byte| *byte == 10)
            .flat_map(|line| ["📠 ".as_bytes(), line])
            .flatten()
            .copied()
            .collect()
    } else {
        bytes.to_vec()
    }
}

#[cfg(test)]
fn replay_if_failed(
    output: &CapturedOutput,
    failed: bool,
    verbose: bool,
    demarcate: bool,
    stdout: &mut impl std::io::Write,
    stderr: &mut impl std::io::Write,
) {
    if !failed || verbose {
        return;
    }
    let _ = stdout.write_all(&format_output(&output.stdout, demarcate));
    let _ = stderr.write_all(&format_output(&output.stderr, demarcate));
}

async fn capture_reader<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    stderr: bool,
    shared: std::sync::Arc<std::sync::Mutex<CapturedOutput>>,
    demarcate: bool,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut pending = Vec::new();
    let mut line_start = 0;
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        {
            let mut captured = shared.lock().expect("captured output lock");
            let stream = if stderr {
                &mut captured.stderr
            } else {
                &mut captured.stdout
            };
            stream.extend_from_slice(&buffer[..count]);
        }
        pending.extend_from_slice(&buffer[..count]);
        while let Some(index) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=index).collect();
            let (passthrough, replayed_through) = {
                let output = shared.lock().expect("captured output lock");
                (
                    output.passthrough,
                    if stderr {
                        output.replayed_stderr
                    } else {
                        output.replayed_stdout
                    },
                )
            };
            if passthrough {
                let (remaining, starts_line) =
                    bytes_after_replay(&line, line_start, replayed_through);
                if !remaining.is_empty() {
                    write_remote_line(remaining, stderr, demarcate && starts_line);
                }
            } else if remote_line_is_important(&line) {
                write_remote_line(&line, stderr, demarcate);
            }
            line_start += line.len();
        }
    }
    if !pending.is_empty() {
        let (passthrough, replayed_through) = {
            let output = shared.lock().expect("captured output lock");
            (
                output.passthrough,
                if stderr {
                    output.replayed_stderr
                } else {
                    output.replayed_stdout
                },
            )
        };
        if passthrough {
            let (remaining, starts_line) =
                bytes_after_replay(&pending, line_start, replayed_through);
            if !remaining.is_empty() {
                write_remote_line(remaining, stderr, demarcate && starts_line);
            }
        } else if remote_line_is_important(&pending) {
            write_remote_line(&pending, stderr, demarcate);
        }
    }
    Ok(())
}

fn should_replay_captured_output(success: bool, verbose: bool) -> bool {
    !success && !verbose
}

fn remote_line_is_important(line: &[u8]) -> bool {
    let line = String::from_utf8_lossy(line);
    let trimmed = line.trim_start().to_ascii_lowercase();
    let uppercase = line.to_ascii_uppercase();
    trimmed.starts_with("warning:")
        || trimmed.starts_with("error:")
        || uppercase.contains("WARNING:")
        || uppercase.contains("ERROR:")
        || ["[WARN]", "[ERROR]", "⚠", "❌", " WARN", " ERROR"]
            .iter()
            .any(|marker| uppercase.contains(marker))
}

fn write_remote_line(line: &[u8], stderr: bool, demarcate: bool) {
    use std::io::Write;
    let mut output: Box<dyn std::io::Write> = if stderr {
        Box::new(std::io::stderr())
    } else {
        Box::new(std::io::stdout())
    };
    if demarcate {
        let _ = output.write_all("📠 ".as_bytes());
    }
    let _ = output.write_all(line);
}

async fn run_captured_remote_process(
    mut child: tokio::process::Child,
    shared: std::sync::Arc<std::sync::Mutex<CapturedOutput>>,
    demarcate: bool,
) -> Result<std::process::ExitStatus, std::io::Error> {
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let stdout_task = capture_reader(stdout, false, shared.clone(), demarcate);
    let stderr_task = capture_reader(stderr, true, shared, demarcate);
    let (status, stdout, stderr) = tokio::join!(child.wait(), stdout_task, stderr_task);
    stdout?;
    stderr?;
    status
}

#[allow(clippy::too_many_arguments)]
pub async fn deploy_profile(
    deploy_data: &super::DeployData,
    deploy_defs: &super::DeployDefs,
    closure: &str,
    dry_activate: bool,
    boot: bool,
    test: bool,
    demarcate_output: bool,
    verbose: bool,
) -> Result<(), DeployProfileError> {
    if !dry_activate {
        info!(
            "Activating profile `{}` for node `{}`",
            deploy_data.profile_name, deploy_data.node_name
        );
    }

    let temp_path: &Path = match &deploy_data.merged_settings.temp_path {
        Some(x) => x,
        None => Path::new("/tmp"),
    };

    let confirm_timeout = deploy_data.merged_settings.confirm_timeout.unwrap_or(30);

    let activation_timeout = deploy_data.merged_settings.activation_timeout;

    let magic_rollback = deploy_data.merged_settings.magic_rollback.unwrap_or(true);

    let auto_rollback = deploy_data.merged_settings.auto_rollback.unwrap_or(true);

    let self_activate_command = build_activate_command(&ActivateCommandData {
        sudo: &deploy_defs.sudo,
        profile_info: &deploy_data.get_profile_info()?,
        closure,
        auto_rollback,
        temp_path,
        confirm_timeout,
        magic_rollback,
        debug_logs: deploy_data.debug_logs,
        log_dir: deploy_data.log_dir.as_deref(),
        dry_activate,
        boot,
        test,
    });

    debug!("Constructed activation command: {}", self_activate_command);

    let hostname = match deploy_data.cmd_overrides.hostname {
        Some(ref x) => x,
        None => &deploy_data.node.node_settings.hostname,
    };

    let ssh_addr = format!("{}@{}", deploy_defs.ssh_user, hostname);

    let mut ssh_activate_command = Command::new("ssh");
    ssh_activate_command
        .arg(&ssh_addr)
        .stdin(std::process::Stdio::piped());
    if demarcate_output || !verbose {
        ssh_activate_command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
    }

    for ssh_opt in &deploy_data.merged_settings.ssh_opts {
        ssh_activate_command.arg(ssh_opt);
    }

    if !magic_rollback || dry_activate || boot {
        let mut ssh_activate_child = ssh_activate_command
            .arg(self_activate_command)
            .spawn()
            .map_err(|err| {
                DeployProfileError::SSHActivate(command::CommandError::OtherError(
                    SSHActivateError::OtherError(err),
                ))
            })?;

        if deploy_data
            .merged_settings
            .interactive_sudo
            .unwrap_or(false)
        {
            trace!("[activate] Piping in sudo password");
            handle_sudo_stdin(&mut ssh_activate_child, deploy_defs)
                .await
                .map_err(|err| {
                    DeployProfileError::SSHActivate(command::CommandError::OtherError(
                        SSHActivateError::PipeError(err),
                    ))
                })?;
        }

        let captured_output = std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let ssh_activate_result = if verbose {
            read_remote_process_child(ssh_activate_child, demarcate_output).await
        } else {
            run_captured_remote_process(
                ssh_activate_child,
                captured_output.clone(),
                demarcate_output,
            )
            .await
        };

        match ssh_activate_result {
            Err(err) => {
                return Err(DeployProfileError::SSHActivate(
                    command::CommandError::RunError(err),
                ))
            }
            Ok(ssh_activate_exit_status) => {
                match ssh_activate_exit_status.code() {
                    Some(0) => (),
                    _exit_code => {
                        if should_replay_captured_output(false, verbose) {
                            captured_output
                                .lock()
                                .expect("activation output lock")
                                .replay_pending(demarcate_output);
                        }
                        return Err(DeployProfileError::SSHActivate(
                            command::CommandError::ExitStatus(
                                ssh_activate_exit_status,
                                format!("{:?}", ssh_activate_command),
                            ),
                        ));
                    }
                };
            }
        }

        if dry_activate {
            info!("Completed dry-activate!");
        } else if boot {
            info!("Success activating for next boot, done!");
        } else {
            info!("Success activating, done!");
        }
    } else {
        let self_wait_command = build_wait_command(&WaitCommandData {
            sudo: &deploy_defs.sudo,
            closure,
            temp_path,
            activation_timeout,
            debug_logs: deploy_data.debug_logs,
            log_dir: deploy_data.log_dir.as_deref(),
        });

        debug!("Constructed wait command: {}", self_wait_command);

        let mut ssh_activate_child = ssh_activate_command
            .arg(self_activate_command)
            .spawn()
            .map_err(|err| {
                DeployProfileError::SSHActivate(command::CommandError::OtherError(
                    SSHActivateError::OtherError(err),
                ))
            })?;

        if deploy_data
            .merged_settings
            .interactive_sudo
            .unwrap_or(false)
        {
            trace!("[activate] Piping in sudo password");
            handle_sudo_stdin(&mut ssh_activate_child, deploy_defs)
                .await
                .map_err(|err| {
                    DeployProfileError::SSHActivate(command::CommandError::OtherError(
                        SSHActivateError::PipeError(err),
                    ))
                })?;
        }

        info!("Creating activation waiter");

        let mut ssh_wait_command = Command::new("ssh");
        ssh_wait_command
            .arg(&ssh_addr)
            .stdin(std::process::Stdio::piped());
        if demarcate_output || !verbose {
            ssh_wait_command
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
        }

        for ssh_opt in &deploy_data.merged_settings.ssh_opts {
            ssh_wait_command.arg(ssh_opt);
        }

        let activation_output =
            std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let thread_output = activation_output.clone();

        let mut thread = tokio::spawn(async move {
            let status = if verbose {
                read_remote_process_child(ssh_activate_child, demarcate_output).await
            } else {
                run_captured_remote_process(ssh_activate_child, thread_output, demarcate_output)
                    .await
            }
            .map_err(|err| DeployProfileError::SSHActivate(command::CommandError::RunError(err)))?;

            match status.code() {
                Some(0) => Ok(()),
                _ => Err(DeployProfileError::SSHActivate(
                    command::CommandError::ExitStatus(
                        status,
                        format!("{:?}", ssh_activate_command),
                    ),
                )),
            }
        });

        let mut ssh_wait_child = ssh_wait_command
            .arg(self_wait_command)
            .spawn()
            .map_err(|err| DeployProfileError::SSHWait(command::CommandError::RunError(err)))?;

        if deploy_data
            .merged_settings
            .interactive_sudo
            .unwrap_or(false)
        {
            trace!("[wait] Piping in sudo password");
            handle_sudo_stdin(&mut ssh_wait_child, deploy_defs)
                .await
                .map_err(|err| {
                    DeployProfileError::SSHActivate(command::CommandError::OtherError(
                        SSHActivateError::PipeError(err),
                    ))
                })?;
        }

        let wait_output = std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let early_activation = tokio::select! {
            x = async {
                if verbose {
                    read_remote_process_child(ssh_wait_child, demarcate_output).await
                } else {
                    run_captured_remote_process(
                        ssh_wait_child,
                        wait_output.clone(),
                        demarcate_output,
                    )
                    .await
                }
            } => {
                debug!("Wait command ended");
                let status = match x {
                    Ok(status) => status,
                    Err(err) => {
                        if !verbose {
                            replay_wait_failure(
                                &activation_output,
                                &wait_output,
                                demarcate_output,
                            );
                        }
                        return Err(DeployProfileError::SSHWait(
                            command::CommandError::RunError(err),
                        ));
                    }
                };
                match status.code() {
                    Some(0) => None,
                    _ => {
                        if !verbose {
                            replay_wait_failure(
                                &activation_output,
                                &wait_output,
                                demarcate_output,
                            );
                        }
                        return Err(DeployProfileError::SSHWait(
                            command::CommandError::ExitStatus(
                                status,
                                format!("{:?}", ssh_wait_command),
                            ),
                        ));
                    }
                }
            },
            result = &mut thread => {
                match result {
                    Ok(Ok(())) => Some(Ok(())),
                    Ok(Err(err)) => {
                        if !verbose {
                            activation_output
                                .lock()
                                .expect("activation output lock")
                                .replay_pending(demarcate_output);
                        }
                        return Err(err);
                    }
                    Err(err) => {
                        return Err(DeployProfileError::SSHActivate(
                            command::CommandError::RunError(err.into()),
                        ));
                    }
                }
            },
        };

        info!("Success activating, attempting to confirm activation");

        let confirm_result =
            confirm_profile(deploy_data, deploy_defs, temp_path, &ssh_addr, closure).await;
        if confirm_result.is_err() && !verbose {
            activation_output
                .lock()
                .expect("activation output lock")
                .replay_then_passthrough(demarcate_output);
        }
        confirm_result?;

        let activation_result = match early_activation {
            Some(result) => result,
            None => thread.await.map_err(|err| {
                DeployProfileError::SSHActivate(command::CommandError::RunError(err.into()))
            })?,
        };
        if let Err(err) = activation_result {
            if !verbose {
                activation_output
                    .lock()
                    .expect("activation output lock")
                    .replay_pending(demarcate_output);
            }
            return Err(err);
        }
    }

    Ok(())
}

#[derive(Error, Debug)]
pub enum SSHRevokeError {
    #[error("Failed to spawn revocation command over SSH: {0}")]
    SpawnRevokeError(std::io::Error),
}

impl command::HasCommandError for SSHRevokeError {
    fn title() -> String {
        "SSH revoke command".to_string()
    }
}

#[derive(Error, Debug)]
pub enum RevokeProfileError {
    #[error("{0}")]
    SSHRevoke(#[from] command::CommandError<SSHRevokeError>),

    #[error("Deployment data invalid: {0}")]
    InvalidDeployDataDefs(#[from] DeployDataDefsError),
}
pub async fn revoke(
    deploy_data: &crate::DeployData,
    deploy_defs: &crate::DeployDefs,
    closure: &str,
    demarcate_output: bool,
) -> Result<(), RevokeProfileError> {
    let self_revoke_command = build_revoke_command(&RevokeCommandData {
        sudo: &deploy_defs.sudo,
        closure,
        profile_info: deploy_data.get_profile_info()?,
        debug_logs: deploy_data.debug_logs,
        log_dir: deploy_data.log_dir.as_deref(),
    });

    debug!("Constructed revoke command: {}", self_revoke_command);

    let hostname = match deploy_data.cmd_overrides.hostname {
        Some(ref x) => x,
        None => &deploy_data.node.node_settings.hostname,
    };

    let ssh_addr = format!("{}@{}", deploy_defs.ssh_user, hostname);

    let mut ssh_revoke_command = Command::new("ssh");
    ssh_revoke_command
        .arg(&ssh_addr)
        .stdin(std::process::Stdio::piped());
    if demarcate_output {
        ssh_revoke_command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
    }

    for ssh_opt in &deploy_data.merged_settings.ssh_opts {
        ssh_revoke_command.arg(ssh_opt);
    }

    let mut ssh_revoke_child = ssh_revoke_command
        .arg(self_revoke_command)
        .spawn()
        .map_err(|err| {
            RevokeProfileError::SSHRevoke(command::CommandError::OtherError(
                SSHRevokeError::SpawnRevokeError(err),
            ))
        })?;

    if deploy_data
        .merged_settings
        .interactive_sudo
        .unwrap_or(false)
    {
        trace!("[revoke] Piping in sudo password");
        handle_sudo_stdin(&mut ssh_revoke_child, deploy_defs)
            .await
            .map_err(|err| RevokeProfileError::SSHRevoke(command::CommandError::RunError(err)))?;
    }

    let ssh_revoke_result = read_remote_process_child(ssh_revoke_child, demarcate_output).await;
    match ssh_revoke_result {
        Err(x) => Err(RevokeProfileError::SSHRevoke(
            command::CommandError::RunError(x),
        )),
        Ok(ref exit_status) => match exit_status.code() {
            Some(0) => Ok(()),
            _exit_code => Err(RevokeProfileError::SSHRevoke(
                command::CommandError::ExitStatus(
                    *exit_status,
                    format!("{:?}", ssh_revoke_command),
                ),
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn quiet_capture_keeps_output_for_failure_replay() {
        let child = Command::new("sh")
            .arg("-c")
            .arg("printf 'activation log'; printf 'remote warning\\n' >&2; exit 1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let status = run_captured_remote_process(child, output.clone(), true)
            .await
            .unwrap();
        let output = output.lock().unwrap();

        assert!(!status.success());
        assert_eq!(output.stdout, b"activation log");
        assert!(String::from_utf8_lossy(&output.stderr).contains("remote warning"));
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        replay_if_failed(
            &output,
            !status.success(),
            false,
            true,
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(stdout, "📠 activation log".as_bytes());
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("remote warning"));
    }

    #[tokio::test]
    async fn waiter_success_does_not_hide_late_activation_failure() {
        let activation_output =
            std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let activation = Command::new("sh")
            .arg("-c")
            .arg("sleep 0.1; printf 'late activation failure\\n'; exit 23")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut activation_task = tokio::spawn(run_captured_remote_process(
            activation,
            activation_output.clone(),
            true,
        ));
        let waiter = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let wait_output = std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let wait_task = run_captured_remote_process(waiter, wait_output, true);

        tokio::select! {
            status = wait_task => assert!(status.unwrap().success()),
            _ = &mut activation_task => panic!("activation completed first"),
        }
        let activation_status = activation_task.await.unwrap().unwrap();
        assert_eq!(activation_status.code(), Some(23));
        let captured = activation_output.lock().unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        replay_if_failed(&captured, true, false, false, &mut stdout, &mut stderr);
        assert!(String::from_utf8(stdout)
            .unwrap()
            .contains("late activation failure"));
    }

    #[tokio::test]
    async fn waiter_failure_replays_current_output_and_drains_later_output() {
        let activation_output =
            std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        let activation = Command::new("sh")
            .arg("-c")
            .arg("printf 'before\\n'; sleep 0.05; printf 'after\\n'; exit 0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let activation_task = tokio::spawn(run_captured_remote_process(
            activation,
            activation_output.clone(),
            true,
        ));
        let waiter = Command::new("sh")
            .arg("-c")
            .arg("printf 'wait error\\n' >&2; exit 1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let wait_output = std::sync::Arc::new(std::sync::Mutex::new(CapturedOutput::default()));
        assert!(
            !run_captured_remote_process(waiter, wait_output.clone(), true)
                .await
                .unwrap()
                .success()
        );
        replay_wait_failure(&activation_output, &wait_output, false);
        assert!(activation_task.await.unwrap().unwrap().success());
        let captured = activation_output.lock().unwrap();
        assert!(String::from_utf8_lossy(&captured.stdout).contains("before"));
        assert!(String::from_utf8_lossy(&captured.stdout).contains("after"));
    }

    #[test]
    fn successful_capture_is_suppressed_unless_verbose() {
        let output = CapturedOutput {
            stdout: b"success log".to_vec(),
            ..CapturedOutput::default()
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        replay_if_failed(&output, false, false, true, &mut stdout, &mut stderr);
        replay_if_failed(&output, true, true, true, &mut stdout, &mut stderr);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());
    }

    #[test]
    fn passthrough_does_not_repeat_a_replayed_partial_line() {
        let partial = b"activation started";
        let completed = b"activation started later failure\\n";
        let (remaining, starts_line) = bytes_after_replay(completed, 0, partial.len());
        assert_eq!(remaining, b" later failure\\n");
        assert!(!starts_line);
    }

    #[test]
    fn replayed_partial_chunk_is_not_emitted_twice() {
        let partial = b"activation started";
        let mut completed = partial.to_vec();
        completed.extend_from_slice(b" later failure");
        completed.push(10);
        let (remaining, starts_line) = bytes_after_replay(&completed, 0, partial.len());
        assert!(remaining.starts_with(b" later failure"));
        assert_eq!(remaining.last(), Some(&10));
        assert!(!starts_line);
    }

    #[test]
    fn standard_remote_warning_and_error_prefixes_are_important() {
        assert!(remote_line_is_important(b"  Warning: watch out\\n"));
        assert!(remote_line_is_important(b"error: activation failed\\n"));
        let mut colored_warning = [27, b'[', b'3', b'3', b'm'].to_vec();
        colored_warning.extend_from_slice(b"Warning: colored warning");
        assert!(remote_line_is_important(&colored_warning));
        assert!(!remote_line_is_important(b"ordinary output\\n"));
    }

    #[tokio::test]
    async fn verbose_remote_output_streams_with_demarcation() {
        let mut output = Vec::new();
        forward_reader(&b"remote output\\n"[..], &mut output)
            .await
            .unwrap();
        assert_eq!(output, "📠 remote output\\n".as_bytes());
    }

    #[tokio::test]
    async fn test_forward_reader_prefixes_each_line() {
        let mut out = Vec::new();
        forward_reader(&b"hello\nworld\n"[..], &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "📠 hello\n📠 world\n");
    }

    #[tokio::test]
    async fn test_forward_reader_prefixes_last_line_without_trailing_newline() {
        let mut out = Vec::new();
        forward_reader(&b"hello\nworld"[..], &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "📠 hello\n📠 world");
    }

    #[tokio::test]
    async fn test_forward_reader_empty_input() {
        let mut out = Vec::new();
        forward_reader(&b""[..], &mut out).await.unwrap();
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn test_forward_reader_prefixes_blank_lines_between_content() {
        let mut out = Vec::new();
        forward_reader(&b"a\n\n\nb\n"[..], &mut out).await.unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "📠 a\n📠 \n📠 \n📠 b\n");
    }

    #[tokio::test]
    async fn test_forward_reader_prefixes_leading_newline() {
        let mut out = Vec::new();
        forward_reader(&b"\nfoo\n"[..], &mut out).await.unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "📠 \n📠 foo\n");
    }

    #[tokio::test]
    async fn test_forward_reader_long_line_split_across_many_reads() {
        let (mut writer, reader) = tokio::io::duplex(4);
        let input: Vec<u8> = (0..500).map(|_| b'x').collect();
        let expected_body = String::from_utf8(input.clone()).unwrap();

        let write_task = tokio::spawn(async move {
            writer.write_all(&input).await.unwrap();
        });

        let mut out = Vec::new();
        forward_reader(reader, &mut out).await.unwrap();
        write_task.await.unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("📠 {}", expected_body)
        );
    }

    #[tokio::test]
    async fn test_forward_reader_newline_split_across_reads() {
        let (mut writer, reader) = tokio::io::duplex(1);
        let input = b"abc\ndef\n".to_vec();

        let write_task = tokio::spawn(async move {
            writer.write_all(&input).await.unwrap();
        });

        let mut out = Vec::new();
        forward_reader(reader, &mut out).await.unwrap();
        write_task.await.unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "📠 abc\n📠 def\n");
    }

    struct AlwaysFailWriter;

    impl tokio::io::AsyncWrite for AlwaysFailWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Err(std::io::Error::other("write always fails")))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn test_forward_reader_drains_reader_after_write_failure() {
        // Regression test: if the local write fails, forward_reader must
        // keep draining the reader until EOF instead of abandoning it, so
        // the remote child on the other end of the pipe never blocks on a
        // full OS pipe buffer.
        let (mut writer, reader) = tokio::io::duplex(4);
        let input: Vec<u8> = (0..5000).map(|_| b'x').collect();

        let write_task = tokio::spawn(async move {
            writer.write_all(&input).await.unwrap();
        });

        let result = forward_reader(reader, AlwaysFailWriter).await;
        assert!(result.is_err(), "the write error must still be reported");

        // If forward_reader stopped draining after the first write failure,
        // the duplex's bounded buffer (capacity 4) would fill up and this
        // would hang forever instead of completing.
        tokio::time::timeout(std::time::Duration::from_secs(5), write_task)
            .await
            .expect("reader was not fully drained after the write failure")
            .unwrap();
    }
}
