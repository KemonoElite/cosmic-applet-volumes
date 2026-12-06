# Packaged the way nixpkgs packages cosmic-applets: libcosmicAppHook takes care of the libraries
# libcosmic/iced load at run time (wayland, xkbcommon, ...) and of the icon and theme search
# paths, and the justfile does the installing.
{
  lib,
  stdenv,
  rustPlatform,
  just,
  pkg-config,
  util-linuxMinimal, # `rev`, used by the justfile's icon install recipe
  libcosmicAppHook,
  glib, # GIO, for phones (MTP) and network shares through GVfs
}:

let
  cargoToml = (lib.importTOML ./Cargo.toml).package;
in
rustPlatform.buildRustPackage {
  pname = cargoToml.name;
  inherit (cargoToml) version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./clippy.toml
      ./justfile
      ./i18n.toml
      ./data
      ./i18n
      ./src
      ./tests
    ];
  };

  # Fetches the git dependencies (libcosmic and friends) at their locked revisions, so there is
  # no cargoHash to keep up to date. Fine for a flake of your own; it is not accepted for
  # packages inside nixpkgs.
  cargoLock = {
    lockFile = ./Cargo.lock;
    allowBuiltinFetchGit = true;
  };

  nativeBuildInputs = [
    just
    pkg-config
    util-linuxMinimal
    libcosmicAppHook
  ];

  buildInputs = [ glib ];

  dontUseJustBuild = true;
  dontUseJustCheck = true;

  justFlags = [
    "--set"
    "prefix"
    (placeholder "out")
    "--set"
    "target"
    "${stdenv.hostPlatform.rust.cargoShortTarget}/release"
  ];

  # Tests run as `nix flake check` rather than on every build.
  doCheck = false;

  meta = {
    description = "COSMIC panel applet to open, mount and safely remove drives, phones and network shares";
    longDescription = ''
      Unmaintained: no maintainer, no support, no warranty. Use at your own risk.
    '';
    license = lib.licenses.gpl3Only;
    mainProgram = cargoToml.name;
    platforms = lib.platforms.linux;
  };
}
