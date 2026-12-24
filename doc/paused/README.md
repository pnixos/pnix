# Where pnix work paused (2026-12-01)

Everything needed to pick the work up where it stopped: what is on `main`,
what was measured, every open line of work with its code and next step, and
how to rebuild the development loop.

Measurements are from a private multi-host NixOS flake (three hosts, 40
commits of real history, 8 in 10 of them moving a pin), evaluated on a
16-thread x86_64-linux build server shared with other services, and from a
nix-darwin configuration with Home Manager on an aarch64-darwin laptop.
Single runs on the shared server vary by tens of percent; compare medians of
several runs.

## On main and deployed

`main` is at `db24e04` ("Answers depend on the inputs they used; dependency
sets scale"):

- creation contexts (`creation-context.patch`): a value depends on what its
  thunk could reach when it was made;
- `large-sets-are-unions.patch`: dependency sets past 64 events are union
  nodes, flattened where read (lists copied on every union were quadratic: a
  small NixOS system with nixpkgs as a `path:` input took the evaluator past
  8 GiB);
- `regions-for-the-locked-flake.patch`: expression regions only for the flake
  being locked; any other local source is used as a whole, recorded by its
  store path;
- `dependencies-per-input.patch`: an answer records only the inputs it used,
  by share key (computed once, in `callFlake`), so a pin bump keeps the
  answers that did not use the bumped input. Answer store format `v4`.

Gates passed: Linux checks, edit oracle with pin bumps of two tarball inputs
(96 answers identical), `.drv` oracle (9,480 packages and 3 systems
identical), replay of 40 commits with values not taken (40 identical).

Values across revisions were opt-in (`PNIX_KEEP_VALUES=1`) and were removed on
2026-12-24, with everything that served them (`doc/incremental.md`).

## Measured state

| | plain Nix | pnix |
|---|---|---|
| unchanged `nix eval` (laptop) | 0.59 s | 0.01 s |
| small NixOS after an edit (laptop) | 3.7 s | 0.8 s |
| nix-darwin + HM build after an edit (laptop) | 22.3 s | 5.0 s |
| darwin build after an edit, split (laptop, loaded) | | evaluation 3.3–9 s, build 1.6 s |
| cold evaluation (laptop, all cores) | 9.9 s | 6.2 s |
| replay commit, values not taken (server) | | 0.1–10 s, most 1.5–3 s |

Memory: plain Nix allocates 0.8–4 GiB per command and frees it. pnix's
resident evaluator held 1.8 GiB after the first commit and grew by about
400 MiB per commit that moved a pin, until it passed its limit (a quarter of
RAM, 2–4 GiB) and restarted cold. **Rule from now on: pnix's peak RAM must
not exceed plain Nix's for the same command, must not grow across revisions,
and nothing is held when idle.** Extra RAM is a defect, not the price of
speed.

## Open lines of work

Patches under `nix-src/` here apply with `git am` on top of main's exact
patched nix source (see "Rebuilding the loop"); each directory is one line
of work, in order.

### 1. Evaluator memory: growth found, fix written, not gated — `nix-src/working-set/`

Superseded by `doc/records.md`: nothing is held between requests, warm state
lives on disk. The findings below are why; the `working-set` patch is not to
be landed.

A reachability census (`nix-src/census/`, debug only: after each request it
collects garbage and walks the heap from each group of roots, counting what
each group keeps alive) showed where the memory goes, per request, across 8
commits of history:

| | first commit | after the pin bumps |
|---|---|---|
| shared values (`builtins.pnixShare`: flake inputs and package sets) | 654 MiB | 1,523 MiB |
| cached files (`fileEvalCache`) | 14 MiB | 14 MiB |
| other roots | 0 | 0 |
| not reachable from roots (stacks, fragmentation) | ~280 MiB | ~280 MiB |

Shared values are never let go: each pin bump adds the input's new revision
and the package set made from it under a new key.

Things that did not help, with evidence: letting go of shared values and
cached files unused for eight evaluating requests (branch `memory`: roots
dropped from 6,084 to 4,705 but memory in use did not, since the newest eight
requests still held old revisions); `RootValue`s (about 6,000, nearly all
cached files, flat); `evalCaches` (never filled with the evaluation cache off).

The fix (`working-set`): each local flake has a working set, the share keys
its requests used under its current lock file. When its lock changes, the
previous working set is let go (with the overlay names `pnixIdentity` gave
their closures) once a request in a later request number has evaluated under
the new lock, keeping what any current working set uses. Over 16 commits,
shared values stopped growing without bound (2,066 → 1,207 MiB at a bump,
then 1.2–1.6 GiB); freed memory showed up as fragmentation (unaccounted 288
→ 674 MiB).

Next:
1. Measure plain Nix's peak for the same evaluation (`/usr/bin/time -f %M`
   on `nix eval .#nixosConfigurations.<host>.config.system.build.toplevel.drvPath`
   at a few commits) — the gate pnix must meet. The run was stopped before it
   finished.
2. Return freed memory to the system: the collector keeps freed blocks; try
   `GC_set_force_unmap_on_gcollect(1)` with an explicit collection after a
   working set is let go, and measure resident size, not only in-use.
3. Gate: replay 40 commits with values not taken (40 identical), the edit
   oracle, and peak resident ≤ plain Nix's peak; then land.

### 2. Values across revisions — `nix-src/values/`

Correct but too slow and too large to turn on by default.

- `seed`: each shared input is made inside `builtins.pnixSeeded` with the
  input's event, so values made by the input's own code depend on its
  version (found by the replay: after a pin bump, the system's Nix package's
  `outPath`, made by the old input's code, was still taken — its record
  depended on nothing). Inputs are shared within one flake only while values
  are kept. The edit oracle gained a case for this (an input's derivation
  used as an `/etc` source; on branch `oracle-pkg`).
- `compact`: a kept set's record holds its names, not the set (the old set
  kept every revision's evaluation alive).
- With both, the 3-commit pin-bump probe is identical to plain evaluation,
  but on the real flake the first evaluation takes 16 s instead of 5 s and a
  pin bump 34 s instead of 2 s, with about 2.5 GiB more: union nodes grew
  1.9 M → 5.7 M and the per-value side table 3.6 M → 9.8 M entries over six
  commits, never freed. Neither the union lock (0.5 s) nor checking kept
  values (0 s) is the cost; it is the per-force bookkeeping (creation
  contexts, sets on far more values).
- Next: a design whose cost per force is near zero (sets on environments or
  names only, not on every value; freeing union nodes and side-table entries
  with their values), measured against the rule above before any gate.

### 3. `nix flake check` per output — `nix-src/flake-check/`

- `flake check asks the evaluator`: the command asks for the list of outputs
  (request kind `checks`), then each output's derivation in a request of its
  own, so an output a commit did not touch is answered from what was kept.
- `answers without imports from derivations`: `nix flake check --no-build`
  forbids import-from-derivation, so the evaluator refused every request
  (settings differ); a caller that forbids it now gets an answer only if
  evaluating it imported from no derivation (a counter in `realiseContext`).
- `asked concurrently, eight at a time` and `the current revision's files
  stay cached`: attempts at the cold case, below.
- Three runs each on the three-host flake (`--no-build`): after a comment
  1.2–1.3 s vs plain 3.7–3.9 s; after a host's setting 1.9–2.3 s vs 3.3 s;
  fixed again 0.2 s; but the first run 10–14 s vs 3.4 s and a broken host
  about 5 s vs 3.7 s (same error). Not landable.
- Cause of the cold case: one request per output repeats work that one
  parallel evaluation shares; the evaluator also served connections one at a
  time (branch `concurrent` makes it concurrent; it did not fix this).
- Next: one request that evaluates all outputs in parallel inside the
  evaluator and stores a separate answer per output, with the per-output
  requests used only when every answer is already stored.

### 4. Concurrent serving — pnix branch `concurrent`

`pnix-evald` answers each connection on a thread of its own with its own
error context; collecting garbage and exiting wait until no request is in
flight. Builds and passes clippy. It did not speed up `flake check`; keep it
for when requests can share evaluation.

### Dropped, with evidence

- Branch `memory` (let go of shared values and cached files after eight
  unused evaluating requests): no change in memory in use.
- Branch `local-builds` (`allowSubstitutes = false` on nix-darwin's system
  derivation): the build part after an edit is 1.6 s with or without it.

## Next goals, in order

1. RAM (above): no more than plain Nix, no growth, nothing held when idle.
2. Cold evaluation through shared answers: a commit that CI or another
   machine evaluated becomes a lookup (answers are keyed by the locked
   flake's fingerprint, the same on every machine for a committed revision).
3. `nix flake check` per output, as one parallel request (above).
4. In-process trivial builds: text files and symlink trees without a builder
   process (the build part of a darwin rebuild after an edit is 1.6 s).
5. Values across revisions, redesigned (above).
6. Re-measure and update the site's tables on a quiet machine.

## CI

GitHub Actions already runs on the public mirror (`.github/workflows/pages.yml`
builds and deploys the site). `checks.yml` here is a prepared workflow
(flake checks, edit oracle and `.drv` oracle on x86_64 Linux; flake checks on
arm64 macOS) that was not added to `.github/workflows/`: it was decided to
iterate on one build server with incremental builds instead.

## Rebuilding the loop

The patched source: build `nix-source-patched-source` from main's `pnix`
derivation (`nix-store -qR $(nix path-info --derivation .#pnix) | grep
patched-source`), copy it into a git repository, commit, and `git am` the
series above on top.

Incremental builds (minutes instead of a full package build):

```
nix develop .#native
meson setup build -Dunit-tests=false -Dfunctional-tests=false -Dbenchmarks=false \
  -Ddoc-gen=false -Djson-schema-checks=false
meson configure build -Dbuildtype=release \
  "-Dcpp_args=['-DPNIX_EVALD_SERVER=\"/path/to/dev/bin/pnix-evald\"']"
ninja -C build -j 6      # 12 jobs with 8 GiB ran out of memory
```

`dev/bin/nix` is a link to `build/src/nix/nix`; `dev/bin/pnix-evald` is a
wrapper that sets `LD_LIBRARY_PATH` to every `build/src/lib*` and execs a
`pnix-evald` built by `nix build .#pnix-evald` (the C API does not change
between these patches, so one binary serves).

Tests used:

- replay: for each of the last 40 commits of a multi-host flake, compare the
  drvPath of one host from plain Nix (cached per commit) with pnix's
  `nix build --dry-run --json`;
- edit oracle: `nix run .#edit-oracle -- N`;
- census: `PNIX_ROOT_STATS=1` with the census patches prints, per request,
  what each group of roots keeps alive.

Run every heavy job under a hard cap without swap, so it dies instead of
squeezing the machine (`systemd-run --user --scope -p MemoryMax=6G -p
MemorySwapMax=0 …`), one heavy job at a time, and check
`journalctl -k | grep "Killed process"` after each.
