{
  description = "Shōkai: a native database client, with a command line and an MCP server";

  inputs.nixpkgs.url = "https://channels.nixos.org/nixos-unstable/nixexprs.tar.xz";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: {
        shokai = pkgs.callPackage ./packaging/nix/package.nix { src = self; };
        # The command line and the MCP server, without the app's window.
        shokai-cli = pkgs.callPackage ./packaging/nix/package.nix {
          src = self;
          gui = false;
        };
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.shokai;
      });

      # `imports = [ shokai.nixosModules.default ];` then
      # `programs.shokai.enable = true;` puts `shokai` on every user's PATH.
      # On a machine with no display, `programs.shokai.gui = false;` installs
      # the command line and the MCP server alone.
      nixosModules.default =
        { config, lib, pkgs, ... }:
        let
          cfg = config.programs.shokai;
        in
        {
          options.programs.shokai = {
            enable = lib.mkEnableOption "Shōkai, its command line and MCP server";
            gui = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = "Whether to include the app's window. Without it, the build is faster and needs no graphics libraries.";
            };
            package = lib.mkOption {
              type = lib.types.package;
              default =
                self.packages.${pkgs.stdenv.hostPlatform.system}.${if cfg.gui then "shokai" else "shokai-cli"};
              defaultText = lib.literalExpression "shokai.packages.\${system}.\${if gui then \"shokai\" else \"shokai-cli\"}";
              description = "The Shōkai package to install.";
            };
          };
          config = lib.mkIf cfg.enable {
            environment.systemPackages = [ cfg.package ];
          };
        };

      overlays.default = final: _: {
        shokai = final.callPackage ./packaging/nix/package.nix { src = self; };
      };

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.shokai ];
          packages = [
            pkgs.clippy
            pkgs.rustfmt
          ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath self.packages.${pkgs.stdenv.hostPlatform.system}.shokai.runtimeLibs;
        };
      });
    };
}
