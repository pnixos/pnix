{
  lib,
  nix-src,
  system,
}:
let
  pkgs = import nix-src.inputs.nixpkgs { inherit system; };

  components = ((nix-src.lib.makeComponents { inherit pkgs; }).overrideSource nix-src).appendPatches [
    ./patches/fingerprint-locked-path-inputs.patch
    ./patches/pnix-share-primop.patch
    ./patches/share-unchanged-flake-inputs.patch
    ./patches/locked-flake-fingerprint-c-api.patch
    ./patches/prefetch-substituter-info.patch
    ./patches/pnix-identity-primop.patch
    ./patches/parallel-eval-by-default.patch
    ./patches/reuse-unchanged-answers.patch
    ./patches/infinite-recursion-like-upstream.patch
    ./patches/dependencies-per-value.patch
    ./patches/dependencies-below-the-file.patch
    ./patches/keep-dev-environment.patch
    ./patches/values-across-revisions.patch
    ./patches/one-code-path.patch
    ./patches/copies-of-local-files.patch
    ./patches/creation-context.patch
    ./patches/large-sets-are-unions.patch
    ./patches/regions-for-the-locked-flake.patch
    ./patches/dependencies-per-input.patch
    ./patches/record-the-whole-request.patch
  ];

  withoutSentry = old: {
    buildInputs = lib.filter (p: (p.pname or "") != "sentry-native") (old.buildInputs or [ ]);
    mesonFlags = map (flag: if flag == "-Dsentry=enabled" then "-Dsentry=disabled" else flag) (
      lib.filter (flag: !lib.hasPrefix "-Dcrashpad-handler=" flag) old.mesonFlags
    );
  };
in
components.overrideScope (
  final: prev: {
    withUnityBuild = false;
    nix-store = prev.nix-store.override { enableWasm = false; };
    nix-expr = prev.nix-expr.override { enableWasm = false; };
    nix-fetchers = prev.nix-fetchers.override (args: {
      libgit2 = args.libgit2.overrideAttrs { doCheck = !pkgs.stdenv.hostPlatform.isDarwin; };
    });
    nix-cli = prev.nix-cli.overrideAttrs withoutSentry;
    nix-flake-c = prev.nix-flake-c.overrideAttrs (old: {
      buildInputs = (old.buildInputs or [ ]) ++ [ final.nix-cmd ];
    });
  }
)
