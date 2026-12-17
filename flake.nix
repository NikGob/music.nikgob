{
  description = "music.nikgob: desktop music player and headless daemon (nikgobd)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  # Fast prebuilt installs on NixOS (no Rust compilation from scratch):
  #
  # 1. Prebuilt release archive (~30 MB, zero compilation):
  #    Download music.nikgob-<version>-nixos-x86_64.tar.gz from GitHub Releases
  #    and run ./install.sh. It fetches standard nixpkgs runtime libraries from
  #    cache.nixos.org and imports only the prebuilt music.nikgob store path.
  #
  # 2. Flake input in configuration.nix / flake.nix:
  #    inputs.music-nikgob.url = "github:NikGob/music.nikgob";
  #    # Tip: do NOT set `inputs.music-nikgob.inputs.nixpkgs.follows = "nixpkgs"`
  #    # when using a binary cache (Cachix), because overriding nixpkgs changes
  #    # the derivation hashes and forces a local rebuild from scratch.
  #    # Packages:
  #    #   inputs.music-nikgob.packages.x86_64-linux.default  (desktop player)
  #    #   inputs.music-nikgob.packages.x86_64-linux.nikgobd  (headless daemon)
  #    #   inputs.music-nikgob.packages.aarch64-linux.nikgobd (ARM64 daemon)
  #
  # 3. Optional Cachix binary cache (when configured for the repo):
  #    cachix use <cache-name>
  #    nix profile install github:NikGob/music.nikgob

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
            ./packaging
            ./vendor
          ];
        };

      mkDesktop =
        system:
        let
          pkgs = mkPkgs system;
          inherit (pkgs) lib;
          # Linked by the binary: the sign-in window's GTK and WebKitGTK (and the
          # file dialogs' GTK), ALSA under cpal, libwayland-client under winit,
          # OpenSSL under native-tls.
          linked = with pkgs; [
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
          dlopened = with pkgs; [
            libGL
            libx11
            libxcursor
            libxi
            libxkbcommon
            libxrandr
            wayland
          ];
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
      daemonX86 = mkDaemon "x86_64-linux";
      daemonArm64 = mkDaemon "aarch64-linux";
    in
    {
      packages = {
        x86_64-linux = {
          default = desktopX86;
          nikgob = desktopX86;
          nikgobd = daemonX86;
        };
        aarch64-linux = {
          default = daemonArm64;
          nikgobd = daemonArm64;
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
