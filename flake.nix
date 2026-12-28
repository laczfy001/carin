{
  description = "Carin – two-pane graphical file manager";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      lib = nixpkgs.lib;
      each = lib.genAttrs [ "x86_64-linux" "aarch64-linux" ];
      build = pkgs: pkgs.rustPlatform.buildRustPackage {
        pname = "carin";
        version = (lib.importTOML ./Cargo.toml).package.version;
        src = lib.cleanSource ./.;
        cargoLock.lockFile = ./Cargo.lock;

        # A glib adja a glib-compile-resources programot, a wrapGAppsHook4 a témákat és ikonokat.
        nativeBuildInputs = with pkgs; [ pkg-config glib wrapGAppsHook4 ];
        buildInputs = with pkgs; [ gtk4 gtksourceview5 librsvg adwaita-icon-theme shared-mime-info ];

        # A ki- és betömörítéshez a bsdtar kell.
        nativeCheckInputs = [ pkgs.libarchive ];
        preFixup = ''
          gappsWrapperArgs+=(--prefix PATH : ${lib.makeBinPath [ pkgs.libarchive ]})
        '';

        postInstall = ''
          BIN= PREFIX=$out sh ./install.sh
        '';

        meta = {
          description = "Two-pane graphical file manager with tabs, previews and network drives";
          license = lib.licenses.gpl3Only;
          mainProgram = "carin";
          platforms = lib.platforms.linux;
        };
      };
    in
    {
      packages = each (system: rec {
        carin = build nixpkgs.legacyPackages.${system};
        default = carin;
      });

      devShells = each (system:
        let pkgs = nixpkgs.legacyPackages.${system}; in {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.carin ];
            packages = with pkgs; [ clippy rustfmt ];
          };
        });

      # programs.carin.enable = true; a kukához és a hálózathoz szükséges szolgáltatásokat is bekapcsolja.
      nixosModules.default = { config, lib, pkgs, ... }: {
        options.programs.carin.enable = lib.mkEnableOption "Carin file manager";
        config = lib.mkIf config.programs.carin.enable {
          environment.systemPackages = [ self.packages.${pkgs.stdenv.hostPlatform.system}.carin ];
          services.gvfs.enable = lib.mkDefault true;
          services.gnome.gnome-keyring.enable = lib.mkDefault true;
        };
      };
    };
}
