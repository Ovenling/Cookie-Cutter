{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.cookie-cutter;
  schema = import ./settings.nix { inherit lib; };
  toml = (pkgs.formats.toml { }).generate "cookie-cutter-config.nix.toml" (
    schema.toToml cfg.settings
  );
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
      description = "Start the per-user daemon with graphical-session.target. The compositor session must import DISPLAY or WAYLAND_DISPLAY, plus XDG_RUNTIME_DIR, into the systemd user manager.";
    };
    settings = lib.mkOption {
      type = schema.settingsType;
      default = { };
      description = "Typed Cookie Cutter settings, emitted as canonical TOML.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = schema.settingsAssertions cfg.settings;

    environment.systemPackages = [ cfg.package ];
    environment.etc."xdg/ing.ovenl.cookie_cutter/config.nix.toml".source = toml;

    systemd.user.services.${schema.service.name} = {
      # Resolve configured tools such as pantry and rolling-pin in the user's session.
      enableDefaultPath = false;
      description = schema.service.description;
      documentation = schema.service.documentation;
      partOf = schema.service.partOf;
      after = schema.service.after;
      unitConfig.ConditionEnvironment = schema.service.requiredEnvironment;
      wantedBy = schema.service.wantedBy cfg.autostart;
      serviceConfig = schema.service.config cfg.package;
    };
  };
}
