# SPDX-FileCopyrightText: 2026 Serokell <https://serokell.io/>
#
# SPDX-License-Identifier: MPL-2.0

# Pure-evaluation test for `../filter-groups.nix`.
#
# Asserts:
#   - nodes match on groups set on the node, on a profile or on the deploy.
#   - `groups` can be a string or a list.
#   - other nodes are dropped without evaluating their profiles.
#   - top-level deploy attrs are preserved.

{ pkgs }:
let
  filterGroups = import ../filter-groups.nix;

  # Evaluating this profile would fail the test
  unevaluated = throw "a node outside the wanted groups was evaluated";

  deploy = {
    sshUser = "deployer";
    nodes = {
      web = {
        hostname = "web.example";
        groups = "web";
        profiles.system.path = "/nix/store/0000000000000000000000000000000000-web";
      };
      db = {
        hostname = "db.example";
        profiles.system = {
          groups = [
            "db"
            "prod"
          ];
          path = "/nix/store/0000000000000000000000000000000000-db";
        };
      };
      other = {
        hostname = "other.example";
        groups = [ "lab" ];
        profiles.system.path = unevaluated;
      };
    };
  };

  names = d: builtins.attrNames d.nodes;
  forced = d: builtins.deepSeq d d;

  web = forced (filterGroups [ "web" ] deploy);
  prod = forced (filterGroups [ "prod" "web" ] deploy);
  none = forced (filterGroups [ "missing" ] deploy);
  everyone = filterGroups [ "all" ] (deploy // { groups = "all"; });

  selectBuilders = args: import ../select-builders.nix ({
    inherit filterGroups;
    groups = [ "web" ];
    builderGroup = "builders";
    node = null;
    profile = null;
  } // args);
  withBuilders = deploy // {
    nodes = deploy.nodes // {
      builder = {
        hostname = "builder.example";
        sshUser = "builder";
        groups = "builders";
        user = unevaluated;
        profiles.system = {
          autoRollback = unevaluated;
          path = {
            system = "aarch64-linux";
            drvPath = unevaluated;
            outPath = unevaluated;
          };
        };
      };
    };
  };
  builders = forced (selectBuilders { } withBuilders);
  targeted = forced (selectBuilders { groups = null; node = "web"; } withBuilders);
  profiled = forced (selectBuilders { node = "web"; profile = "system"; } withBuilders);
  emptyBuilder = forced (selectBuilders { } (deploy // {
    nodes = deploy.nodes // { empty = { hostname = "empty.example"; groups = "builders"; }; };
  }));
in
assert names web == [ "web" ];
assert
  names prod == [
    "db"
    "web"
  ];
assert names none == [ ];
assert
  names everyone == [
    "db"
    "other"
    "web"
  ];
assert web.sshUser == "deployer";
assert names builders == [ "builder" "web" ];
assert names targeted == [ "builder" "web" ];
assert names profiled == [ "builder" "web" ];
assert builders.nodes.web == deploy.nodes.web;
assert builders.nodes.builder.hostname == "builder.example";
assert builders.nodes.builder.sshUser == "builder";
assert builders.nodes.builder.profiles.system.system == "aarch64-linux";
assert builders.nodes.builder.profiles.system.path == "";
assert !(builders.nodes.builder ? user);
assert !(builders.nodes.builder.profiles.system ? autoRollback);
assert !(builders.nodes.builder.profiles.system ? drvPath);
assert emptyBuilder.nodes.empty.profiles == { };

pkgs.runCommand "filter-groups-test" { } "touch $out"
