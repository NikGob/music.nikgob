{
  description = "music.nikgob: desktop music player and headless daemon (nikgobd)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  # Fast prebuilt installs on NixOS (no Rust compilation from scratch):
  #
  # 1. Flake input in configuration.nix / flake.nix (recommended, zero compilation):
  #    inputs.music-nikgob.url = "github:NikGob/music.nikgob";
  #    # Packages:
  #    #   inputs.music-nikgob.packages.x86_64-linux.default    (prebuilt desktop binary from GitHub Releases)
  #    #   inputs.music-nikgob.packages.x86_64-linux.nikgob-bin (alias for prebuilt desktop binary)
  #    #   inputs.music-nikgob.packages.x86_64-linux.nikgob     (build desktop player from source)
  #    #   inputs.music-nikgob.packages.x86_64-linux.nikgobd    (headless daemon)
  #    #   inputs.music-nikgob.packages.aarch64-linux.nikgobd   (ARM64 daemon)
  #    # Or import `inputs.music-nikgob.nixosModules.default` and set:
  #    #   programs.music-nikgob.enable = true;
  #
  # 2. Prebuilt release archive (~30 MB, zero compilation):
  #    Download music.nikgob-<version>-nixos-x86_64.tar.gz from GitHub Releases
  #    and run ./install.sh. It fetches standard nixpkgs runtime libraries from
  #    cache.nixos.org and imports only the prebuilt music.nikgob store path.
  #
  # 3. Direct profile install:
  #    nix profile add github:NikGob/music.nikgob

  outputs =
    { self, nixpkgs }:
    let
      license = {
        spdxId = "PolyForm-Strict-1.0.0";
        fullName = "PolyForm Strict License 1.0.0";
        url = "https://polyformproject.org/licenses/strict/1.0.0";
        free = false;
        redistributable = false;
      };

      version = (nixpkgs.lib.importTOML ./Cargo.toml).workspace.package.version;
      binMeta = builtins.fromJSON (builtins.readFile ./packaging/nix/bin.json);

      cargoLock = {
        lockFile = ./Cargo.lock;
        # One per git repository: the egui and winit forks, fastframe.
        outputHashes = {
          "ecolor-0.36.1" = "sha256-jF+5LjNkGAvdlwstYPVMIj0KKnnxHqpbcjC2ZgsUmoo=";
          "fastframe-audio-0.4.1" = "sha256-2X9gzgirQc3AwsszGQqkUbggGKEE41uW9EEChegM8VM=";
        };
      };

      mkPkgs =
        system:
        import nixpkgs {
          inherit system;
          # The player is not free software (PolyForm Strict), so nixpkgs would
          # refuse to build it; allow only this repo's packages.
          config.allowUnfreePredicate =
            p:
            builtins.elem (nixpkgs.lib.getName p) [
              "music.nikgob"
              "nikgobd"
            ];
        };

      mkSrc =
        lib:
        lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [
            ./Cargo.toml
            ./Cargo.lock
            ./LICENSE.md
            ./assets/brand
            ./assets/fonts
            ./assets/icons
            ./assets/logos
            ./crates
            (lib.fileset.difference ./packaging ./packaging/nix)
            ./vendor
          ];
        };

      # Linked by the binary: the sign-in window's GTK and WebKitGTK (and the
      # file dialogs' GTK), ALSA under cpal, libwayland-client under winit,
      # OpenSSL under native-tls.
      desktopLinked =
        pkgs: with pkgs; [
          alsa-lib
          cairo
          gdk-pixbuf
          glib
          gtk3
          libsoup_3
          openssl
          pango
          wayland
          webkitgtk_4_1
        ];

      # Opened with dlopen at run time, so nothing records them: OpenGL and
      # EGL under glutin, xkbcommon and the X11 libraries under winit. They
      # go on the binary's RUNPATH rather than LD_LIBRARY_PATH, so the
      # programs the player runs (ffmpeg, curl, xdg-open) do not inherit
      # them.
      desktopDlopened =
        pkgs: with pkgs; [
          libGL
          libx11
          libxcursor
          libxi
          libxkbcommon
          libxrandr
          libxrender
          wayland
        ];

      mkDesktop =
        system:
        let
          pkgs = mkPkgs system;
          inherit (pkgs) lib;
          linked = desktopLinked pkgs;
          dlopened = desktopDlopened pkgs;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "music.nikgob";
          inherit version cargoLock;
          src = mkSrc lib;

          cargoBuildFlags = [
            "-p"
            "nikgob"
          ];
          # `cargo test --workspace` runs the tests; some of them want a
          # display, a session bus or the network, none of which the sandbox
          # has.
          doCheck = false;

          nativeBuildInputs = with pkgs; [
            cmake
            pkg-config
            wrapGAppsHook3
          ];
          buildInputs =
            linked
            ++ (with pkgs; [
              # WebKitGTK's TLS, and the schemas GTK's file chooser reads.
              glib-networking
              gsettings-desktop-schemas
            ]);

          postInstall = ''
            install -Dm644 LICENSE.md $out/share/licenses/music.nikgob/LICENSE.md
            install -Dm644 packaging/music.nikgob.desktop $out/share/applications/music.nikgob.desktop
            for size in 64 128 256 512; do
              install -Dm644 packaging/icons/music.nikgob-$size.png \
                $out/share/icons/hicolor/''${size}x''${size}/apps/music.nikgob.png
            done
          '';

          postFixup = ''
            patchelf --add-rpath ${lib.makeLibraryPath dlopened} $out/bin/.nikgob-wrapped
          '';

          passthru = {
            inherit dlopened;
          };

          meta = {
            description = "Desktop music player: a local library with streaming services, lyrics and recommendations";
            homepage = "https://github.com/NikGob/music.nikgob";
            inherit license;
            mainProgram = "nikgob";
            platforms = [ system ];
          };
        };

      mkDesktopBin =
        system:
        let
          pkgs = mkPkgs system;
          inherit (pkgs) lib;
          linked = desktopLinked pkgs;
          dlopened = desktopDlopened pkgs;
        in
        pkgs.stdenv.mkDerivation {
          pname = "music.nikgob";
          version = binMeta.version;

          src = pkgs.fetchurl {
            url = "https://github.com/NikGob/music.nikgob/releases/download/v${binMeta.version}/music.nikgob-${binMeta.version}-linux-x86_64.tar.gz";
            hash = binMeta.${system}.hash;
          };

          nativeBuildInputs = with pkgs; [
            autoPatchelfHook
            wrapGAppsHook3
          ];
          buildInputs =
            linked
            ++ (with pkgs; [
              stdenv.cc.cc.lib
              glib-networking
              gsettings-desktop-schemas
            ]);

          appendRunpaths = [
            (lib.makeLibraryPath dlopened)
          ];

          dontConfigure = true;
          dontBuild = true;
          dontStrip = true;

          installPhase = ''
            runHook preInstall
            install -Dm755 nikgob $out/bin/nikgob
            install -Dm644 LICENSE.md $out/share/licenses/music.nikgob/LICENSE.md
            install -Dm644 music.nikgob.desktop $out/share/applications/music.nikgob.desktop
            install -Dm644 music.nikgob.png $out/share/icons/hicolor/256x256/apps/music.nikgob.png
            runHook postInstall
          '';

          passthru = {
            inherit dlopened;
          };

          meta = {
            description = "Desktop music player: a local library with streaming services, lyrics and recommendations (prebuilt release binary)";
            homepage = "https://github.com/NikGob/music.nikgob";
            inherit license;
            mainProgram = "nikgob";
            platforms = [ system ];
            sourceProvenance = with lib.sourceTypes; [ binaryNativeCode ];
          };
        };

      mkDaemon =
        system:
        let
          pkgs = mkPkgs system;
          inherit (pkgs) lib;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "nikgobd";
          inherit version cargoLock;
          src = mkSrc lib;

          cargoBuildFlags = [
            "-p"
            "nikgobd"
          ];
          doCheck = false;

          nativeBuildInputs = with pkgs; [
            cmake
            pkg-config
          ];
          buildInputs = with pkgs; [
            alsa-lib
          ];

          postInstall = ''
            install -Dm644 LICENSE.md $out/share/licenses/nikgobd/LICENSE.md
            install -Dm644 packaging/linux/nikgobd.toml $out/share/nikgobd/nikgobd.toml
            install -Dm644 packaging/linux/nikgobd-server.toml $out/share/nikgobd/nikgobd-server.toml
            install -Dm644 packaging/linux/nikgobd.service $out/share/nikgobd/nikgobd.service
            install -Dm644 packaging/linux/nikgobd-system.service $out/share/nikgobd/nikgobd-system.service
          '';

          meta = {
            description = "Headless music.nikgob daemon for Linux servers, homelabs, and Raspberry Pi";
            homepage = "https://github.com/NikGob/music.nikgob";
            inherit license;
            mainProgram = "nikgobd";
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      x86Pkgs = mkPkgs "x86_64-linux";
      desktopX86 = mkDesktop "x86_64-linux";
      desktopBinX86 = mkDesktopBin "x86_64-linux";
      daemonX86 = mkDaemon "x86_64-linux";
      daemonArm64 = mkDaemon "aarch64-linux";
    in
    {
      packages = {
        x86_64-linux = {
          default = desktopBinX86;
          nikgob-bin = desktopBinX86;
          nikgob = desktopX86;
          nikgobd = daemonX86;
        };
        aarch64-linux = {
          default = daemonArm64;
          nikgobd = daemonArm64;
        };
      };

      overlays.default =
        _final: prev:
        let
          system = prev.stdenv.hostPlatform.system;
          pkgsSet = self.packages.${system} or { };
        in
        nixpkgs.lib.optionalAttrs (pkgsSet ? nikgob-bin) {
          music-nikgob = pkgsSet.nikgob-bin;
          music-nikgob-bin = pkgsSet.nikgob-bin;
        }
        // nixpkgs.lib.optionalAttrs (pkgsSet ? nikgob) {
          music-nikgob-src = pkgsSet.nikgob;
        }
        // nixpkgs.lib.optionalAttrs (pkgsSet ? nikgobd) {
          nikgobd = pkgsSet.nikgobd;
        };

      nixosModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.programs.music-nikgob;
          system = pkgs.stdenv.hostPlatform.system;
        in
        {
          options.programs.music-nikgob = {
            enable = lib.mkEnableOption "music.nikgob desktop music player";
            package = lib.mkOption {
              type = lib.types.package;
              default =
                self.packages.${system}.nikgob-bin
                  or (throw "programs.music-nikgob desktop package is only available on x86_64-linux (for aarch64-linux servers, use packages.aarch64-linux.nikgobd)");
              defaultText = lib.literalExpression "inputs.music-nikgob.packages.\${system}.nikgob-bin";
              description = "The music.nikgob package to install (defaults to prebuilt release binary; use .nikgob to build from source).";
            };
          };

          config = lib.mkIf cfg.enable {
            environment.systemPackages = [ cfg.package ];
          };
        };

      devShells.x86_64-linux = {
        default = x86Pkgs.mkShell {
          inputsFrom = [ desktopX86 ];
          packages = with x86Pkgs; [
            cargo
            clippy
            rust-analyzer
            rustc
            rustfmt
          ];
          LD_LIBRARY_PATH = x86Pkgs.lib.makeLibraryPath desktopX86.passthru.dlopened;
          # What the wrapper sets for the installed binary: GTK's schemas and
          # WebKitGTK's TLS module.
          shellHook = ''
            export XDG_DATA_DIRS=${x86Pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${x86Pkgs.gsettings-desktop-schemas.name}:${x86Pkgs.gtk3}/share/gsettings-schemas/${x86Pkgs.gtk3.name}''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}
            export GIO_EXTRA_MODULES=${x86Pkgs.glib-networking}/lib/gio/modules''${GIO_EXTRA_MODULES:+:$GIO_EXTRA_MODULES}
          '';
        };
        nikgobd = x86Pkgs.mkShell {
          inputsFrom = [ daemonX86 ];
          packages = with x86Pkgs; [
            cargo
            clippy
            rust-analyzer
            rustc
            rustfmt
          ];
        };
      };
    };
}
