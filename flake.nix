{
  description = "Cookie Cutter — local-only X11 and Wayland screenshot capture and annotation";

  inputs = {
    crane.url = "github:ipetkov/crane";
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-security.url = "github:NixOS/nixpkgs/98ba05085ffa8871c2bd1dccebabe27600e98e45";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      crane,
      nixpkgs,
      nixpkgs-security,
      home-manager,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      overlay = final: _prev: {
        cookie-cutter = final.callPackage ./nix/package.nix {
          appRevision = self.shortRev or self.dirtyShortRev or "Local build";
          craneLib = crane.mkLib final;
        };
      };
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ overlay ];
        };
    in
    {
      overlays.default = overlay;

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          cookie-cutter = pkgs.cookie-cutter;
          default = pkgs.cookie-cutter;
        }
      );

      apps = forAllSystems (
        system:
        let
          package = self.packages.${system}.cookie-cutter;
        in
        {
          cookie-cutter = {
            type = "app";
            program = "${package}/bin/cookie-cutter";
            meta.description = "Control the Cookie Cutter daemon";
          };
          cookie-cutterd = {
            type = "app";
            program = "${package}/libexec/cookie-cutter/cookie-cutterd";
            meta.description = "Run the Cookie Cutter per-user daemon";
          };
          cookie-cutter-settings = {
            type = "app";
            program = "${package}/bin/cookie-cutter-settings";
            meta.description = "Configure Cookie Cutter";
          };
          default = self.apps.${system}.cookie-cutter;
        }
      );

      nixosModules = {
        cookie-cutter = import ./nix/nixos.nix;
        default = self.nixosModules.cookie-cutter;
      };

      homeManagerModules = {
        cookie-cutter = import ./nix/home-manager.nix;
        default = self.homeManagerModules.cookie-cutter;
      };

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          patchedNix = nixpkgs-security.legacyPackages.${system}.nixVersions.nix_2_34;
          package = pkgs.cookie-cutter;
          schema = import ./nix/settings.nix { lib = nixpkgs.lib; };
          leafCount =
            value:
            if builtins.isAttrs value then
              nixpkgs.lib.foldl' (total: child: total + leafCount child) 0 (builtins.attrValues value)
            else
              1;
          representative = {
            globalShortcuts.capture = [ "Ctrl+Shift+F8" ];
            capture = {
              dimAmount = 0.4;
              includeCursor = true;
              captureTimeoutMs = 2300;
              preferredBackend = "ext-image-copy";
              includeRollingPin = true;
              selectAllScreensByDefault = false;
              easyWindowSelection = false;
              easyWindowSectionSelection = false;
            };
            profiles = {
              "1".pencil.width = 7.0;
              "9".arrow.headStyle = "circle";
              "1".highlight.cornerRadius = 8.0;
              "9".blurHighlight.radius = 18.0;
            };
            editor = {
              toolbarLayout = "compact";
              shortcuts = {
                region = [ "R" ];
                select = [ "V" ];
                qr = [ "Q" ];
                pencil = [ ];
                brush = [ "B" ];
                rectangle = [ "U" ];
                ellipse = [ "O" ];
                star = [ "Shift+S" ];
                heart = [ "Shift+H" ];
                polygon = [ "N" ];
                triangle = [ "Shift+T" ];
                diamond = [ "D" ];
                hexagon = [ "G" ];
                arrow = [ "A" ];
                step = [ "S" ];
                text = [ "T" ];
                highlight = [ "I" ];
                blur_highlight = [ "K" ];
                blur = [ "L" ];
                pixelate = [ "X" ];
                smart_censor = [ "C" ];
                strong_blur = [ "H" ];
                strong_pixelate = [ "J" ];
                eraser = [ "E" ];
                copy = [
                  "Enter"
                  "Ctrl+Enter"
                ];
                save = [ "Ctrl+Alt+F12" ];
                save_as = [ "Ctrl+Shift+S" ];
                pin = [ "Ctrl+P" ];
                close = [ "Esc" ];
                copy_selection = [ "Ctrl+C" ];
                paste = [ "Ctrl+V" ];
                cut = [ "Ctrl+X" ];
                duplicate = [ "Ctrl+D" ];
                select_all = [ "Ctrl+A" ];
                invert_selection = [ "Ctrl+I" ];
                delete = [
                  "Delete"
                  "Backspace"
                ];
                undo = [ "Ctrl+Z" ];
                redo = [
                  "Ctrl+Shift+Z"
                  "Ctrl+Y"
                ];
                move_left = [ "Left" ];
                move_right = [ "Right" ];
                move_up = [ "Up" ];
                move_down = [ "Down" ];
                move_left_fast = [ "Shift+Left" ];
                move_right_fast = [ "Shift+Right" ];
                move_up_fast = [ "Shift+Up" ];
                move_down_fast = [ "Shift+Down" ];
                move_left_faster = [ "Ctrl+Left" ];
                move_right_faster = [ "Ctrl+Right" ];
                move_up_faster = [ "Ctrl+Up" ];
                move_down_faster = [ "Ctrl+Down" ];
                profile0 = [
                  "0"
                  "Backtick"
                ];
                profile1 = [ "1" ];
                profile2 = [ "2" ];
                profile3 = [ "3" ];
                profile4 = [ "4" ];
                profile5 = [ "5" ];
                profile6 = [ "6" ];
                profile7 = [ "7" ];
                profile8 = [ "8" ];
                profile9 = [ "9" ];
                qr_previous = [ "Left" ];
                qr_next = [ "Right" ];
                qr_exit = [ "Esc" ];
              };
              regionColors = [ ];
              selectionColors = [
                "#ff0000"
                "#00ff0080"
                "#0000ff"
              ];
              selectionAnimationSpeed = 48.0;
              targetHighlightColor = "#0099ff";
              targetTransitionMs = 0;
              targetTransitionEasing = "ease-out";
              handleSize = 11.0;
              hitSlop = 7.0;
              minimumRegionSize = 4.0;
              undoLimit = 750;
              showCopy = false;
              showSave = false;
              showSaveAs = false;
              showPin = false;
              separateRegionActions = false;
              paddingOutlineColor = "#12345680";
              paddingBackgroundColor = "#abcdef30";
              stepCounterStart = 42;
              defaultTool = "highlight";
              disabledTools = [
                "qr"
                "pencil"
                "star"
                "highlight"
                "blur-highlight"
              ];
            };
            save = {
              directory = "xdg-download:Cookie Cutter/Parity";
              filename = "Parity_{date}_{time}.PNG";
              createDirectory = false;
              fileMode = "0640";
            };
            pantry = {
              enable = true;
              shelf = "main";
              command = "/custom/bin/pantry";
            };
            rollingPin = {
              enable = false;
              command = "/custom/bin/rolling-pin";
            };
            notifications = {
              enable = false;
              timeoutMs = 7500;
              copy = {
                enable = true;
                title = "";
                body = "Copied: {message}";
                timeoutMs = 1000;
              };
              save = {
                enable = false;
                title = "Saved: {action}";
                body = "";
                timeoutMs = 2000;
              };
            };
            limits = {
              easySectionSelectionTimeoutMs = 500;
              maximumEasySectionSelectionWindows = 32;
              maximumEasySectionSelectionSections = 256;
              maximumCaptureMegapixels = 192;
              maximumExportMegapixels = 256;
              maximumImageDimension = 120000;
              maximumImageMemoryMiB = 2048;
              maximumSceneObjects = 25000;
              maximumTextBytes = 131072;
            };
            tools = {
              qr.color = "#12ab3480";
              pencil = {
                width = 4.0;
                color = "#10203040";
                opacity = 0.85;
                smoothing = 0.5;
                cap = "square";
              };
              brush = {
                size = 22.0;
                hardness = 0.6;
                color = "#203040";
                opacity = 0.8;
              };
              rectangle = {
                shape = "star";
                sides = 7.0;
                strokeColor = "#304050";
                strokeWidth = 0.0;
                strokeOpacity = 0.7;
                fillColor = "#40506070";
                fillOpacity = 0.2;
                cornerRadius = 11.0;
              };
              ellipse = {
                shape = "rectangle";
                sides = 6.0;
                strokeColor = "#506070";
                strokeWidth = 5.0;
                strokeOpacity = 0.65;
                fillColor = "#60708090";
                fillOpacity = 0.25;
                cornerRadius = 13.0;
              };
              arrow = {
                endStrokeWidth = 12.0;
                endColor = "#20a060";
                endOpacity = 0.4;
                endHeadSize = 30.0;
                startHeadStyle = "circle";
                color = "#708090";
                strokeWidth = 6.0;
                opacity = 0.75;
                headSize = 18.0;
                headStyle = "open";
              };
              step = {
                diameter = 32.0;
                fillColor = "#8090a0";
                textColor = "#f0f0f0";
              };
              text = {
                verticalAlignment = "bottom";
                fontFamily = "Noto Sans";
                fontSize = 26.0;
                alignment = "center";
                weight = "bold";
                color = "#90a0b0";
                opacity = 0.9;
              };
              highlight = {
                opacity = 0.65;
                cornerRadius = 20.0;
              };
              blurHighlight = {
                radius = 21.0;
                cornerRadius = 18.0;
              };
              blur.radius = 14.0;
              pixelate.blockSize = 13.0;
              strongBlur = {
                radius = 15.0;
              };
              strongPixelate = {
                blockSize = 16.0;
              };
              eraser = {
                width = 20.0;
                hardness = 0.55;
              };
            };
          };
          nixos = nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              self.nixosModules.cookie-cutter
              {
                nixpkgs.overlays = [
                  overlay
                  (_final: _prev: { nix = patchedNix; })
                ];
                nix.package = patchedNix;
                boot.isContainer = true;
                system.stateVersion = "26.05";
                services.cookie-cutter = {
                  enable = true;
                  settings = representative;
                };
              }
            ];
          };
          home = home-manager.lib.homeManagerConfiguration {
            inherit pkgs;
            modules = [
              self.homeManagerModules.cookie-cutter
              {
                home.username = "cookie-cutter-check";
                home.homeDirectory = "/home/cookie-cutter-check";
                home.stateVersion = "26.05";
                services.cookie-cutter = {
                  enable = true;
                  settings = representative;
                };
              }
            ];
          };
          coexist = nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              self.nixosModules.default
              home-manager.nixosModules.home-manager
              {
                nixpkgs.overlays = [
                  overlay
                  (_final: _prev: { nix = patchedNix; })
                ];
                nix.package = patchedNix;
                boot.isContainer = true;
                system.stateVersion = "26.05";
                users.users.cookie-cutter-check.isNormalUser = true;
                services.cookie-cutter = {
                  enable = true;
                  settings.capture.dimAmount = 0.44;
                };
                home-manager.useGlobalPkgs = true;
                home-manager.useUserPackages = true;
                home-manager.users.cookie-cutter-check = {
                  imports = [ self.homeManagerModules.default ];
                  home.username = "cookie-cutter-check";
                  home.homeDirectory = "/home/cookie-cutter-check";
                  home.stateVersion = "26.05";
                  services.cookie-cutter = {
                    enable = true;
                    settings.rollingPin.command = "/custom/bin/rolling-pin";
                    settings.pantry.enable = true;
                  };
                };
              }
            ];
          };
          nixosConfig = nixos.config.environment.etc."xdg/ing.ovenl.cookie_cutter/config.nix.toml".source;
          homeConfig = home.config.xdg.configFile."ing.ovenl.cookie_cutter/config.nix.toml".source;
          nixosService = nixos.config.systemd.user.services.${schema.service.name};
          homeService = home.config.systemd.user.services.${schema.service.name};
          renderedRepresentative = schema.toToml representative;
          coexistSystemSettings = schema.toToml coexist.config.services.cookie-cutter.settings;
          coexistHomeSettings = schema.toToml coexist.config.home-manager.users.cookie-cutter-check.services.cookie-cutter.settings;
          interfaceEvaluates =
            assert self.packages.${system}.default.drvPath == self.packages.${system}.cookie-cutter.drvPath;
            assert self.apps.${system}.default.program == "${package}/bin/cookie-cutter";
            assert self.apps.${system}.cookie-cutter.program == self.apps.${system}.default.program;
            assert schema.service.name == "ing.ovenl.cookie_cutter";
            assert !(nixosService.environment ? PATH);
            assert toString homeService.Service.RuntimeDirectory == "ing.ovenl.cookie_cutter";
            assert leafCount renderedRepresentative == 182;
            assert renderedRepresentative.editor.toolbar_layout == "compact";
            assert renderedRepresentative.global_shortcuts.capture == [ "Ctrl+Shift+F8" ];
            assert renderedRepresentative.capture.include_rolling_pin;
            assert renderedRepresentative.rolling_pin == {
              enable = false;
              command = "/custom/bin/rolling-pin";
            };
            assert !(builtins.hasAttr "pin" schema.settingsOptions);
            assert !(builtins.hasAttr "includeOwnPins" (schema.settingsOptions.capture.type.getSubOptions [ ]));
            assert renderedRepresentative.editor.separate_region_actions == false;
            assert schema.toToml nixos.config.services.cookie-cutter.settings == renderedRepresentative;
            assert schema.toToml home.config.services.cookie-cutter.settings == renderedRepresentative;
            assert toString nixosService.serviceConfig.ExecStart == toString homeService.Service.ExecStart;
            assert toString nixosService.serviceConfig.ExecReload == toString homeService.Service.ExecReload;
            assert
              toString nixosService.serviceConfig.RuntimeDirectory
              == toString homeService.Service.RuntimeDirectory;
            assert nixosService.serviceConfig.RuntimeDirectoryMode == homeService.Service.RuntimeDirectoryMode;
            assert nixosService.serviceConfig.UMask == homeService.Service.UMask;
            assert nixosService.serviceConfig.ProtectSystem == homeService.Service.ProtectSystem;
            assert nixosService.serviceConfig.NoNewPrivileges;
            assert homeService.Service.NoNewPrivileges;
            assert
              nixosService.serviceConfig.RestrictAddressFamilies == [
                "AF_UNIX"
                "AF_NETLINK"
              ];
            assert
              homeService.Service.RestrictAddressFamilies == [
                "AF_UNIX"
                "AF_NETLINK"
              ];
            assert nixosService.unitConfig.ConditionEnvironment == [
              "|WAYLAND_DISPLAY"
              "|DISPLAY"
              "XDG_RUNTIME_DIR"
            ];
            assert nixosService.unitConfig.ConditionEnvironment == homeService.Unit.ConditionEnvironment;
            assert nixosService.wantedBy == homeService.Install.WantedBy;
            assert
              coexistSystemSettings == {
                schema_version = 1;
                capture.dim_amount = 0.44;
              };
            assert
              coexistHomeSettings == {
                schema_version = 1;
                rolling_pin.command = "/custom/bin/rolling-pin";
                pantry.enable = true;
              };
            assert builtins.hasAttr schema.service.name coexist.config.systemd.user.services;
            assert builtins.hasAttr schema.service.name
              coexist.config.home-manager.users.cookie-cutter-check.systemd.user.services;
            true;
        in
        {
          inherit package;

          service-unit =
            pkgs.runCommand "cookie-cutter-service-unit"
              {
                nativeBuildInputs = [
                  pkgs.systemd
                  pkgs.gnugrep
                ];
              }
              ''
                unit=${package}/lib/systemd/user/ing.ovenl.cookie_cutter.service
                export XDG_RUNTIME_DIR="$TMPDIR/user-runtime"
                mkdir -m 700 "$XDG_RUNTIME_DIR"
                export SYSTEMD_UNIT_PATH="${pkgs.systemd}/example/systemd/user"
                systemd-analyze --user --man=no verify "$unit"
                grep -Fx 'ExecStart=${package}/libexec/cookie-cutter/cookie-cutterd' "$unit"
                grep -Fx 'RuntimeDirectory=ing.ovenl.cookie_cutter' "$unit"
                grep -Fx 'NoNewPrivileges=yes' "$unit"
                grep -Fx 'ProtectSystem=full' "$unit"
                grep -Fx 'RestrictAddressFamilies=AF_UNIX AF_NETLINK' "$unit"
                grep -Fx 'ConditionEnvironment=|WAYLAND_DISPLAY' "$unit"
                grep -Fx 'ConditionEnvironment=|DISPLAY' "$unit"
                grep -Fx 'ConditionEnvironment=XDG_RUNTIME_DIR' "$unit"
                touch "$out"
              '';

          config-example =
            pkgs.runCommand "cookie-cutter-config-example" { nativeBuildInputs = [ package ]; }
              ''
                cookie-cutter config check --file ${./examples/config.example.toml}
                touch "$out"
              '';

          package-smoke =
            pkgs.runCommand "cookie-cutter-package-smoke"
              {
                nativeBuildInputs = [ package ];
              }
              ''
                cookie-cutter --version
                cookie-cutter --help
                cookie-cutter-settings --version
                test -f ${package}/libexec/cookie-cutter/libcookie_cutter_gui.so
                test -x ${package}/bin/cookie-cutter-settings
                test -x ${package}/libexec/cookie-cutter/cookie-cutterd
                test -x ${package}/libexec/cookie-cutter/cookie-cutter-editor
                test ! -e ${package}/bin/cookie-cutterd
                test ! -e ${package}/bin/cookie-cutter-editor
                test ! -e ${package}/bin/cookie-cutter-egui-editor
                test "$(find ${package}/bin -mindepth 1 -maxdepth 1 ! -name '.*' | wc -l)" -eq 2
                test -r ${package}/share/man/man1/cookie-cutter.1.gz
                test -r ${package}/share/man/man1/cookie-cutterd.1.gz
                test -r ${package}/share/bash-completion/completions/cookie-cutter
                test -r ${package}/lib/systemd/user/ing.ovenl.cookie_cutter.service
                test -r ${package}/share/applications/ing.ovenl.cookie_cutter.settings.desktop
                test -r ${package}/share/icons/hicolor/512x512/apps/ing.ovenl.cookie_cutter.png
                extension=${package}/share/gnome-shell/extensions/ing.ovenl.cookie_cutter
                test -s "$extension/extension.js"
                cmp ${./gnome/extension/metadata.json} "$extension/metadata.json"
                touch "$out"
              '';

          module-parity =
            pkgs.runCommand "cookie-cutter-module-parity" { nativeBuildInputs = [ package ]; }
              ''
                cookie-cutter config check --file ${nixosConfig} --print > nixos.toml
                cookie-cutter config check --file ${homeConfig} --print > home.toml
                cmp nixos.toml home.toml
                touch "$out"
              '';

          module-interface =
            assert interfaceEvaluates;
            pkgs.runCommand "cookie-cutter-module-interface" { } ''
              touch "$out"
            '';

          nixos-module = nixos.config.system.build.toplevel;
          home-manager-module = home.activationPackage;
        }
      );
    };
}
