// SPDX-FileCopyrightText: 2026 Theofilos Augoustis
//
// SPDX-License-Identifier: MPL-2.0

//! `--build-per-system`: build each system's profiles once.
//!
//! Profiles for the deploying machine's own system build locally, one after
//! another, so the local store shares everything they have in common. So do
//! profiles of another system whose node sets `remoteBuild = false`. Their
//! build goes through this machine's Nix and its configured builders, for
//! targets too weak to build for themselves. Each other system builds on one
//! target host of that system, the least loaded one that answers. The
//! results are then copied from there to the others.
//!
//! With `--builder-group`, all known systems instead build on answering
//! members of that group, excluding `remoteBuild = false`. Builders may be
//! outside the deployment selection; missing builders fail their system.
//!
//! Every target host is asked first. Hosts that don't answer are left out,
//! since copying to them would hang the deploy.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::time::Duration;

use log::{info, warn};
use thiserror::Error;
use tokio::process::Command;
use tokio::task::JoinSet;

use crate::push::{BuildHost, PushProfileData};

/// How long a candidate builder gets to answer.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Error, Debug)]
pub enum BuildPlanError {
    #[error("Failed to ask Nix for the local system: {0}")]
    LocalSystem(std::io::Error),
    #[error("`nix config show system` failed with status {0:?}")]
    LocalSystemExit(Option<i32>),
}

/// The system this machine builds for.
pub async fn local_system() -> Result<String, BuildPlanError> {
    let output = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command"])
        .args(["config", "show", "system"])
        .stderr(Stdio::inherit())
        .output()
        .await
        .map_err(BuildPlanError::LocalSystem)?;
    if !output.status.success() {
        return Err(BuildPlanError::LocalSystemExit(output.status.code()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[derive(Clone, Debug)]
pub struct Builder {
    system: String,
    host: BuildHost,
}

/// Collect builders independently of which profiles will be deployed.
pub fn builder_candidates(
    data: &[crate::data::Data],
    overrides: &crate::CmdOverrides,
    group: &str,
) -> Vec<Builder> {
    let mut builders = Vec::new();
    for data in data {
        let mut nodes: Vec<_> = data.nodes.iter().collect();
        nodes.sort_by_key(|(name, _)| *name);
        for (name, node) in nodes {
            let mut profiles: Vec<_> = node.node_settings.profiles.iter().collect();
            profiles.sort_by_key(|(name, _)| *name);
            for (pname, profile) in profiles {
                let merged = crate::make_deploy_data(
                    &data.generic_settings,
                    node,
                    name.clone(),
                    profile,
                    pname.clone(),
                    overrides,
                    false,
                    None,
                );
                if merged.merged_settings.groups.contains(group)
                    && merged.merged_settings.remote_build != Some(false)
                {
                    if let Some(system) = &profile.profile_settings.system {
                        builders.push(Builder {
                            system: system.clone(),
                            host: BuildHost::of_deploy_data(&merged),
                        });
                    }
                }
            }
        }
    }
    builders
}

/// Returns nodes that didn't answer or have no answering builder.
pub async fn assign_build_hosts(
    profiles: &mut [PushProfileData],
    builders: Option<&[Builder]>,
) -> Result<Vec<String>, BuildPlanError> {
    let local = if builders.is_none() {
        local_system().await?
    } else {
        String::new()
    };
    let loads = probe_all(
        profiles.iter().map(BuildHost::of_node).chain(
            builders
                .into_iter()
                .flatten()
                .map(|builder| builder.host.clone()),
        ),
    )
    .await;
    Ok(assign_with_loads(profiles, builders, &local, &loads))
}

fn assign_with_loads(
    profiles: &mut [PushProfileData],
    builders: Option<&[Builder]>,
    local: &str,
    loads: &HashMap<BuildHost, Option<f64>>,
) -> Vec<String> {
    let mut unreachable: Vec<String> = Vec::new();
    for profile in profiles.iter() {
        let node = &profile.deploy_data.node_name;
        if loads[&BuildHost::of_node(profile)].is_none() && !unreachable.contains(node) {
            unreachable.push(node.clone());
        }
    }

    let mut foreign: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, profile) in profiles.iter_mut().enumerate() {
        if unreachable.contains(&profile.deploy_data.node_name) {
            continue;
        }
        let system = profile.deploy_data.profile.profile_settings.system.clone();
        match placement(
            system.as_deref(),
            local,
            profile.deploy_data.merged_settings.remote_build,
            builders.is_some(),
        ) {
            Placement::Here => {
                profile.build_host = None;
                profile.deploy_data.merged_settings.remote_build = Some(false);
            }
            Placement::OnTarget => foreign.entry(system.unwrap()).or_default().push(i),
            Placement::Unchanged => (),
        }
    }

    for (system, indices) in foreign {
        let mut candidates: Vec<BuildHost> = Vec::new();
        if let Some(builders) = builders {
            candidates.extend(
                builders
                    .iter()
                    .filter(|builder| builder.system == system)
                    .map(|builder| builder.host.clone()),
            );
        } else {
            for &i in &indices {
                let host = BuildHost::of_node(&profiles[i]);
                if !candidates.contains(&host) {
                    candidates.push(host);
                }
            }
        }

        let answers = candidates.into_iter().map(|host| {
            let load = loads[&host];
            (host, load)
        });
        match least_loaded(answers) {
            Some(builder) => {
                info!(
                    "Building {} profiles for {} on {}",
                    indices.len(),
                    system,
                    builder.hostname
                );
                for i in indices {
                    profiles[i].build_host = Some(builder.clone());
                }
            }
            None => {
                warn!("No {} builder answered", system);
                for i in indices {
                    let node = &profiles[i].deploy_data.node_name;
                    if !unreachable.contains(node) {
                        unreachable.push(node.clone());
                    }
                }
            }
        }
    }

    unreachable
}

#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// Build through this machine's Nix, which may hand it to its builders.
    Here,
    /// Build on one target host of the profile's system.
    OnTarget,
    /// Keep the node's own settings.
    Unchanged,
}

/// Where a profile builds. `remote_build` is the node's merged setting. An
/// explicit `false` on another system keeps the build here, so its target
/// never builds.
fn placement(
    system: Option<&str>,
    local: &str,
    remote_build: Option<bool>,
    builder_group: bool,
) -> Placement {
    match system {
        // A hand-written store path has no known system.
        None => Placement::Unchanged,
        Some(_) if builder_group => Placement::OnTarget,
        Some(system) if system == local => Placement::Here,
        Some(_) if remote_build == Some(false) => Placement::Here,
        Some(_) => Placement::OnTarget,
    }
}

/// Load per core of each distinct host, asked in parallel. None means the
/// host didn't answer.
async fn probe_all(hosts: impl IntoIterator<Item = BuildHost>) -> HashMap<BuildHost, Option<f64>> {
    let mut probes = JoinSet::new();
    let mut seen = Vec::new();
    for host in hosts {
        if seen.contains(&host) {
            continue;
        }
        seen.push(host.clone());
        probes.spawn(async move {
            let load = probe_load(&host).await;
            (host, load)
        });
    }
    probes.join_all().await.into_iter().collect()
}

/// Load per core, or none when the host doesn't answer in time.
async fn probe_load(host: &BuildHost) -> Option<f64> {
    let mut command = Command::new("ssh");
    command
        .args(&host.ssh_opts)
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .arg(format!("{}@{}", host.ssh_user, host.hostname))
        .arg("echo deploy-rs-load $(nproc) $(cut -d' ' -f1 /proc/loadavg)")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_load(&String::from_utf8_lossy(&output.stdout))
}

/// Reads `deploy-rs-load <cores> <load>`, ignoring anything a login shell
/// printed before it.
fn parse_load(output: &str) -> Option<f64> {
    let line = output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("deploy-rs-load "))?;
    let mut fields = line.split_whitespace();
    let cores: f64 = fields.next()?.parse().ok()?;
    let load: f64 = fields.next()?.parse().ok()?;
    (cores > 0.0).then(|| load / cores)
}

/// First host with the lowest load among those that answered.
fn least_loaded<T>(answers: impl IntoIterator<Item = (T, Option<f64>)>) -> Option<T> {
    let mut best: Option<(T, f64)> = None;
    for (host, load) in answers {
        let Some(load) = load else { continue };
        if best.as_ref().is_none_or(|(_, b)| load < *b) {
            best = Some((host, load));
        }
    }
    best.map(|(host, _)| host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overrides() -> crate::CmdOverrides {
        crate::CmdOverrides {
            ssh_user: None,
            profile_user: None,
            ssh_opts: None,
            groups: None,
            fast_connection: None,
            auto_rollback: None,
            hostname: None,
            magic_rollback: None,
            temp_path: None,
            confirm_timeout: None,
            activation_timeout: None,
            sudo: None,
            interactive_sudo: None,
            dry_activate: false,
            remote_build: false,
            build_per_system: true,
            builder_group: Some("builders".into()),
        }
    }

    fn fixture() -> crate::data::Data {
        serde_json::from_value(serde_json::json!({
            "sshUser": "deployer",
            "nodes": {
                "target": {"hostname": "target", "remoteBuild": false, "groups": "deploy", "profiles": {
                    "system": {"path": "/nix/store/target", "system": "aarch64-linux"}
                }},
                "busy": {"hostname": "busy", "groups": "builders", "profiles": {
                    "system": {"path": "", "system": "aarch64-linux"}
                }},
                "idle": {"hostname": "idle", "groups": "builders", "sshOpts": ["-p", "2222"], "profiles": {
                    "system": {"path": "", "system": "aarch64-linux", "sshUser": "builder"}
                }},
                "excluded": {"hostname": "excluded", "groups": "builders", "remoteBuild": false, "profiles": {
                    "system": {"path": "", "system": "aarch64-linux"}
                }},
                "other": {"hostname": "other", "groups": "builders", "profiles": {
                    "system": {"path": "", "system": "x86_64-linux"}
                }}
            }
        })).unwrap()
    }

    fn target(data: &crate::data::Data) -> PushProfileData {
        let node = &data.nodes["target"];
        let deploy_data = crate::make_deploy_data(
            &data.generic_settings,
            node,
            "target".into(),
            &node.node_settings.profiles["system"],
            "system".into(),
            &overrides(),
            false,
            None,
        );
        PushProfileData {
            supports_flakes: true,
            check_sigs: false,
            repo: ".".into(),
            deploy_defs: deploy_data.defs().unwrap(),
            deploy_data,
            keep_result: false,
            result_path: None,
            extra_build_args: vec![],
            verbose: false,
            build_host: None,
            copy_timeout: None,
        }
    }

    #[test]
    fn builder_group_overrides_local_and_remote_build_placement() {
        for remote in [None, Some(false), Some(true)] {
            assert_eq!(
                placement(Some("aarch64-linux"), "aarch64-linux", remote, true),
                Placement::OnTarget
            );
            assert_eq!(
                placement(Some("aarch64-linux"), "aarch64-darwin", remote, true),
                Placement::OnTarget
            );
            assert_eq!(
                placement(None, "aarch64-darwin", remote, true),
                Placement::Unchanged
            );
        }
    }

    #[test]
    fn builders_are_independent_of_deployment_selection_and_exclude_remote_build_false() {
        let data = fixture();
        let builders = builder_candidates(std::slice::from_ref(&data), &overrides(), "builders");
        assert_eq!(
            builders
                .iter()
                .map(|b| b.host.hostname.as_str())
                .collect::<Vec<_>>(),
            ["busy", "idle", "other"]
        );
        let mut profiles = vec![target(&data)];
        let mut loads = HashMap::from([(BuildHost::of_node(&profiles[0]), Some(0.0))]);
        for builder in &builders {
            loads.insert(
                builder.host.clone(),
                Some(if builder.host.hostname == "busy" {
                    2.0
                } else {
                    0.1
                }),
            );
        }
        assert!(
            assign_with_loads(&mut profiles, Some(&builders), "aarch64-linux", &loads).is_empty()
        );
        let builder = profiles[0].build_host.as_ref().unwrap();
        assert_eq!(builder.hostname, "idle");
        assert_eq!(builder.ssh_user, "builder");
        assert_eq!(builder.ssh_opts, ["-p", "2222"]);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].deploy_data.node_name, "target");
        loads.insert(builder.clone(), None);
        assert!(
            assign_with_loads(&mut profiles, Some(&builders), "aarch64-darwin", &loads).is_empty()
        );
        assert_eq!(profiles[0].build_host.as_ref().unwrap().hostname, "busy");
    }

    #[test]
    fn missing_or_silent_builders_fail_only_their_systems_nodes() {
        let data = fixture();
        let builders = builder_candidates(std::slice::from_ref(&data), &overrides(), "builders");
        for candidates in [&builders[..], &[]] {
            let mut profiles = vec![target(&data), target(&data)];
            profiles[1].deploy_data.node_name = "second".into();
            profiles[1].deploy_data.profile.profile_settings.system = Some("x86_64-linux".into());
            let mut loads = HashMap::from([(BuildHost::of_node(&profiles[0]), Some(0.0))]);
            for builder in &builders {
                loads.insert(
                    builder.host.clone(),
                    (builder.system == "x86_64-linux").then_some(0.5),
                );
            }
            let failed =
                assign_with_loads(&mut profiles, Some(candidates), "aarch64-linux", &loads);
            assert!(failed.contains(&"target".into()));
            assert!(profiles[0].build_host.is_none());
            if !candidates.is_empty() {
                assert_eq!(failed, ["target"]);
                assert_eq!(profiles[1].build_host.as_ref().unwrap().hostname, "other");
            } else {
                assert!(failed.contains(&"second".into()));
            }
        }
    }

    #[test]
    fn flag_absent_preserves_local_and_target_builds_and_unknown_settings() {
        let data = fixture();
        for (remote, system, expected_remote) in [
            (Some(false), Some("aarch64-linux"), false),
            (Some(true), Some("aarch64-linux"), true),
            (Some(true), Some("aarch64-darwin"), false),
            (Some(true), None, false),
        ] {
            let mut profiles = vec![target(&data)];
            profiles[0].deploy_data.merged_settings.remote_build = remote;
            profiles[0].deploy_data.profile.profile_settings.system = system.map(str::to_string);
            let host = BuildHost::of_node(&profiles[0]);
            let loads = HashMap::from([(host.clone(), Some(0.0))]);
            assert!(assign_with_loads(&mut profiles, None, "aarch64-darwin", &loads).is_empty());
            assert_eq!(profiles[0].build_host, expected_remote.then_some(host));
            if system.is_none() {
                assert_eq!(profiles[0].deploy_data.merged_settings.remote_build, remote);
            }
        }
    }

    #[test]
    fn parse_load_divides_by_cores() {
        assert_eq!(parse_load("deploy-rs-load 8 4.00\n"), Some(0.5));
    }

    #[test]
    fn parse_load_skips_login_noise() {
        let output = "motd line\nzsh: some warning\ndeploy-rs-load 4 1.0\n";
        assert_eq!(parse_load(output), Some(0.25));
    }

    #[test]
    fn parse_load_rejects_garbage() {
        assert_eq!(parse_load(""), None);
        assert_eq!(parse_load("deploy-rs-load x 1"), None);
        assert_eq!(parse_load("deploy-rs-load 0 1"), None);
    }

    #[test]
    fn least_loaded_skips_silent_hosts() {
        let answers = vec![("hogged", Some(3.0)), ("down", None), ("idle", Some(0.1))];
        assert_eq!(least_loaded(answers), Some("idle"));
    }

    #[test]
    fn least_loaded_keeps_the_first_on_a_tie() {
        let answers = vec![("a", Some(0.5)), ("b", Some(0.5))];
        assert_eq!(least_loaded(answers), Some("a"));
    }

    #[test]
    fn own_system_builds_here() {
        assert_eq!(
            placement(Some("aarch64-darwin"), "aarch64-darwin", Some(true), false),
            Placement::Here
        );
    }

    #[test]
    fn other_system_builds_on_a_target() {
        assert_eq!(
            placement(Some("aarch64-linux"), "aarch64-darwin", Some(true), false),
            Placement::OnTarget
        );
        assert_eq!(
            placement(Some("aarch64-linux"), "aarch64-darwin", None, false),
            Placement::OnTarget
        );
    }

    #[test]
    fn other_system_without_remote_build_builds_here() {
        assert_eq!(
            placement(Some("aarch64-linux"), "aarch64-darwin", Some(false), false),
            Placement::Here
        );
    }

    #[test]
    fn unknown_system_keeps_its_settings() {
        assert_eq!(
            placement(None, "aarch64-darwin", Some(false), false),
            Placement::Unchanged
        );
    }

    #[test]
    fn least_loaded_without_answers_is_none() {
        assert_eq!(least_loaded(vec![("down", None::<f64>)]), None);
    }
}
