{
  description = "Pendulum: MIT-licensed Rust + Bevy native 16-bit time-travel ATB RPG engine";

  # Pinned by commit, so Renovate moves it with the workflows' pins on burrow.
  inputs.burrow.url = "git+https://github.com/FieldmouseWorks/burrow?ref=main&rev=a873cce7b3800439304ad89612ac7eb2e3cbdca1";

  # `nix develop` for the tools, `nix flake check` for the gate: rustfmt,
  # clippy, workspace tests on rust-toolchain.toml's toolchain, secrets scan,
  # and offline Markdown link checking.
  outputs =
    { self, burrow }:
    burrow.lib.project {
      inherit self;
      rust = {
        nativeBuildInputs = pkgs: [ pkgs.pkg-config ];
        buildInputs = pkgs: [
          pkgs.alsa-lib
          pkgs.libxkbcommon
          pkgs.udev
          pkgs.vulkan-loader
          pkgs.wayland
        ];
      };
      packages = pkgs: [
        pkgs.lychee
        pkgs.mold
      ];
      checks = pkgs: {
        links = pkgs.runCommand "links" { nativeBuildInputs = [ pkgs.lychee ]; } ''
          export SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt
          cd ${self}
          lychee --offline --no-progress --include-fragments \
            --root-dir "$PWD" \
            './**/*.md'
          touch $out
        '';
      };
    };
}
