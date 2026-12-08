{
  description = "vyos-exporter — Prometheus exporter and NDJSON observation pipeline for VyOS routers";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.rust-overlay.url = "github:oxalica/rust-overlay";
  inputs.rust-overlay.inputs.nixpkgs.follows = "nixpkgs";

  outputs =
    { self, nixpkgs, rust-overlay }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
          rust = pkgs.rust-bin.stable."1.100.1".default;
          rustPlatform = pkgs.makeRustPlatform { cargo = rust; rustc = rust; };
          cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        in
        rec {
          default = vyos-exporter;
          vyos-exporter = rustPlatform.buildRustPackage {
            pname = "vyos-exporter";
            version = cargoToml.package.version;

            src = ./.;

            cargoLock.lockFile = ./Cargo.lock;

            # build.rs shells out to `git` for the revision but falls back to
            # "unknown" when it is absent, so the Nix sandbox needs no git.
            doCheck = true;

            meta = {
              description = cargoToml.package.description;
              license = pkgs.lib.licenses.mit;
              mainProgram = "vyos-exporter";
            };
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
          rust = pkgs.rust-bin.stable."1.100.1".default;
        in
        {
          default = pkgs.mkShell {
            name = "vyos-exporter";

            packages = with pkgs; [
              rust
              rust-analyzer
              cargo-deny
              curl
              opentelemetry-collector-contrib
              git
              bashInteractive
              coreutils
              findutils
              gnugrep
              gnused
              gawk
              gnutar
              gzip
              which
            ];

            RUST_BACKTRACE = "1";
            CARGO_TERM_COLOR = "always";

            shellHook = ''
              echo "vyos-exporter nix shell: $(rustc --version)"
            '';
          };
        }
      );
    };
}
