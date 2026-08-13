{
  description = "HackPanel simulator: a USB/IP device you can write a real driver against";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];

      forAllSystems = f:
        nixpkgs.lib.genAttrs systems (system:
          let
            pkgs = nixpkgs.legacyPackages.${system};
            isLinux = pkgs.stdenv.hostPlatform.isLinux;
            # wgpu dlopens its backends, and winit dlopens the Wayland/X11
            # client libraries, so these have to be on the runtime library path
            # and not just present at link time.
            runtimeLibs = nixpkgs.lib.optionals isLinux (with pkgs; [
              vulkan-loader
              libGL
              libxkbcommon
              wayland
              xorg.libX11
              xorg.libXcursor
              xorg.libXi
              xorg.libXrandr
            ]);
          in
          f { inherit pkgs isLinux runtimeLibs; });
    in
    {
      packages = forAllSystems ({ pkgs, isLinux, runtimeLibs }: rec {
        hackpanel-sim = pkgs.rustPlatform.buildRustPackage {
          pname = "hackpanel-sim";
          version = "0.1.0";
          src = ./.;
          # Building from the lockfile means there is no vendor hash to keep in
          # sync every time a dependency moves.
          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [ pkgs.makeWrapper ]
            ++ pkgs.lib.optional isLinux pkgs.pkg-config;
          buildInputs = runtimeLibs;

          postInstall = pkgs.lib.optionalString isLinux ''
            wrapProgram $out/bin/hackpanel-sim \
              --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs}
          '';

          meta = {
            description = "Simulates a Hack Club HackPanel and exports it over USB/IP";
            mainProgram = "hackpanel-sim";
            license = pkgs.lib.licenses.mit;
            platforms = systems;
          };
        };

        default = hackpanel-sim;
      });

      devShells = forAllSystems ({ pkgs, isLinux, runtimeLibs }: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer
          ]
          ++ runtimeLibs
          ++ pkgs.lib.optionals isLinux [
            pkgs.pkg-config
            # `usbip list/attach/detach`. The vhci-hcd module itself comes from
            # the running kernel, so `sudo modprobe vhci-hcd` still applies.
            pkgs.linuxPackages.usbip
          ];

          env = pkgs.lib.optionalAttrs isLinux {
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
          };

          shellHook = ''
            echo "hackpanel-sim dev shell"
            echo "  cargo test --workspace     run the test suite"
            echo "  cargo run                  open the simulator"
            echo "  cargo run --bin hpctl demo drive it from a host program"
          '';
        };
      });

      formatter = forAllSystems ({ pkgs, ... }: pkgs.nixpkgs-fmt);
    };
}
