{
  config,
  lib,
  pkgs,
  options,
  ...
}:

let
  cfg = config.services.cookie-cutter;
  schema = import ./settings.nix { inherit lib; };
  toml = (pkgs.formats.toml { }).generate "cookie-cutter-config.nix.toml" (
    schema.toToml cfg.settings
  );
  hasHyprland = lib.hasAttrByPath [ "wayland" "windowManager" "hyprland" "enable" ] options;
  hasMango = lib.hasAttrByPath [ "wayland" "windowManager" "mango" "enable" ] options;
  hyprlandEnabled = hasHyprland && config.wayland.windowManager.hyprland.enable;
  mangoEnabled = hasMango && config.wayland.windowManager.mango.enable;
  hyprlandLua =
    lib.attrByPath [ "wayland" "windowManager" "hyprland" "configType" ] null config == "lua";
  fallbackPackage = pkgs.callPackage ./package.nix { };
in
{
  options.services.cookie-cutter = {
    enable = lib.mkEnableOption "Cookie Cutter X11 and Wayland screenshot daemon";
    package = lib.mkOption {
      type = lib.types.package;
      default = if pkgs ? cookie-cutter then pkgs.cookie-cutter else fallbackPackage;
      defaultText = lib.literalExpression "pkgs.cookie-cutter";
      description = "Cookie Cutter package used by the client and user service.";
    };
    autostart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Start the daemon with graphical-session.target. The compositor session must import DISPLAY or WAYLAND_DISPLAY, plus XDG_RUNTIME_DIR, into the systemd user manager.";
    };
    hyprland.enable = lib.mkEnableOption "Hyprland Lua layer rules for Cookie Cutter's normal and diagnostic editors";
    mango.enable = lib.mkEnableOption "MangoWC layer rules for Cookie Cutter's normal and diagnostic editors";
    settings = lib.mkOption {
      type = schema.settingsType;
      default = { };
      description = "Typed Cookie Cutter settings, emitted as canonical TOML.";
    };
  };

  config = lib.mkMerge [
    (lib.mkIf cfg.enable {
      assertions = schema.settingsAssertions cfg.settings ++ [
        {
          assertion = !cfg.hyprland.enable || hyprlandEnabled;
          message = "services.cookie-cutter.hyprland.enable requires the Home Manager Hyprland module and wayland.windowManager.hyprland.enable = true.";
        }
        {
          assertion = !cfg.hyprland.enable || hyprlandLua;
          message = "services.cookie-cutter.hyprland.enable requires a Home Manager version supporting wayland.windowManager.hyprland.configType = \"lua\".";
        }
        {
          assertion = !cfg.mango.enable || mangoEnabled;
          message = "services.cookie-cutter.mango.enable requires importing MangoWC's Home Manager module and setting wayland.windowManager.mango.enable = true.";
        }
      ];

      home.packages = [ cfg.package ];
      xdg.configFile."ing.ovenl.cookie_cutter/config.nix.toml".source = toml;

      systemd.user.services.${schema.service.name} = {
        Unit = {
          Description = schema.service.description;
          Documentation = schema.service.documentation;
          PartOf = schema.service.partOf;
          After = schema.service.after;
          ConditionEnvironment = schema.service.requiredEnvironment;
        };
        Service = schema.service.config cfg.package;
        Install.WantedBy = schema.service.wantedBy cfg.autostart;
      };
    })
    # Optional modules must be absent from the definition tree when not imported.
    (lib.optionalAttrs hasHyprland {
      wayland.windowManager.hyprland.extraConfig = lib.mkIf (
        cfg.enable && cfg.hyprland.enable && hyprlandEnabled && hyprlandLua
      ) (lib.mkAfter (builtins.readFile ./hyprland-layer-rules.lua));
    })
    (lib.optionalAttrs hasMango {
      wayland.windowManager.mango.extraConfig = lib.mkIf (
        cfg.enable && cfg.mango.enable && mangoEnabled
      ) (lib.mkAfter (builtins.readFile ./mango-layer-rules.conf));
    })
  ];
}
