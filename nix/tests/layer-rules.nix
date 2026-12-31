# Evaluation-only integration tests against real, pinned compositor modules.
{
  system ? builtins.currentSystem,
}:
let
  lock = (builtins.fromJSON (builtins.readFile ../../devenv.lock)).nodes.nixpkgs.locked;
  pkgs = import (builtins.fetchTree lock) { inherit system; };
  lib = pkgs.lib;
  homeManager = builtins.fetchTree {
    type = "github";
    owner = "nix-community";
    repo = "home-manager";
    rev = "640725978b99076e18e069f6e7d2959124584f8f";
    narHash = "sha256-u4DIIZgznEGzByxXrxWCXK19VcMtTBmi/M9gZ7Jk9bM=";
  };
  mangoSource = builtins.fetchTree {
    type = "github";
    owner = "DreamMaoMao";
    repo = "mangowc";
    rev = "641c36fcbbe508c46f27b435d5a68d4e9b32f59f";
    narHash = "sha256-od6lK1KOquakP/GD17fGEm1ck5EMZa/s+jhmvGrRFzk=";
  };
  mangoModule = import (mangoSource + "/nix/hm-modules.nix") {
    packages.${system}.mango = pkgs.mango;
  };
  hmLib = import (homeManager + "/modules/lib/stdlib-extended.nix") lib;
  hmModules = import (homeManager + "/modules/modules.nix") {
    inherit pkgs;
    lib = hmLib;
    check = true;
    minimal = false;
  };
  evaluate =
    {
      settings ? { },
      compositors ? { },
      mango ? false,
      withoutHyprland ? false,
    }:
    (hmLib.evalModules {
      class = "homeManager";
      specialArgs.modulesPath = toString (homeManager + "/modules");
      modules = hmModules ++ [
        {
          imports = [ ../home-manager.nix ] ++ lib.optional mango mangoModule;
          disabledModules = lib.optional withoutHyprland "services/window-managers/hyprland.nix";
          home.username = "layer-check";
          home.homeDirectory = "/home/layer-check";
          home.stateVersion = "26.05";
          services.cookie-cutter = {
            enable = true;
            package = pkgs.hello;
          }
          // settings;
          wayland.windowManager = compositors;
        }
      ];
    });
  hyprland = {
    enable = true;
    package = null;
    portalPackage = null;
    configType = "lua";
    systemd.enable = false;
  };
  mango = {
    enable = true;
    systemd.enable = false;
  };
  baseline = evaluate {
    compositors = {
      inherit hyprland;
      inherit mango;
    };
    mango = true;
  };
  enabled = evaluate {
    settings = {
      hyprland.enable = true;
      mango.enable = true;
    };
    compositors = {
      hyprland = hyprland // {
        extraConfig = "-- user Lua\nhl.general { border_size = 2 }";
      };
      mango = mango // {
        extraConfig = "# user Mango\nborderpx=2\n";
      };
    };
    mango = true;
  };
  appDisabled = evaluate {
    settings = {
      enable = false;
      hyprland.enable = true;
      mango.enable = true;
    };
    compositors = { inherit hyprland mango; };
    mango = true;
  };
  failed =
    evaluation: map (a: a.message) (builtins.filter (a: !a.assertion) evaluation.config.assertions);
  hasFailure = needle: evaluation: lib.any (lib.hasInfix needle) (failed evaluation);
  lua = enabled.config.xdg.configFile."hypr/hyprland.lua".text;
  mangoConfig = enabled.config.wayland.windowManager.mango.extraConfig;
  checks = {
    defaultsAddNoRules =
      baseline.config.wayland.windowManager.hyprland.extraConfig == ""
      && baseline.config.wayland.windowManager.mango.extraConfig == "";
    disabledAppAddsNoRules =
      appDisabled.config.wayland.windowManager.hyprland.extraConfig == ""
      && appDisabled.config.wayland.windowManager.mango.extraConfig == "";
    preservesUserLua = lib.hasInfix "hl.general { border_size = 2 }" lua;
    preservesUserMango = lib.hasInfix "borderpx=2" mangoConfig;
    exactNormalLua = lib.hasInfix ''namespace = "^cookie-cutter-egui-canvas$"'' lua;
    exactDiagnosticLua = lib.hasInfix ''namespace = "^cookie-cutter-editor$"'' lua;
    exactNormalMango = lib.hasInfix "layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-egui-canvas$" mangoConfig;
    exactDiagnosticMango = lib.hasInfix "layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-editor$" mangoConfig;
    enabledAssertionsPass = failed enabled == [ ];
    missingMangoDefaultHarmless = failed (evaluate { }) == [ ];
    missingMangoRequestedExplained = hasFailure "wayland.windowManager.mango.enable" (evaluate {
      settings.mango.enable = true;
    });
    disabledMangoRequestedExplained = hasFailure "wayland.windowManager.mango.enable" (evaluate {
      settings.mango.enable = true;
      mango = true;
    });
    disabledHyprlandRequestedExplained = hasFailure "wayland.windowManager.hyprland.enable" (evaluate {
      settings.hyprland.enable = true;
    });
    hyprlangRejected = hasFailure "configType" (evaluate {
      settings.hyprland.enable = true;
      compositors.hyprland = hyprland // {
        configType = "hyprlang";
      };
    });
    missingHyprlandDefaultHarmless =
      failed (evaluate {
        withoutHyprland = true;
      }) == [ ];
    missingHyprlandRequestedExplained = hasFailure "wayland.windowManager.hyprland.enable" (evaluate {
      withoutHyprland = true;
      settings.hyprland.enable = true;
    });
    disabledAppNeedsNoCompositors =
      failed (evaluate {
        withoutHyprland = true;
        settings = {
          enable = false;
          hyprland.enable = true;
          mango.enable = true;
        };
      }) == [ ];
  };
  failures = builtins.attrNames (lib.filterAttrs (_: passed: !passed) checks);
in
assert lib.assertMsg (
  failures == [ ]
) "Layer-rule checks failed: ${lib.concatStringsSep ", " failures}";
{
  inherit checks lua mangoConfig;
  mangoConfigSource = enabled.config.xdg.configFile."mango/config.conf".source;
}
