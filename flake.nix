{
  description = "Shōkai: a native database client, with a command line and an MCP server";

  inputs.nixpkgs.url = "https://channels.nixos.org/nixos-unstable/nixexprs.tar.xz";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      shokai = self.packages.${system}.shokai;
      toolchain = shokai.toolchain;
    in
    {
      packages.${system} = {
        shokai = pkgs.callPackage ./packaging/nix/package.nix { src = self; };
        blood = toolchain.blood;
        default = shokai;
      };

      # `imports = [ shokai.nixosModules.default ];` then
      # `programs.shokai.enable = true;` puts `shokai` on every user's PATH.
      nixosModules.default =
        { config, lib, ... }:
        let
          cfg = config.programs.shokai;
        in
        {
          options.programs.shokai = {
            enable = lib.mkEnableOption "Shōkai, its command line and MCP server";
            package = lib.mkOption {
              type = lib.types.package;
              default = shokai;
              defaultText = lib.literalExpression "shokai.packages.\${system}.shokai";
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

      devShells.${system}.default = pkgs.mkShell {
        packages = [
          toolchain.blood
          pkgs.lld_22
          pkgs.llvm_22
          # A private display to try the app on.
          pkgs.xvfb-run
          pkgs.xdotool
          pkgs.imagemagick
        ];
        hardeningDisable = [ "all" ];
        BLOOD_CC = "${toolchain.cc}/bin/clang";
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (toolchain.libs ++ [ pkgs.vulkan-loader ]);
      };
    };
}
