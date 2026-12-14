{
  description = "Pendulum: MIT-licensed Rust + Bevy native 16-bit time-travel ATB RPG engine";

  # Pinned by commit, so Renovate moves it with the workflows' pins on burrow.
  inputs.burrow.url = "git+https://github.com/FieldmouseWorks/burrow?ref=main&rev=395c0161a8d7505f95f88edd6136e7a8a9a68a7b";

  # `nix develop` for the tools, `nix flake check` for the gate: rustfmt,
  # clippy, workspace tests on rust-toolchain.toml's toolchain, secrets scan,
  # offline Markdown link checking, and the licence and source allowlist
  # (deny.toml) over the vendored dependency graph. The reborn-kit git
  # dependencies vendor without a hash: crane fetches each pinned commit
  # with builtins.fetchGit, so the gate stays offline once evaluated.
  outputs =
    { self, burrow }:
    burrow.lib.project {
      inherit self;
      rust = {
        nativeBuildInputs = pkgs: [ pkgs.pkg-config ];
        # The display tests also need a Vulkan adapter. Run them in the same
        # sandbox after the normal suite so they reuse the binaries Cargo built.
        # The oracle's opt-in recording check still requires private inputs.
        testInputs = pkgs: [
          (pkgs.makeSetupHook { name = "pendulum-software-vulkan"; } (
            pkgs.writeText "pendulum-software-vulkan.sh" ''
              pendulumDisplayTests() (
                unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
                XDG_RUNTIME_DIR=$(mktemp -d)
                export XDG_RUNTIME_DIR
                export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
                export VK_DRIVER_FILES="${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json"
                export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader ]}"
                test -r "$VK_DRIVER_FILES"
                cargoWithProfile test --locked --offline -p pendulum-readback -p pendulum-client \
                  --tests -- --ignored --test-threads=1
              )
              postCheckHooks+=(pendulumDisplayTests)
            ''
          ))
        ];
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
        pkgs.cargo-deny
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
        # cargo-deny reads `cargo metadata`, which needs every crate's
        # manifest: the vendored sources (registry and git) stand in for
        # the network, so the check runs offline in the sandbox.
        deny =
          let
            vendored = (burrow.inputs.crane.mkLib pkgs).vendorCargoDeps { src = self; };
          in
          pkgs.runCommand "deny"
            {
              nativeBuildInputs = [
                pkgs.cargo
                pkgs.cargo-deny
              ];
              passthru.testFiles = [ ];
            }
            ''
              export HOME=$TMPDIR CARGO_HOME=$TMPDIR/cargo
              mkdir -p $CARGO_HOME
              cp ${vendored}/config.toml $CARGO_HOME/config.toml
              cp -r ${self} $TMPDIR/src
              chmod -R u+w $TMPDIR/src
              cd $TMPDIR/src
              cargo deny --offline --frozen check licenses sources
              touch $out
            '';
      };
    };
}
