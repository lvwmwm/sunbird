{
  pkgs,
  fenix,
  crane,
}:

let
  apple = import ./apple.nix { inherit pkgs fenix crane; };
  members = import ./members.nix { inherit (pkgs) lib; };
  macos = [
    "phoenix-hook"
    "phoenix-sigs"
    "phoenix-runtime"
    "phoenix-runtime-desktop"
    "phoenix-ui-desktop"
    "phoenix-loader"
  ];
in
{
  ios-loader = apple.loader "ios" {
    name = "ios-loader";
    clippy = true;
  };

  ios-sim-loader = apple.loader "simulator" {
    name = "ios-sim-loader";
    profile = "dev-fast";
  };

  macos = apple.check {
    name = "macos";
    os = "macos";
    roots = macos ++ [ "sigscan" ];
    profile = "dev-fast";
    tests = true;
    cargoExtraArgs = "--locked ${members.flags macos}";
    loader = "dev-fast/libphoenix.dylib";
    buildPhaseCargoCommand = ''
      cargoWithProfile clippy $cargoExtraArgs -p sigscan --no-deps -- -D warnings
      cargoWithProfile test $cargoExtraArgs
      cargoWithProfile build --locked -p phoenix-loader
    '';
  };

  macos-x86_64-loader = apple.loader "macos-x86_64" { name = "macos-x86_64-loader"; };
}
