{
  description = "Herdr desktop app";

  inputs.self.submodules = true;
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c";
  inputs.herdr-core = {
    url = "git+https://github.com/FireSquid6/herdr-core?rev=664dcd47396e9a7d614f03fc9305c56c6efca1a3&shallow=1&submodules=1";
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
                cargoHash = "sha256-TsFZCwTYYSanyuSCIwO5N+5FwvrDhcLNxT7E0AkFsss=";

                buildInputs = old.buildInputs ++ [ pkgs.aws-lc ];

                # Follow the moved settings page and test scratch-directory helpers.
                postPatch =
                  builtins.replaceStrings
                    [
                      "defaults/frame/settings/main.js"
                      "A build from source: it updates with git, not here."
                      "mod_files.rs,mods.rs"
                      "mods/render_tests.rs"
                    ]
                    [
                      "defaults/frame/settings/pages/updates.js"
                      "This build updates with git."
                      "main.rs"
                      "programs.rs"
                    ]
                    old.postPatch
                  + ''
                    substituteInPlace src/core_bin.rs \
                      --replace-fail 'Command::new("/bin/sh").args(["-c", "test -w' \
                                     'Command::new("${pkgs.runtimeShell}").args(["-c", "test -w'
                  '';
              });
        }
      );
    };
}
