# Phase 3: pnix's own `nix`, shared package sets, fast tiny builds

Measured on an aarch64-darwin laptop (16 GiB) unless stated otherwise. Every
timing is a median of five runs.

## `nix` through the resident evaluator

(Superseded: `bin/nix` is now Nix itself, asking the evaluator through
`InstallableFlake`; see `doc/incremental.md`, "Step 5: one code path". The
front end below no longer exists.)

pnix's `nix` (`packages.pnix`, also `packages.default`) is Nix's own package
with one change: `bin/nix` is `pnix-nix`, a small front end. It handles two
forms itself:

- `nix build INSTALLABLE` and `nix eval --raw INSTALLABLE`, where the
  installable is a flake attribute (`ref#attr`, or `.`, or nothing);
- with only flags that cannot change evaluation: `--no-link`, `-o`,
  `--print-out-paths`, `--json`, `-L`, `-k`, `-K`, `-j`, `--cores`,
  `--rebuild`, `--dry-run`, `--fallback`, `--show-trace`, verbosity and
  `--log-format`.

For those, it asks `pnix-evald` to resolve the installable exactly as Nix
does (attribute path candidates `packages.<system>.`, `legacyPackages.<system>.`
then the path itself; outputs from `outputSpecified`/`outputName`, then
`meta.outputsToInstall`, else `out`), then runs the real `nix build DRV^OUTPUTS`
with the remaining flags. Everything else, and any case the evaluator declines
(an error, a lock file that needs updating, a changed `nix.conf`, an attribute
that is not a derivation), runs the real `nix` with the original arguments, so
errors and edge cases are Nix's own. Other tools (`nix-daemon`, `nix-build`, …)
are the real binaries.

The evaluator answers repeated questions about an unchanged flake from a cache
keyed by the locked flake's fingerprint, the key Nix's evaluation cache uses
(patch `locked-flake-fingerprint-c-api.patch` exposes it). Output is identical
to plain `nix` for every case tested: default package, `outputsToInstall`
(several outputs), `outputSpecified`, `legacyPackages` fallback, absolute
attribute paths, raw strings and derivations, missing attributes and type
errors.

| | plain `nix` | pnix `nix` |
|---|---|---|
| small flake, `nix build --dry-run .#hello`, unchanged | 0.08 s | 0.08 s |
| same, after an edit | 0.59 s | 0.08 s |
| PnixOS toplevel, `nix build --dry-run`, unchanged | 0.12 s | 0.11 s |
| same, after an edit | 5.17 s | 1.78 s |

The front end also resolves `nix shell` (any number of installables, `-c`),
`nix develop` (one installable or none, its phase and environment flags, `-c`;
the real `nix develop` then gets the `.drv`), `nix run` (it builds the
program's context with the real `nix build`, then executes the program as
`nix run` does: apps' `program`, or a package's `bin/` named by
`meta.mainProgram`, `pname` or the parsed name) and `nix eval --json` (as
`builtins.toJSON`, only for values without path values, which `nix eval
--json` prints without copying). Candidates follow Determinate's built-in
flake schemas per role: `nix-build` tries `packages`, `defaultPackage`,
`legacyPackages`; `nix-run` puts `apps` and `defaultApp` first; `nix-develop`
puts `devShells` and `devShell` first; the attribute path itself comes last. A
flake with its own `schemas` output, or whose `flake.nix` mentions `nixConfig`
(whose settings, such as substituters, apply only when Nix evaluates the flake
itself), runs the real `nix`.

On this repository (a git working tree), five-run medians:

| | unchanged: plain → pnix | after an edit: plain → pnix |
|---|---|---|
| `nix develop -c true` | 1.64 → 0.49 s | 1.37 → 1.10 s |
| `nix eval --json` of a NixOS option | 0.59 → 0.01 s | 0.63 → 0.45 s |
| `nix shell .#pkg -c true` | 0.90 → 0.09 s | 0.99 → 0.56 s |
| `nix run .#pkg` | 0.51 → 0.08 s | 0.53 → 0.35 s |

Outputs and exit codes match plain `nix` on a fixture covering apps, script
apps, `apps.default`, `meta.mainProgram`, program arguments with and without
`--`, dev shells with hooks, several installables, JSON with floats and
escapes, path values, missing attributes and a `nixConfig` flake.

`darwin-rebuild` runs `nix --extra-experimental-features 'nix-command flakes'
build --json -- FLAKE#…system`; the front end accepts that experimental-features
flag when it names only `nix-command` and `flakes`, which the evaluator has on,
and a `--` before the one installable. A nix-darwin configuration (with
home-manager), that exact command after an edit that changes the system,
pnix's daemon in every case:

| | after a real edit | unchanged |
|---|---|---|
| upstream Nix 2.34.9 | 22.3 s | 0.13 s |
| pnix's Nix, front end not used | 15.1 s | 0.15 s |
| pnix's `nix` | 7.5 s | 0.13 s |

Each edit set a fresh value, so no evaluation cache could answer: Nix's own
cache is on disk, keyed by content and shared between versions.

## Answers that carry over to the next revision

A new commit changes a flake's fingerprint, so the cache above misses on every
push even when the commit touched nothing an answer depends on. In a flake that
defines several hosts, a commit to one host's files would re-evaluate them all.

While the evaluator runs, local sources (the root of a `git+file:` or `path:`
flake, and inputs of those types) are mounted through an accessor that records
every read: each file's contents hash, each `lstat`, directory listing and
symlink target (patch `reuse-unchanged-answers.patch`; plain Nix never turns
recording on). Two other uses are recorded because they reveal a source without
reading it: its whole store path reaching a derivation or `builtins.toFile`
(devirtualization), and its metadata (`rev`, `lastModified`, `narHash`, ...),
which `call-flake.nix` passes through `builtins.__pnixMeta`.

After building an answer for `nix build` or `nix develop`, the evaluator keeps
it with that record. For a later revision it compares the lock file's shape and
each node's locked attributes; for a local node whose attributes changed it
replays the recorded reads against the new tree (and the whole tree's store
path, or the metadata, when those were used). If everything matches, the answer
is reused; otherwise the flake is evaluated as usual. Reads made through values
shared across evaluations count for every answer that uses them, so the record
is a superset of what an answer depends on.

On a flake of three NixOS hosts, building one host's system after a commit
(pnix's `nix`, warm evaluator; every `.drv` compared with plain `nix eval`):

| commit | time | |
|---|---|---|
| touches only another host's files | 0.45 s | reused |
| changes this host's settings | 3.6 s | evaluated |
| changes a comment in this host's files | 1.8 s | evaluated |
| dirty edit to another host's file | 0.48 s | reused |

`PNIX_EVALD_DEPS_DIR=DIR` makes the evaluator write each record it keeps to
DIR, to see what an answer depends on.

The front end now sends every installable of a command in one request. The
evaluator locks the flake once and forces their `drvPath`s together on the
parallel evaluator (`nix_values_force_parallel`), so `nix build .#a .#b .#c`
evaluates the three at once. It also accepts `--override-input` (passed to the
lock) and `--option` for settings that only shape fetching and building
(`connect-timeout`, `max-jobs`, `builders`, ...), which go to the real `nix
build`. Each request carries a fingerprint of the caller's Nix settings (the
contents of its user configuration files and `NIX_CONFIG`), and an evaluator
answers no caller whose settings differ from its own.

## Evaluators for services and CI: `nixosModules.evaluator`

A command run by a CI job or a oneshot service starts an evaluator that dies
with the job, so the next one is cold. `nixosModules.evaluator` gives listed
users a socket-activated evaluator:

```nix
services.pnix-evald = {
  enable = true;
  users.root = { };
  users.ci-runner = {
    environment.NIX_USER_CONF_FILES = "%d/tokens";
    serviceConfig.LoadCredential = [ "tokens:/etc/nix/tokens.conf" ];
  };
};
```

Each listens on `/run/pnix-evald/<user>.sock`, which pnix's `nix` tries
before starting its own; it exits `idleExit` seconds after its last answer (60;
with 0 it exits with each answer) and is limited to `memoryMax`. A command takes answers only from the evaluator it was
built with (the hash in its store path): a service of another version refuses,
and the command starts its own. An instance must get its callers' Nix settings,
as the example does for a runner that reads tokens through
`NIX_USER_CONF_FILES`.

`nixosModules.fast` builds systemd's unit trees with `pnix-units` (below) on
any NixOS machine.

## Shared package sets, without opting in

`nixpkgs.lib.nixosSystem` instantiates nixpkgs inside the module system
(`nixos/modules/misc/nixpkgs.nix`), from `nixpkgs.config`, `nixpkgs.overlays`
and the platform. Two systems that import the same nixpkgs with the same
arguments get the same package set, so the evaluator can share it: within one
evaluation, and across evaluations in the resident evaluator.

`nixosModules.fast` (`nixos/share-pkgs.nix`) and `darwinModules.fast`
(`darwin/share-pkgs.nix`, for nix-darwin's equivalent module) do that. They
offer the module system the same `import nixpkgs { … }` call, at a priority
just above the module's own, through `builtins.pnixShare`, keyed by the
nixpkgs source, the platform's name, `nixpkgs.config` and the overlays'
names. They do it only when the platform is set by name
(`nixpkgs.hostPlatform = "x86_64-linux"`), `nixpkgs.pkgs` and the legacy
platform options are unset; then every assertion in the module holds either
way. On nix-darwin, `nixpkgs.constructedByUs` stays true, so the system still
records the nixpkgs revision. The system is the same `.drv` with sharing on
and off (`pnixos.sharePackageSet = false`).

Computing the key evaluates `nixpkgs.config`, which may refer back to `pkgs`
(`permittedInsecurePackages = [ pkgs.foo.name ]`) and so recurse into the
package set being built. A key that fails to evaluate means no sharing:
`builtins.pnixShare` then returns the value unshared. That is only sound
because of `infinite-recursion-like-upstream.patch`. Determinate's evaluator
stored every failure in the thunk for good, infinite recursion included, so
a recursion met while computing the key would have failed the real
evaluation later; and two fibers waiting on each other's values waited
forever instead of reporting recursion. With the patch a thunk whose
evaluation failed for a reason that depends on its context (infinite
recursion, running out of stack, interruption) is restored, as upstream Nix
does, and a wait that would close a cycle of waits is reported as infinite
recursion.

A small standard configuration (OpenSSH, documentation off), `nix eval --raw
…toplevel.drvPath` after an edit:

| | time |
|---|---|
| `nix` without pnix's front end | 2.2 s |
| pnix `nix`, `nixpkgs.lib.nixosSystem` | 1.7 s |
| pnix `nix`, `nixpkgs.lib.nixosSystem` with `nixosModules.fast` | 0.8 s |

Overlays share too when they come from flake inputs the evaluator shares.
`builtins.pnixIdentity f` (patch `pnix-identity-primop.patch`) names `f`
when it is `overlays.<name>` of such an input (the input's sharing key, which
is its locked identity, plus the overlay's name) and returns `null` otherwise.
Those overlays live inside shared values, so their closures are never freed
and an address is never reused; overlays written in the configuring flake get
no name, and a package set that uses one is not shared.

Inputs must be locked for any of this: a flake input that cannot be locked (a
dirty `git+file` input) makes the evaluator decline, and plain `nix` runs.

## Parallel evaluation by default

Determinate's evaluator can evaluate on several threads, but its `eval-cores`
setting defaults to 1. `parallel-eval-by-default.patch` makes the default 0,
all cores, so every `nix` command uses them, not only the resident evaluator:
cold starts, `nix flake check`, `--impure`, `--override-input` and everything
else the front end hands to the real `nix`. On a nix-darwin configuration with
home-manager, a full evaluation took 9.9 s on one core and 6.2 s on ten.
`eval-cores = 1` restores the old behaviour.

## nix-darwin

`darwinModules.fast` shares the package set as on NixOS (above). On a
nix-darwin configuration with home-manager, evaluation after an edit took 3.2 s
instead of 4.0 s through pnix's `nix` when the set was shared. Of what
remains, a profile puts 44% in home-manager's module evaluation, 26% in
nix-darwin's and 7% in the option documentation; module evaluation is
per-edit work.

## Tiny builds: the cost is the binary cache, not the daemon

In a PnixOS VM (pnix's daemon, 4 cores, store on tmpfs), a derivation with no
inputs that writes one file:

| | per build |
|---|---|
| default | 561 ms |
| `--option substitute false` | 161 ms |
| `allowSubstitutes = false` | 80 ms |
| sandbox off, or fsync off | no change |
| client start (`nix-store --version`) | 64 ms |

The daemon's own work for such a build is about 15 ms. The rest is asking
cache.nixos.org (about 300–470 ms per request from the VM) whether an output
that nobody else can have built is there. A chain of six such derivations takes
1.6 s with substituters and 0.2 s without: both `queryMissing` and the build
goals discover a derivation's inputs only after hearing back about the
derivation itself, so the lookups happen one dependency level at a time.

`prefetch-substituter-info.patch` adds `Store::prefetchSubstitutablePathInfos`,
called before `queryMissing` and before the worker builds. It walks the
derivations from the targets down, stopping where outputs are already valid
locally, and asks every substituter about all missing outputs of derivations
that allow substitution at once (at most 1024 outputs, 32 requests in
parallel). The answers, including "not there", land in the caches the existing
code consults, which then runs unchanged.

The same six-deep chain through the daemon, medians of five builds, three
rounds alternating daemons:

| | per chain |
|---|---|
| Determinate's daemon | 1.48–1.66 s |
| pnix's daemon | 0.59–0.62 s |
| either, no substituters | 0.20 s |

What remains above the floor is one round trip to the cache instead of six.
(Measure as a non-root user or with `NIX_REMOTE=daemon`: for root, Nix's default
store is the local store, opened in-process, and the daemon is not involved.)

## Compatibility: every `.drv` identical

`nix run .#oracle -- --full` with all patches above, against nixpkgs'
`nixVersions.latest`, on the nixpkgs this repository pins:

| system | packages compared | mismatches | NixOS systems | CPU, upstream → pnix | peak memory |
|---|---|---|---|---|---|
| aarch64-linux | 77,313 | 0 | 3 | 391 → 308 s | 4.3 → 2.3 GiB |
| aarch64-darwin | 64,245 | 0 | — | 348 → 264 s | 2.7 → 2.7 GiB |
| x86_64-linux | 80,082 | 0 | 3 | 440 → 343 s | 3.7 → 2.5 GiB |

No attribute was missing on either side and no evaluation failed.

## systemd units without a process per symlink

NixOS builds `system-units`, `user-units` and `initrd-units` with a shell
script that starts a process for every symlink: 1.25 s of CPU for 423 units.
PnixOS replaces `utils.systemdUtils.lib.generateUnits` with `pnix-units`, one
Rust process reading a spec, built as a raw derivation with no shell. The
`pnixos-units-equivalence` check builds all three trees both ways and requires
`diff -r --no-dereference` to find nothing. The derivations are local-only, so
no cache is lost.

## Binary cache

`nix run .#cache-push -- DIRECTORY [INSTALLABLE...]` signs paths with the key
in `~/.config/pnix/cache-key.secret` and writes a static binary cache any web
server can serve (default: `pnix`, `pnix-evald` and `pnix-nix` for the
current system). The public key is in `nix/cache.nix`; PnixOS trusts it once
`pnixos.cache.url` is set. `nix copy` copies whole closures, so the directory
also holds paths cache.nixos.org has; clients still ask cache.nixos.org first.

The cache is published at https://cache.pnix.dev (key `pnix-cache-1`), with
x86_64-linux builds of those three packages and of bare PnixOS's `image`.
`/images/pnixos-x86_64.img.zst` there is the raw image `pnixos/vm.sh` downloads.

## PnixOS fixes found by running it

- `pnixos-rebuild` run as root on `/etc/pnixos` failed: libgit2 refuses a
  repository owned by another user. Evaluation now runs as the directory's
  owner; only building and activation run as root.
- `pnix-evald` as root opened the local store directly and tried to remount
  `/nix/store`; it now goes through the daemon.
- First boot's `git add` hit the same ownership check; it now passes
  `safe.directory` for the configuration directory.
- The evaluator now exits without running C++ static destructors, which could
  assert in Determinate's parallel evaluator.

## nix-darwin on pnix

`darwinModules.fast` puts shell functions in front of three commands nix-darwin's
activation runs on every switch, and runs each only when it would change
something: `id -u NAME` and `dscl . -create /Users/NAME ATTR VALUE` (answered
from one `dscl -list` per attribute, loaded in the activating shell and
reloaded after any change to users), and `launchctl asuser … defaults write`
(compared, as parsed property lists, against one `defaults export` per
domain). Settings changed by hand are still reset by the next switch.

Under `sudo`, pnix's `nix` resolves flake builds as the invoking user,
against that user's warm evaluator; the evaluator's socket is in macOS's
per-user temporary directory, so root and the user agree on it.

On a nix-darwin configuration with home-manager, an empty
`sudo darwin-rebuild switch`:

| | time |
|---|---|
| before | 6.4 s |
| with `darwinModules.fast` | 3.3 s |

What remains is `sudo` itself (Touch ID, about 2 s on its own), home-manager's
activation (about 1.3 s, of which `bat cache --build`, run on every switch,
is 0.4 s), and small steps.
