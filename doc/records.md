# Warm state on disk: an evaluator that holds nothing between requests

Status: specification, not started. It replaces the memory work in
`doc/paused/README.md` ("Evaluator memory", the `working-set` patch), which
trimmed a design that should not exist.

## The rule

Speed must come from evaluating less, never from keeping an evaluation in
memory. For every command pnix answers:

1. **Peak RAM ≤ plain Nix's** for the same command on the same commit.
2. **No growth across revisions**: the hundredth commit costs what the first
   did.
3. **Nothing held between requests**: once a request is answered, no
   evaluation state stays in memory. No idle timeout, no "drop it under
   pressure", no limit to restart at.

What is kept between requests is kept on disk, in files the next request
reads. The operating system's page cache keeps the hot ones in memory and
takes them back when something else needs it; that is not pnix's memory.

And none of today's speed is given up:

| | plain Nix | pnix on `main` (`db24e04`) | target |
|---|---|---|---|
| unchanged `nix eval` | 0.59 s | 0.01 s | ≤ 0.01 s |
| small NixOS, after an edit | 3.7 s | 0.8 s | ≤ 0.8 s |
| nix-darwin + Home Manager build, after an edit | 22.3 s | 5.0 s | ≤ 5.0 s |
| cold evaluation | 9.9 s | 6.2 s | ≤ 6.2 s |
| pin bump of one input (replay) | | 1.5–3 s typical | ≤ `main` |

Peak RAM of plain Nix for these is 0.8–4 GiB per command; measure it on the
same commits (step 0) before comparing.

### Until then

An evaluator stays for a minute after its last answer, five before, and never
leaves in the middle of an evaluation, which it did when that took longer than it
may be idle. Leaving with each answer (`idleExit = 0`) keeps rule 3 today, and
costs what the records are to save. A server's NixOS configuration, evaluated for
one changed setting on a busy laptop, 2026-12-23:

| | time |
|---|---|
| the evaluator stayed | 1.4, 2.5, 2.0 s |
| it left with each answer | 29, 12, 16 s |
| plain Nix | 9 s |

An unchanged evaluation takes 0.24 s instead of 0.17 s when it left, since
answers are on disk. So a build machine, whose evaluations are far apart and
whose memory others need, sets 0, and a machine somebody works on does not.

## Why `main` breaks the rule

`pnix-evald` is a resident process. Answers already live on disk
(`src/pnix-evald/src/store.rs`, format `v4`: an answer with the dependency
set it was computed from), and an unchanged evaluation is a file read; that
part needs no memory. What is held in memory, and why:

| held between requests | made by | what it buys | grows? |
|---|---|---|---|
| shared values: flake inputs (`flake-input:` keys) and package sets (`nixpkgs:` keys) | `builtins.pnixShare` (`pnix-share-primop.patch`, `share-unchanged-flake-inputs.patch`, `nix/share-pkgs.nix`) | after an edit, nixpkgs is not evaluated again (1.7 → 0.8 s on a small NixOS system) | yes: every pin bump adds the input's new revision and its package set under a new key; 654 MiB → 1,523 MiB over 8 commits |
| values of files in the store | Nix's `fileEvalCache`, kept for immutable store paths by `pnixResetChangingFiles` (`values-across-revisions.patch`) | every NixOS module of nixpkgs is not imported again (1.0 → 0.63 s after a settings edit) | with new store paths |
| parsed expressions | `EvalState`'s expression arena | no reparsing | yes, never freed |
| kept values and names (`PNIX_KEEP_VALUES=1`, off) | `values-across-revisions.patch`, `creation-context.patch` | settings edit 1.3 s instead of 3.2 s on nix-darwin | yes, by gigabytes |
| freed memory the collector does not return | Boehm GC | nothing | yes |

The evaluator exits when it stays above a quarter of RAM (2–4 GiB,
`resident_limit` in `src/pnix-evald/src/main.rs`), and starts cold. That
limit, the idle exit and the census all exist only because of the table
above.

Within one request, sharing stays: three hosts using one package set
evaluate it once. Only keeping it across requests goes.

## The design

### One request, one heap

Evaluation state lives exactly as long as a request. The simplest form that
meets rule 3 is a process per request: when the request ends, the process
ends and the kernel takes back everything, including whatever the collector
would have kept. Nothing to collect, unmap, census or limit.

Consequence: a daemon that holds nothing has no reason to exist. Evaluating
inside the `nix` process itself, reading and writing the records below
directly, removes the socket, the settings comparison by name, the
`__pnix-exchange` under `sudo`, and `pnix-evald`'s serve loop. That is
desirable (one code path), but not needed for the rule; do it after the
records work, as its own step, and decide then what `sudo` reads (the
invoking user's records, read-only, is the obvious choice).

### Records of named values

This is the design already written in `doc/incremental.md` ("Named values
and records", "Checking a record: early cutoff", "Using a record"), which
was implemented with the store in memory (`values-across-revisions.patch`)
instead of on disk. Move it to disk:

- **Named value**: an attribute reached by selection from a root.
  Two kinds of root:
  - the outputs of the local flake being evaluated, named by its checkout
    (as `values-across-revisions.patch` does today with `slotNames`);
  - a shared input's value and package sets made from it, named by their
    share key (the key `dependencies-per-input.patch` computes in
    `callFlake`, and the `nixpkgs:<key>` of `nix/share-pkgs.nix`). This is
    new: it is what replaces keeping nixpkgs in memory.
- **Record**: for one named value, under its root key plus settings and
  system:
  - its dependency set: events of local sources (reads, regions), shared
    inputs used (by share key), and other named values used, each with the
    fingerprint of its result;
  - its result, when it is data: strings with their context, numbers,
    booleans, null, paths, lists of those, and attribute sets stored
    shallowly (the names; each attribute is a named value with a record of
    its own). Functions and unforced parts are not stored; the record still
    holds the dependencies.
- **Using one**: forcing a named value whose record holds (every event
  unchanged; every named dependency holds or, evaluated again, has the same
  fingerprint) takes the stored result instead of evaluating. A stored set
  becomes a set whose attributes are taken from their own records, or
  selected from the real parent, evaluated lazily and once, when theirs do
  not hold. A function is never taken (it closes over the revision that
  made it); a stored derivation path is taken only while the `.drv` is in
  the store.
- **Early cutoff**: a value evaluated again that comes out with the same
  fingerprint keeps everything that depends on it valid.

What an edit then evaluates: what read the edited region, what depends on
it until results come out the same, and the functions on that path (the
module system's skeleton: option declarations, types, `apply`; about 12,000
function-valued named values in a small NixOS system, re-made on demand).
`pkgs.hello.drvPath` and an untouched option's merged value come from disk.

### Storage

Requirements, not a format:

- a lookup of one record by (root key, name) in a few microseconds, read
  through `mmap` or an equivalent so the page cache serves hot records;
- writes at the end of a request, only for records that changed, atomic
  against a concurrent reader or writer (two `nix` commands at once);
- bounded on disk without any cleanup command: a size cap set from step 2's
  measurement, oldest roots removed first;
- a format version in the path, as answers have (`v4`); a record written by
  code with different soundness rules is never read.

Candidates: one append-only file per root with an index, read via `mmap`,
under a file lock; or SQLite, which Nix already links. Measure lookups per
second and write time for a full NixOS system before choosing.

Answers (`store.rs`) become the records of the outermost named values; keep
them separate until records are gated, then merge.

### Dependency sets that cost nothing per force

Soundness machinery on `main` stays as it is: collectors per fiber, sets on
values (`dependencies-per-value.patch`), regions for the locked flake
(`regions-for-the-locked-flake.patch`), creation contexts on environments
(`creation-context.patch`), unions past 64 events as nodes
(`large-sets-are-unions.patch`), events per input
(`dependencies-per-input.patch`). They are gated and must not lose their
guarantees.

What does not work yet is cost. Keeping values across revisions needed
each value made by an input's own code to carry that input's event (`seed`
in `doc/paused/nix-src/values/`), or a pin bump took values the old input
made. With that, on a real flake: first evaluation 16 s instead of 5 s, a
pin bump 34 s instead of 2 s, union nodes 1.9 M → 5.7 M, side-table entries
3.6 M → 9.8 M. Neither the union lock nor checking records is the cost; it is
per-force bookkeeping on millions of nixpkgs values that now carry an event.

Inputs are few (a configuration has a handful) and almost every value
depends on the same one or two, so a per-value union of input events is
wasted work. A direction to measure first:

- **Inputs as bits**: give each shared input of a request a bit; a set is
  (local set id, input mask). A union of masks is an OR, with no node,
  memo or lock. Local events stay rare (only values that touched the local
  flake's files), so union nodes and side-table entries stay where they are
  on `main`.
- **Sets only where read**: a set is needed on a value only to reach the
  named value or answer that uses it. If the mask can live on the
  environment (where the creation context already is) and reach a value's
  user through the forcing that reads it, values made only by input code
  need no side-table entry at all.

Budget: recording costs at most 10% of a cold evaluation, and memory at
most what `main` uses without values taken. If neither design fits, stop
and write down why before going on; a correct design over budget is not
landable.

### Parsing

Once nothing is kept, every request parses every file it imports again
(all NixOS modules of nixpkgs). Measure parsing's share in step 0. If it
matters, keep parsed expressions on disk keyed by the file's store path
(immutable) in a form that loads without parsing; otherwise leave it.

## Steps

Each step ends with its measurement written into this document.

0. **Baseline.** On the same commits of a real multi-host flake and on a
   nix-darwin + Home Manager system:
   - plain Nix: time and peak resident (`/usr/bin/time -f %M` on Linux,
     `-l` on macOS) for `nix eval …toplevel.drvPath`, cold and after an
     edit;
   - `main` as it is;
   - `main` with the evaluator exiting after every request (nothing held):
     the gap records must close, and where its time goes after an edit
     (parsing, nixpkgs' fixpoint, module skeleton, per-option merges,
     derivations).
1. **Cheap sets.** Inputs as bits (or what step 0 shows instead) on top of
   `main` with `seed`'s requirement: every value made by an input's code
   depends on that input. Gates: the edit oracle including the case on
   branch `oracle-pkg` (an input's derivation used as an `/etc` source,
   then the input bumped), the `.drv` oracle, cost within budget.
2. **Write records, do not use them.** Records for both kinds of root at
   the end of each request. An oracle reads every record that claims to
   hold and compares its result with a fresh evaluation. Measure write time,
   size on disk, lookup time.
3. **Use records, with early cutoff.** Then delete the resident state:
   `pnixShare` across requests (within a request it stays), the store-path
   file cache across requests, kept values and their names, the resident
   limit and the garbage collection between requests. Process per request.
4. **Gate and land** (all of them, on by default; no opt-in setting):
   - the edit oracle (`nix run .#edit-oracle`), value level: every option
     and system after every generated edit, in rotating order;
   - the `.drv` oracle (all packages and systems identical);
   - a 40-commit replay of a real multi-host flake, every answer compared
     with plain Nix (40 identical);
   - the three RAM rules, measured against step 0's plain Nix numbers;
   - the speed table above, no row slower than `main`.
5. **Delete the daemon**: evaluate in the `nix` process; decide `sudo`.
   Same gates.

Branches `working-set`, `memory`, `values`, `seed`, `compact` and the census
patches are superseded; take code from them, do not land them.

## Known traps

Each of these produced a wrong `.drv` or a stale value once and is caught
by a test now. Records reintroduce every one of them; the tests must keep
running against records:

- **Captured pointers**: a thunk reaches data through pointers captured when
  it was made, not through what it forced (the module system's `mapAttrs`).
  Creation contexts fix it; the edit oracle finds it.
- **Copies from a cache**: `fetchToStore`'s caches answer a repeated copy of
  a local file without reading it, so the read is not recorded
  (`copies-of-local-files.patch`). With no resident process, the in-memory
  half of this disappears; the SQLite half does not.
- **Remote inputs**: a value computed with a bumped input's old code must
  not be taken. Events per input and `seed` exist for this.
- **Events named by revision**: an event must name the checkout, not the
  revision's store path, or every event matches its own revision and holds.
- **Settings**: a record computed under other evaluation settings (pure
  eval, import from derivation allowed or not, system) is not the same
  record.
- **Positions**: a region's hash includes positions only where evaluation
  can see them (`unsafeGetAttrPos`, `__curPos`).

## Working on it

The development loop (patched source, incremental `meson`/`ninja` builds,
caps on memory for heavy jobs) is described in `doc/paused/README.md`,
"Rebuilding the loop". Run every heavy evaluation under a hard memory cap
without swap, one at a time, and check the kernel log for killed processes
after each.
