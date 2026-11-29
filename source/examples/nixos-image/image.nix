let
  nixpkgs = fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/f3a73bcf5d1c5b75a66cf35a48957e30d41d647a.tar.gz";
    sha256 = "1w9mxci1wr015v8cgmqibwwb6nx9lqpi51jimkl61fylhbn7snx9";
  };
  nixos = import "${nixpkgs}/nixos" {
    system = "x86_64-linux";
    configuration = { modulesPath, ... }: {
      imports = [
        "${modulesPath}/virtualisation/google-compute-image.nix"
        ./configuration.nix
      ];
    };
  };
in
nixos.config.system.build.googleComputeImage
