# SPDX-FileCopyrightText: 2026 Theofilos Augoustis
#
# SPDX-License-Identifier: MPL-2.0

# Keep the deployment selection and builder-group candidates in one evaluation.
# Builder-only profiles expose connection settings and system, never their
# output/derivation paths or activation settings.
{ filterGroups, groups, builderGroup, node, profile }:
deploy:
let
  selectedGroups = if groups == null then deploy else filterGroups groups deploy;
  selectedNodes = if node == null then selectedGroups.nodes
    else builtins.intersectAttrs { ${node} = null; } selectedGroups.nodes;
  builders = filterGroups [ builderGroup ] deploy;
  kept = deploy // { nodes = builders.nodes // selectedNodes; };
  connection = builtins.intersectAttrs {
    sshUser = null;
    sshOpts = null;
    groups = null;
    remoteBuild = null;
  };
  groupsOf = x:
    let g = x.groups or [ ]; in if builtins.isList g then g else [ g ];
  builderProfile = n: p:
    builtins.elem builderGroup (groupsOf deploy ++ groupsOf n ++ groupsOf p);
  patchNode = name: n:
    let
      deploying = builtins.hasAttr name selectedNodes;
      nodeProfiles = n.profiles or { };
      fullProfile = pname:
        deploying && (profile == null || profile == pname) &&
        (groups == null || builtins.any (g: builtins.elem g groups)
          (groupsOf deploy ++ groupsOf n ++ groupsOf nodeProfiles.${pname}));
      profiles = builtins.mapAttrs (pname: p:
        if fullProfile pname then p else
        connection p // {
          path = "";
          system = if !builderProfile n p then null
            else if builtins.isAttrs p.path then p.path.system or null else p.system or null;
        }
      ) (builtins.removeAttrs nodeProfiles (builtins.filter
        (pname: !(deploying || builderProfile n nodeProfiles.${pname}))
        (builtins.attrNames nodeProfiles)));
    in
    (if deploying then n else connection n // { inherit (n) hostname; }) // { inherit profiles; };
in
kept // { nodes = builtins.mapAttrs patchNode kept.nodes; }
