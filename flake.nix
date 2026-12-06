{
  description = "Volumes: a COSMIC panel applet for drives, phones and network shares";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      lib = nixpkgs.lib;

      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      package = pkgs: pkgs.callPackage ./package.nix { };
    in
    {
      packages = forAllSystems (pkgs: rec {
        cosmic-applet-volumes = package pkgs;
        default = cosmic-applet-volumes;
      });

      # Adds `pkgs.cosmic-applet-volumes`, e.g. for
      #   environment.systemPackages = [ pkgs.cosmic-applet-volumes ];
      overlays.default = final: _prev: {
        cosmic-applet-volumes = package final;
      };

      # NixOS module: installs the applet and turns on the two services it relies on: UDisks2
      # (disks) and GVfs (phones over MTP and Samba, NFS and SFTP shares: its nixpkgs package is
      # built with libmtp, samba and libnfs and hard-codes the path to openssh's ssh, and the
      # module brings the libmtp udev rules, FUSE and the GIO modules).
      # services.desktopManager.cosmic already enables both as a side effect of enabling gvfs;
      # this makes the dependency explicit.
      #   imports = [ inputs.volumes.nixosModules.default ];
      #   programs.cosmic-applet-volumes.enable = true;
      nixosModules.default =
        { config, lib, pkgs, ... }:
        {
          options.programs.cosmic-applet-volumes.enable =
            lib.mkEnableOption "the Volumes COSMIC panel applet, and the UDisks2 and GVfs services it talks to (disks; phones and network shares)";

          config = lib.mkIf config.programs.cosmic-applet-volumes.enable {
            environment.systemPackages = [ (package pkgs) ];
            services.udisks2.enable = lib.mkDefault true;
            services.gvfs.enable = lib.mkDefault true;
          };
        };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          # libcosmicAppHook also sets the linker flags for the dlopen'd libraries in the shell.
          nativeBuildInputs = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
            just
            pkg-config
            util-linuxMinimal
            libcosmicAppHook
            dbus # dbus-daemon, for tests/e2e.rs
          ];
          buildInputs = [ pkgs.glib ];
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });

      # Unit tests plus the end-to-end test against a fake UDisks2 on a private D-Bus.
      checks = forAllSystems (pkgs: {
        tests = (package pkgs).overrideAttrs (old: {
          doCheck = true;
          nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [ pkgs.dbus ];
        });
      });
    };
}
