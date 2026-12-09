{
  description = "Herdr desktop app";

  inputs.self.submodules = true;
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c";
  inputs.herdr-core = {
    url = "git+https://github.com/FireSquid6/herdr-core?rev=2be5f408a5439d95f92d457a2fc6d58cf1b640a1&shallow=1&submodules=1";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      herdr-core,
    }:
    {
      packages = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          herdr-desktop =
            (pkgs.herdr-desktop.override {
              inherit (herdr-core.packages.${system}) herdr-core;
            }).overrideAttrs
              (old: {
                src = self;
                version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
                cargoHash = "sha256-zlM5znXgU3Ruoln0enbjw/yfXWXYncZbwUDlioDmZj8=";

                # The fork uses a shell builtin to check install directory writability.
                postPatch = old.postPatch + ''
                  substituteInPlace src/core_bin.rs \
                    --replace-fail 'Command::new("/bin/sh").args(["-c", "test -w' \
                                   'Command::new("${pkgs.runtimeShell}").args(["-c", "test -w'
                '';
              });
        }
      );
    };
}
