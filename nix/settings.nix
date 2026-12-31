{ lib }:

let
  inherit (lib) mkOption types;
  between = min: max: types.addCheck types.number (value: value >= min && value <= max);
  setting =
    type: applicationDefault:
    mkOption {
      type = types.nullOr type;
      default = null;
      description = "Inherits the lower configuration layer when unset. Application default: ${builtins.toJSON applicationDefault}.";
    };
  described =
    description: option: option // { description = description + " " + option.description; };
  color = types.strMatching "^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$";
  opacity = between 0.0 1.0;
  xdgDirectory = types.addCheck types.str (
    value:
    let
      parsed = builtins.match "^(xdg-pictures|xdg-documents|xdg-download|xdg-desktop):(.*)$" value;
      suffix = if parsed == null then "" else builtins.elemAt parsed 1;
      components = lib.splitString "/" suffix;
      unsafeCharacters = [
        "\\"
        "$"
        "`"
        "~"
      ];
    in
    parsed != null
    && suffix != ""
    && !(lib.hasPrefix "/" suffix)
    && lib.all (component: component != "" && component != "." && component != "..") components
    && !(lib.any (character: lib.hasInfix character suffix) unsafeCharacters)
  );
  pngFilename = types.addCheck types.str (
    value:
    let
      withoutKnownPlaceholders = lib.replaceStrings [ "{date}" "{time}" ] [ "" "" ] value;
      unsafeCharacters = [
        "/"
        "\\"
        "$"
        "`"
      ];
    in
    value != ""
    && builtins.stringLength value <= 255
    && value != "."
    && value != ".."
    && lib.hasSuffix ".png" (lib.toLower value)
    && !(lib.any (character: lib.hasInfix character value) unsafeCharacters)
    && !(lib.hasInfix "{" withoutKnownPlaceholders)
    && !(lib.hasInfix "}" withoutKnownPlaceholders)
  );
  fontFamily = types.addCheck types.str (
    value: builtins.stringLength value <= 512 && builtins.match "^[[:space:]]*$" value == null
  );
  notificationTemplate =
    maximumLength: allowEmpty:
    types.addCheck types.str (
      value:
      let
        withoutKnownPlaceholders = lib.replaceStrings [ "{action}" "{message}" ] [ "" "" ] value;
      in
      (allowEmpty || builtins.match "^[[:space:]]*$" value == null)
      && builtins.stringLength value <= maximumLength
      && !(lib.hasInfix "{" withoutKnownPlaceholders)
      && !(lib.hasInfix "}" withoutKnownPlaceholders)
    );
  notificationActionOptions = defaultTitle: defaultBody: {
    enable = setting types.bool true;
    title = setting (notificationTemplate 256 true) defaultTitle;
    body = setting (notificationTemplate 4096 true) defaultBody;
    timeoutMs = setting (types.ints.between 0 60000) 3000;
  };

  shortcutDefaults = {
    region = [ "R" ];
    select = [ "V" ];
    qr = [ "Q" ];
    pencil = [ "P" ];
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
    save = [ "Ctrl+S" ];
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

  settingsOptions = {
    globalShortcuts = mkOption {
      default = { };
      type = types.submodule {
        options.capture = described "Global screenshot shortcuts on X11 or Wayland compositors with xx-hotkey-v1. An empty list disables the inherited bindings." (
          setting (types.listOf types.str) [ ]
        );
      };
    };
    capture = mkOption {
      default = { };
      type = types.submodule {
        options = {
          dimAmount = setting opacity 0.35;
          includeCursor = setting types.bool false;
          captureTimeoutMs = setting (types.ints.between 100 30000) 1500;
          preferredBackend = setting (types.enum [
            "auto"
            "ext-image-copy"
            "wlr-screencopy"
            "portal"
          ]) "auto";
          includeRollingPin = described "Include Rolling Pin images in screenshots. Otherwise an enabled Rolling Pin integration hides them during capture." (
            setting types.bool false
          );
          selectAllScreensByDefault = described "Include all screens until explicit regions exist. Disable to require a region before exporting desktop captures." (
            setting types.bool true
          );
          easyWindowSelection = described "Enable whole-window hover/click targets independently of section targets." (
            setting types.bool true
          );
          easyWindowSectionSelection = described "Discover and suggest window sections from captured pixels. Disabling this skips section analysis and its pixel handoff." (
            setting types.bool true
          );
        };
      };
    };

    editor = mkOption {
      default = { };
      type = types.submodule {
        options = {
          shortcuts = mkOption {
            default = { };
            description = "In-editor shortcuts. Null inherits the lower layer or built-in defaults; an empty list unbinds an action.";
            type = types.submodule {
              options = lib.mapAttrs (
                _action: defaults:
                described "Use Ctrl, Alt, Shift, and Super with a named key or character. Conflicting shortcuts in the same editor context are rejected." (
                  setting (types.listOf types.str) defaults
                )
              ) shortcutDefaults;
            };
          };
          regionColors =
            described
              "Repeating static region border colors. One color is solid; an empty list hides the outline. Segments are four logical pixels long."
              (
                setting (types.listOf color) [
                  "#ffffff"
                  "#000000"
                ]
              );
          selectionColors =
            described
              "Repeating border colors for selected objects and regions. One color is solid; an empty list hides the outline."
              (
                setting (types.listOf color) [
                  "#ffffff"
                  "#000000"
                ]
              );
          selectionAnimationSpeed = described "Selected border motion in logical pixels per second. Zero disables motion; solid or hidden borders do not animate." (
            setting (between 0.0 10000.0) 24.0
          );
          targetHighlightColor = described "Solid window/section highlight color. The dark contrast outline remains." (
            setting color "#ffbf47"
          );
          targetTransitionEasing =
            described
              "Hover transition timing curve: smoothstep preserves the original motion; the default cubic ease-out starts quickly and settles gently, ease-in starts slowly, ease-in-out softens both ends, and linear moves at constant speed."
              (
                setting (types.enum [
                  "smoothstep"
                  "linear"
                  "ease-in"
                  "ease-out"
                  "ease-in-out"
                ]) "ease-out"
              );
          targetTransitionMs = described "Transition duration between hover targets in milliseconds. Zero makes transitions immediate." (
            setting (types.ints.between 0 60000) 220
          );
          handleSize = setting (between 1.0 128.0) 9.0;
          hitSlop = setting (between 0.0 128.0) 6.0;
          minimumRegionSize = setting (between 1.0 4096.0) 3.0;
          undoLimit = setting (types.ints.between 1 10000) 500;
          showCopy = described "Show the Copy action in the editor toolbar. Keyboard shortcuts remain available." (
            setting types.bool true
          );
          showSave = described "Show the Save action in the editor toolbar. Keyboard shortcuts remain available." (
            setting types.bool true
          );
          showSaveAs = described "Show Save As in the editor toolbar or Save menu. Ctrl+Shift+S remains available." (
            setting types.bool true
          );
          showPin = described "Show the Pin action in the editor toolbar. Keyboard shortcuts remain available." (
            setting types.bool true
          );
          separateRegionActions = described "Allow separate Save, Pin, and Pantry actions when multiple independent explicit region groups exist." (
            setting types.bool true
          );
          paddingOutlineColor = described "Outline color and opacity of the padding guide around capture regions." (
            setting color "#00cde6"
          );
          paddingBackgroundColor = described "Background color and opacity of the padding guide around capture regions." (
            setting color "#00bedc30"
          );
          stepCounterStart = setting (types.ints.between 0 9223372036854775807) 1;
          disabledTools =
            described
              "Hide individual tools and disable their shortcuts. Empty categories disappear and single-tool categories become direct buttons. Region and Select are always available."
              (
                setting (types.listOf (
                  types.enum [
                    "qr"
                    "pencil"
                    "brush"
                    "rectangle"
                    "star"
                    "heart"
                    "polygon"
                    "triangle"
                    "diamond"
                    "hexagon"
                    "ellipse"
                    "arrow"
                    "step"
                    "text"
                    "highlight"
                    "blur-highlight"
                    "blur"
                    "smart-censor"
                    "pixelate"
                    "strong-blur"
                    "strong-pixelate"
                    "eraser"
                  ]
                )) [ ]
              );
          toolbarLayout = setting (types.enum [ "spacious" "compact" ]) "spacious";
          defaultTool = setting (types.enum [
            "region"
            "pointer"
            "qr"
            "pencil"
            "brush"
            "rectangle"
            "ellipse"
            "arrow"
            "step"
            "text"
            "highlight"
            "blur-highlight"
            "blur"
            "smart-censor"
            "pixelate"
            "strong-blur"
            "strong-pixelate"
            "eraser"
          ]) "region";
        };
      };
    };

    save = mkOption {
      default = { };
      type = types.submodule {
        options = {
          directory = described "Safe XDG directory; {year}, {month}, and {day} expand to the UTC save date." (
            setting xdgDirectory "xdg-pictures:Screenshots/{year}/{month}/{day}"
          );
          filename = setting pngFilename "Screenshot_{date}_{time}.png";
          createDirectory = setting types.bool true;
          fileMode = setting (types.strMatching "^0[0246][0246][0246]$") "0600";
        };
      };
    };

    pantry = mkOption {
      default = { };
      type = types.submodule {
        options = {
          enable = described "Show Send to Pantry actions for screenshots and decoded QR text." (
            setting types.bool false
          );
          shelf = described "Target shelf name. Omit to let Pantry select its default shelf." (
            setting (types.strMatching ".*[^[:space:]].*") null
          );
          command = described "Pantry executable name or path, invoked directly without a shell or additional arguments." (
            setting (types.strMatching ".*[^[:space:]].*") "pantry"
          );
        };
      };
    };

    rollingPin = mkOption {
      default = { };
      type = types.submodule {
        options = {
          enable = described "Enable editor Pin actions and exclusion of Rolling Pin images during screenshot capture. Install Rolling Pin separately." (
            setting types.bool false
          );
          command = described "Rolling Pin executable name or path, invoked directly without a shell or additional arguments." (
            setting (types.strMatching ".*[^[:space:]].*") "rolling-pin"
          );
        };
      };
    };

    notifications = mkOption {
      default = { };
      type = types.submodule {
        options = {
          enable = setting types.bool false;
          timeoutMs = setting (types.ints.between 0 60000) 3000;
          copy = mkOption {
            default = { };
            type = types.submodule {
              options = notificationActionOptions "Image copied" "The image was copied to the clipboard.";
            };
          };
          save = mkOption {
            default = { };
            type = types.submodule {
              options = notificationActionOptions "Image saved" "The image was saved successfully.";
            };
          };
        };
      };
    };

    limits = mkOption {
      default = { };
      type = types.submodule {
        options = {
          easySectionSelectionTimeoutMs = setting (types.ints.between 1 30000) 1000;
          maximumEasySectionSelectionWindows = setting (types.ints.between 1 4096) 64;
          maximumEasySectionSelectionSections = setting (types.ints.between 1 16384) 1024;
          maximumCaptureMegapixels = setting (types.ints.between 1 16384) 128;
          maximumExportMegapixels = setting (types.ints.between 1 16384) 128;
          maximumImageDimension = setting (types.ints.between 1 1000000) 65535;
          maximumImageMemoryMiB = setting (types.ints.between 1 1048576) 1024;
          maximumSceneObjects = setting (types.ints.between 1 1000000) 10000;
          maximumTextBytes = setting (types.ints.between 1 16777216) 65536;
        };
      };
    };

    profiles = mkOption {
      default = { };
      description = "Overrides for numbered tool profiles 1 through 9. Each inherits its built-in preset; tools configures the separate default profile. Session edits are discarded when the overlay closes.";
      type = types.addCheck (types.attrsOf settingsOptions.tools.type) (
        profiles:
        builtins.all (
          key:
          builtins.elem key [
            "1"
            "2"
            "3"
            "4"
            "5"
            "6"
            "7"
            "8"
            "9"
          ]
        ) (builtins.attrNames profiles)
      );
    };

    tools = mkOption {
      default = { };
      type = types.submodule {
        options = {
          qr = mkOption {
            default = { };
            type = types.submodule {
              options.color = described "Color and opacity of QR scan outlines and selected code markers." (
                setting color "#34d8ea"
              );
            };
          };
          pencil = mkOption {
            default = { };
            type = types.submodule {
              options = {
                width = setting (between 0.25 512.0) 3.0;
                color = setting color "#ff3b30";
                opacity = setting opacity 1.0;
                smoothing = setting opacity 0.25;
                cap = setting (types.enum [
                  "round"
                  "square"
                ]) "round";
              };
            };
          };
          brush = mkOption {
            default = { };
            type = types.submodule {
              options = {
                size = setting (between 0.25 1024.0) 16.0;
                hardness = setting opacity 0.75;
                color = setting color "#ff3b30";
                opacity = setting opacity 1.0;
              };
            };
          };
          rectangle = mkOption {
            default = { };
            type = types.submodule {
              options = {
                shape = setting (types.enum [
                  "rectangle"
                  "star"
                  "heart"
                  "polygon"
                  "triangle"
                  "diamond"
                  "hexagon"
                ]) "rectangle";
                sides = setting (between 3.0 32.0) 5.0;
                strokeColor = setting color "#ff3b30";
                strokeWidth = setting (between 0.0 512.0) 3.0;
                strokeOpacity = setting opacity 1.0;
                fillColor = setting color "#ff3b30";
                fillOpacity = setting opacity 0.0;
                cornerRadius = setting (between 0.0 4096.0) 0.0;
              };
            };
          };
          ellipse = mkOption {
            default = { };
            type = types.submodule {
              options = {
                shape = setting (types.enum [
                  "rectangle"
                  "star"
                  "heart"
                  "polygon"
                  "triangle"
                  "diamond"
                  "hexagon"
                ]) "rectangle";
                sides = setting (between 3.0 32.0) 5.0;
                strokeColor = setting color "#ff3b30";
                strokeWidth = setting (between 0.0 512.0) 3.0;
                strokeOpacity = setting opacity 1.0;
                fillColor = setting color "#ff3b30";
                fillOpacity = setting opacity 0.0;
                cornerRadius = setting (between 0.0 4096.0) 0.0;
              };
            };
          };
          arrow = mkOption {
            default = { };
            type = types.submodule {
              options = {
                color = setting color "#ff3b30";
                strokeWidth = setting (between 0.0 512.0) 4.0;
                endStrokeWidth = setting (between 0.0 512.0) 4.0;
                endColor = setting (types.nullOr color) null;
                endOpacity = setting (types.nullOr opacity) null;
                endHeadSize = setting (types.nullOr (between 1.0 2048.0)) null;
                startHeadStyle = setting (types.enum [
                  "none"
                  "filled"
                  "open"
                  "circle"
                  "diamond"
                  "bar"
                ]) "none";
                opacity = setting opacity 1.0;
                headSize = setting (between 1.0 2048.0) 14.0;
                headStyle = setting (types.enum [
                  "filled"
                  "open"
                  "none"
                  "circle"
                  "diamond"
                  "bar"
                ]) "filled";
              };
            };
          };
          step = mkOption {
            default = { };
            type = types.submodule {
              options = {
                diameter = setting (between 4.0 2048.0) 28.0;
                fillColor = setting color "#ff3b30";
                textColor = setting color "#ffffff";
              };
            };
          };
          text = mkOption {
            default = { };
            type = types.submodule {
              options = {
                verticalAlignment = setting (types.enum [
                  "top"
                  "middle"
                  "bottom"
                ]) "top";
                fontFamily = setting fontFamily "sans-serif";
                fontSize = setting (between 1.0 2048.0) 24.0;
                alignment = setting (types.enum [
                  "left"
                  "center"
                  "right"
                ]) "left";
                weight = setting (types.enum [
                  "light"
                  "normal"
                  "medium"
                  "semibold"
                  "bold"
                  "black"
                ]) "normal";
                color = setting color "#ff3b30";
                opacity = setting opacity 1.0;
              };
            };
          };
          highlight = mkOption {
            default = { };
            type = types.submodule {
              options = {
                opacity = setting opacity 0.6;
                cornerRadius = setting (between 0.0 4096.0) 16.0;
              };
            };
          };
          blurHighlight = mkOption {
            default = { };
            type = types.submodule {
              options = {
                radius = setting (between 0.5 1024.0) 12.0;
                cornerRadius = setting (between 0.0 4096.0) 16.0;
              };
            };
          };
          blur = mkOption {
            default = { };
            type = types.submodule { options.radius = setting (between 0.5 1024.0) 12.0; };
          };
          pixelate = mkOption {
            default = { };
            type = types.submodule { options.blockSize = setting (between 1.0 1024.0) 12.0; };
          };
          strongBlur = mkOption {
            default = { };
            type = types.submodule {
              options = {
                radius = setting (between 0.5 1024.0) 12.0;
              };
            };
          };
          strongPixelate = mkOption {
            default = { };
            type = types.submodule {
              options = {
                blockSize = setting (between 1.0 1024.0) 12.0;
              };
            };
          };
          eraser = mkOption {
            default = { };
            type = types.submodule {
              options = {
                width = setting (between 0.25 1024.0) 18.0;
                hardness = setting opacity 1.0;
              };
            };
          };
        };
      };
    };
  };

  settingsType = types.submodule { options = settingsOptions; };

  settingsAssertions = _settings: [ ];

  stripNulls =
    value:
    if builtins.isAttrs value then
      lib.filterAttrs (_name: child: child != null && child != { }) (
        lib.mapAttrs (_name: child: stripNulls child) value
      )
    else
      value;

  service = {
    name = "ing.ovenl.cookie_cutter";
    description = "Cookie Cutter X11 and Wayland screenshot daemon";
    documentation = [ "man:cookie-cutterd(1)" ];
    partOf = [ "graphical-session.target" ];
    after = [ "graphical-session.target" ];
    requiredEnvironment = [
      "|WAYLAND_DISPLAY"
      "|DISPLAY"
      "XDG_RUNTIME_DIR"
    ];
    wantedBy = autostart: lib.optionals autostart [ "graphical-session.target" ];
    config = package: {
      Type = "notify";
      ExecStart = "${package}/libexec/cookie-cutter/cookie-cutterd";
      ExecReload = "${package}/bin/cookie-cutter reload";
      Restart = "on-failure";
      RestartSec = 1;
      RuntimeDirectory = "ing.ovenl.cookie_cutter";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      NoNewPrivileges = true;
      PrivateTmp = true;
      ProtectSystem = "full";
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectKernelLogs = true;
      ProtectControlGroups = true;
      RestrictSUIDSGID = true;
      RestrictAddressFamilies = [
        "AF_UNIX"
        "AF_NETLINK"
      ];
      LockPersonality = true;
      LimitCORE = 0;
    };
  };

  toToml =
    settings:
    stripNulls {
      schema_version = 1;
      global_shortcuts.capture = settings.globalShortcuts.capture;
      capture = {
        dim_amount = settings.capture.dimAmount;
        include_cursor = settings.capture.includeCursor;
        capture_timeout_ms = settings.capture.captureTimeoutMs;
        preferred_backend = settings.capture.preferredBackend;
        include_rolling_pin = settings.capture.includeRollingPin;
        select_all_screens_by_default = settings.capture.selectAllScreensByDefault;
        easy_window_selection = settings.capture.easyWindowSelection;
        easy_window_section_selection = settings.capture.easyWindowSectionSelection;
      };
      editor = {
        shortcuts = settings.editor.shortcuts;
        region_colors = settings.editor.regionColors;
        selection_colors = settings.editor.selectionColors;
        selection_animation_speed = settings.editor.selectionAnimationSpeed;
        target_highlight_color = settings.editor.targetHighlightColor;
        target_transition_ms = settings.editor.targetTransitionMs;
        target_transition_easing = settings.editor.targetTransitionEasing;
        handle_size = settings.editor.handleSize;
        hit_slop = settings.editor.hitSlop;
        minimum_region_size = settings.editor.minimumRegionSize;
        undo_limit = settings.editor.undoLimit;
        show_copy = settings.editor.showCopy;
        show_save = settings.editor.showSave;
        show_save_as = settings.editor.showSaveAs;
        show_pin = settings.editor.showPin;
        separate_region_actions = settings.editor.separateRegionActions;
        padding_outline_color = settings.editor.paddingOutlineColor;
        padding_background_color = settings.editor.paddingBackgroundColor;
        step_counter_start = settings.editor.stepCounterStart;
        toolbar_layout = settings.editor.toolbarLayout;
        default_tool = settings.editor.defaultTool;
        disabled_tools = settings.editor.disabledTools;
      };
      save = {
        directory = settings.save.directory;
        filename = settings.save.filename;
        create_directory = settings.save.createDirectory;
        file_mode = settings.save.fileMode;
      };
      pantry = {
        inherit (settings.pantry) enable shelf command;
      };
      rolling_pin = {
        inherit (settings.rollingPin) enable command;
      };
      notifications = {
        enabled = settings.notifications.enable;
        timeout_ms = settings.notifications.timeoutMs;
        copy = {
          enabled = settings.notifications.copy.enable;
          title = settings.notifications.copy.title;
          body = settings.notifications.copy.body;
          timeout_ms = settings.notifications.copy.timeoutMs;
        };
        save = {
          enabled = settings.notifications.save.enable;
          title = settings.notifications.save.title;
          body = settings.notifications.save.body;
          timeout_ms = settings.notifications.save.timeoutMs;
        };
      };
      limits = {
        easy_section_selection_timeout_ms = settings.limits.easySectionSelectionTimeoutMs;
        maximum_easy_section_selection_windows = settings.limits.maximumEasySectionSelectionWindows;
        maximum_easy_section_selection_sections = settings.limits.maximumEasySectionSelectionSections;
        maximum_capture_megapixels = settings.limits.maximumCaptureMegapixels;
        maximum_export_megapixels = settings.limits.maximumExportMegapixels;
        maximum_image_dimension = settings.limits.maximumImageDimension;
        maximum_image_memory_mib = settings.limits.maximumImageMemoryMiB;
        maximum_scene_objects = settings.limits.maximumSceneObjects;
        maximum_text_bytes = settings.limits.maximumTextBytes;
      };
      profiles = lib.mapAttrs (
        _: tools:
        (toToml (
          settings
          // {
            tools = lib.recursiveUpdate (lib.mapAttrsRecursive (_: _: null) settings.tools) tools;
            profiles = { };
          }
        )).tools or { }
      ) (settings.profiles or { });
      tools = {
        qr.color = settings.tools.qr.color;
        pencil = {
          width = settings.tools.pencil.width;
          color = settings.tools.pencil.color;
          opacity = settings.tools.pencil.opacity;
          smoothing = settings.tools.pencil.smoothing;
          cap = settings.tools.pencil.cap;
        };
        brush = {
          size = settings.tools.brush.size;
          hardness = settings.tools.brush.hardness;
          color = settings.tools.brush.color;
          opacity = settings.tools.brush.opacity;
        };
        rectangle = {
          stroke_color = settings.tools.rectangle.strokeColor;
          shape = settings.tools.rectangle.shape;
          sides = settings.tools.rectangle.sides;
          stroke_width = settings.tools.rectangle.strokeWidth;
          stroke_opacity = settings.tools.rectangle.strokeOpacity;
          fill_color = settings.tools.rectangle.fillColor;
          fill_opacity = settings.tools.rectangle.fillOpacity;
          corner_radius = settings.tools.rectangle.cornerRadius;
        };
        ellipse = {
          stroke_color = settings.tools.ellipse.strokeColor;
          shape = settings.tools.ellipse.shape;
          sides = settings.tools.ellipse.sides;
          stroke_width = settings.tools.ellipse.strokeWidth;
          stroke_opacity = settings.tools.ellipse.strokeOpacity;
          fill_color = settings.tools.ellipse.fillColor;
          fill_opacity = settings.tools.ellipse.fillOpacity;
          corner_radius = settings.tools.ellipse.cornerRadius;
        };
        arrow = {
          color = settings.tools.arrow.color;
          stroke_width = settings.tools.arrow.strokeWidth;
          end_stroke_width = settings.tools.arrow.endStrokeWidth;
          end_color = settings.tools.arrow.endColor;
          end_opacity = settings.tools.arrow.endOpacity;
          end_head_size = settings.tools.arrow.endHeadSize;
          start_head_style = settings.tools.arrow.startHeadStyle;
          opacity = settings.tools.arrow.opacity;
          head_size = settings.tools.arrow.headSize;
          head_style = settings.tools.arrow.headStyle;
        };
        step = {
          diameter = settings.tools.step.diameter;
          fill_color = settings.tools.step.fillColor;
          text_color = settings.tools.step.textColor;
        };
        text = {
          vertical_alignment = settings.tools.text.verticalAlignment;
          font_family = settings.tools.text.fontFamily;
          font_size = settings.tools.text.fontSize;
          alignment = settings.tools.text.alignment;
          weight = settings.tools.text.weight;
          color = settings.tools.text.color;
          opacity = settings.tools.text.opacity;
        };
        highlight = {
          opacity = settings.tools.highlight.opacity;
          corner_radius = settings.tools.highlight.cornerRadius;
        };
        blur_highlight = {
          radius = settings.tools.blurHighlight.radius;
          corner_radius = settings.tools.blurHighlight.cornerRadius;
        };
        blur.radius = settings.tools.blur.radius;
        pixelate.block_size = settings.tools.pixelate.blockSize;
        strong_blur = {
          radius = settings.tools.strongBlur.radius;
        };
        strong_pixelate = {
          block_size = settings.tools.strongPixelate.blockSize;
        };
        eraser = {
          width = settings.tools.eraser.width;
          hardness = settings.tools.eraser.hardness;
        };
      };
    };
in
{
  inherit
    settingsAssertions
    settingsOptions
    settingsType
    service
    toToml
    ;
}
