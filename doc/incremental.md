# Incremental evaluation: values on disk, dependencies per value

> History. Nothing here about sets per value, regions or values across
> revisions is in the code any more: they were removed on 2026-12-24, with
> `PNIX_KEEP_VALUES`, after wrong answers. What replaced them is under "Found
> later: old builds for new sources".

## Where it stands

The resident evaluator keeps finished answers (a `drvPath`, a store path) on
disk with what they read (`doc/phase3.md`, "Answers that carry over to the
next revision"). Two things in that design conflict with going further:

- **Reuse is per source, not per value.** An answer depends on everything
  anything read from the same local source, because values are shared between
  answers and the reads a shared value made are not attributed to it. A check
  that copies the whole repository makes every host depend on every file.
- **Everything below the answer lives in the process.** Package sets shared
  with `builtins.pnixShare` are kept in memory and never freed, so the
  evaluator has a memory cap, and reaching the cap means exiting and starting
  cold. A plan that keeps more values in memory to evaluate incrementally
  makes that worse.

What one evaluation costs, a small NixOS system (OpenSSH, documentation on),
`toplevel.drvPath`, one core:

| | |
|---|---|
| CPU | 1.9 s |
| thunks created | 5.7 million |
| environments | 3.9 million |
| attribute sets | 1.6 million |
| bytes allocated | 522 MB |
| peak resident memory | 600 MB (780 MB on all cores) |

Peak memory is about what was allocated: Nix sizes its heap up front and
hardly collects during an evaluation. Memory therefore follows work, and
evaluating less is the way to use less.

## The design

### Named values and records

A **named value** is an attribute reached from a flake's outputs by
selection: `nixosConfigurations.a.config.systemd.units."sshd.service"`. Its
name is that path, under a **root key**: the locked inputs that are not local
sources (nixpkgs at a revision, ...), the system and the evaluation settings.

When a named value is forced while recording, the evaluator writes a
**record** for it to disk:

- what it depended on: files (by what was made of them, below), and other
  named values (by name and the fingerprint of their result);
- its result, when the result is data that can be stored: strings with their
  context, numbers, booleans, null, paths, and attribute sets and lists of
  those. An attribute set is stored shallowly: its names, with each attribute
  a named value of its own. A result that is a function, or a list holding
  values that were never forced, is not stored; the record still holds its
  dependencies.

Records live under the evaluator's cache directory, keyed by root key and
name, a bounded number per name, oldest removed first.

### Checking a record: early cutoff

A record is valid when every dependency is unchanged: each file the same, and
each named dependency itself valid or, re-evaluated, producing a result with
the same fingerprint. This is early cutoff: an edit re-evaluates what read
the edited file, and stops wherever a result comes out the same. Remote
inputs are part of the root key and need no checking.

Files are depended on through what was made of them, not their bytes:
`import` depends on the parsed expression, so an edit to a comment, which
parses to the same expression, invalidates nothing. Positions are part of the
parsed expression only where evaluation can see them (`unsafeGetAttrPos`,
`__curPos`); error messages may change, as the compatibility contract allows.

### Using a record

When evaluation is about to force a named value with a valid record that
holds a result, it takes the result from disk. A stored attribute set becomes
an attribute set whose attributes are named values in turn, each taken from
its own record when that is valid. When one is not, the evaluator evaluates
the real parent, lazily and once, and selects the attribute from it. A stored
derivation is used only while its `.drv` is still in the store.

### Dependencies of shared values

Values are shared: a `let` in `flake.nix`, the module system's `config`, an
attribute set two hosts import. A value can be forced while evaluating one
named value and used, already forced, by another; the reads happened in the
first. If the second does not inherit them, a later edit to what those reads
saw would reuse a stale result. This is the soundness problem the design has
to solve, and the cost of solving it decides what the design is worth:

- While a thunk is forced, a **collector** is active, one per evaluation
  fiber. File reads and uses of named values go into the innermost collector.
- When a thunk finishes and its collector is not empty, the result keeps the
  collected **dependency set**, and the set is merged into the enclosing
  collector.
- When evaluation uses a value that carries a set (looking up a variable,
  selecting an attribute, an argument a builtin looks inside), the set is
  merged into the current collector.
- Sets are interned and hash-consed: a set is a 32-bit id, unions are
  memoized, and most unions are of a set with itself.
- A `Value` is 16 bytes with no spare room, so a forced thunk with a
  non-empty set becomes an indirection to a small heap cell holding the
  result and the set id. Values computed only from remote inputs, which is
  most of nixpkgs, have empty sets and stay as they are.

With per-value sets, what a named value depends on is exact, and the
per-source union goes away: answer reuse becomes the same mechanism, applied
to the outermost named values.

### Memory, and the end of the cap

Package sets and other shared values can always be rebuilt: from disk where
their records hold results, otherwise by evaluating. Keeping them in memory
is then a cache that nothing depends on for correctness, so the evaluator
drops its in-memory values when it grows past its limit instead of exiting.

## What can make it fail

- **Overhead.** 5.7 million thunks and 2.2 million variable lookups in a
  small system: if the indirections and unions cost more than about 10% of a
  cold evaluation, the design needs coarser sets (per environment rather than
  per value) before it pays.
- **Missing a use.** Every way a value's contents reach another (variable
  lookup, selection, `with`, `inherit`, builtins that look inside values:
  `attrNames`, `toJSON`, `deepSeq`, string coercion, `seq`, comparisons)
  must merge the set. A missed one is a wrong `.drv`, not a slow one.
- **Parallel evaluation.** Workers force thunks for each other; the set of a
  thunk a worker finishes reaches whoever waits on it through the result.
- **Granularity in the module system.** Every option's merged value looks at
  every module's definitions to find the ones for it. If dependencies are on
  files, a change to one setting in a host's module is a change to a file
  every option looked at, and every option is evaluated again: only edits
  that parse to the same expression (comments, formatting) and edits to
  files an answer never read are reused. Reusing the untouched options
  needs dependencies below the file, on the parts of a local file's
  expression that evaluation looked at: an attribute set's names, and each
  attribute's own subexpression, by hash. Editing `services.openssh.ports`
  then changes that attribute's subexpression and nothing else a merge of
  another option saw. Remote inputs need none of this, so the events come
  only from the few local files of a configuration. Recording them is the
  part of the prototype that decides whether a settings edit becomes cheap.

## Step 1, measured

`pnix-deps-prototype.patch`, behind `PNIX_DEPS=1`, records only: collectors
in the fiber's evaluation context, sets on values (in the first word for
values whose payload fits in the second, in a side table for the rest), and
reads of local sources as events. A small NixOS system from a local flake,
`toplevel.drvPath`, one core, the same `.drv` in every run:

| | time |
|---|---|
| pnix without the patch | 1.95–2.5 s |
| the patch, recording off | 1.97–2.5 s |
| the patch, recording on | about 11% more |

With recording on: 31 events (the files read from the local flake), 69
distinct sets, 959,000 values carrying a set (424,000 of them in the side
table), 43,000 unions of which 64 were computed rather than found in the
memo. Sets stay few and small, as hoped; the cost is in the side table,
which also is not sound (a copied value loses its set, and an address can be
reused after collection). Strings, lists and functions need room for a set
in the value itself, which removes the side table and its cost.

### Why a side table keyed by address is sound

A set is attached to the thunk that was forced, at its address, and every
use of a forced value goes through `force`, which adds the value's set to
the user's collector. A copy of a value is made by reading it, so the set of
the original reaches the collector of whatever holds the copy, and that
collector ends up on the thunk that produced it. A value inside a list or an
attribute set is reached through the container, whose set covers what built
it. An address reused after a collection keeps a stale set, which only adds
dependencies: a needless evaluation, never a wrong answer. What remains is
a use that bypasses `force`; the oracle over history is what finds those.

## Step 3, measured: answers depend on what they used

`dependencies-per-value.patch` names every event by its source (a read, the
use of a whole tree, the use of metadata), and the evaluator collects, for
each answer, the set used from the start of selecting the installable to
the end of computing the answer; `nix_locked_flake_pnix_deps_of` describes
that set in the format answers were already checked with. A flake with two
NixOS hosts, a shared module and a check that copies the whole repository,
building one host after each commit (every answer compared with a fresh
evaluation by plain `nix`, all identical):

| commit | host a | host b |
|---|---|---|
| host b changes a setting | reused, 0.31 s | evaluated, 1.27 s |
| the shared module changes | evaluated, 1.24 s | evaluated, 1.41 s |
| host a changes only a comment | evaluated, 1.44 s | reused, 0.34 s |
| a new file at the root | reused, 0.33 s | reused, 0.24 s |

With dependencies per source, every one of these commits evaluated both
hosts again (1.1–1.7 s each): the check's use of the whole tree, and every
file any answer read, counted for all of them. Evaluation with the sets
recorded takes as long as without, once statistics are not counted on the
hot path.

## Step 4: dependencies below the file, and values across revisions

A read of a local file is one event, so every value computed from any part
of a host's module depends on the whole module, and the module system
looks at every module for every option. Two changes make a settings edit
cheap.

**Events on what evaluation looked at.** A local file's expression splits
into regions that are evaluated together: an attribute's value, a list
element or a function argument that becomes a thunk is a region of its own;
everything else belongs to the region around it, literals and variable
references included, because they are not thunks and reach their users
directly. Forcing a thunk whose code is in a local file is an event named by
the file, the node and a hash of its region with the lazy children left out
(their own forcing records them); so is evaluating a local function's body
and a local file's top level. Editing `services.openssh.ports` then changes
that attribute's region and nothing else: the attribute names of every
enclosing set are the same, so the merges of every other option still
hold. Positions are part of a region only where evaluation can see them
(`unsafeGetAttrPos`, `__curPos`).

**Values across revisions.** The resident evaluator keeps the values of
named attribute paths (`nixosConfigurations.a.config.services.openssh`) of
the last revisions it evaluated, with their sets; garbage collection between
requests (`f2e5181ed`) bounds what that costs. Forcing a named value in a
new revision first checks its set against the new sources, as answers are
checked; when it holds, the thunk takes the old value instead of being
evaluated.

What is taken has to be safe to use in the new revision. A kept value's set
covers what was evaluated to produce it, not the parts nobody forced: an
unforced thunk or a function inside it closes over the old revision's
environment, and evaluating it later would run the old code. So data is
taken as it is (numbers, strings with their context, paths), an attribute
set is taken as its names, each attribute a named value of its own that is
taken or, when its record does not hold, selected from the new revision's
real value of the set, evaluated lazily and once; a function is never taken.
The module system's `config` is the same value as
`nixosConfigurations.<host>.config`, so modules reading options read the
taken values too.

## Step 4, first half, measured: regions

`dependencies-below-the-file.patch`. The two-host flake again, every answer
compared with a fresh evaluation:

| commit | host a | host b |
|---|---|---|
| host b changes a setting | reused, 0.39 s | evaluated, 1.39 s |
| the shared module changes | evaluated | evaluated |
| host a changes only a comment | reused, 0.35 s | reused, 0.35 s |
| a new file at the root | reused | reused |

The region that stopped holding after the first commit is exactly the
attribute edited (`environment.etc.host` in `hosts/b.nix`); a comment
changes no region. `PNIX_DEPS_DEBUG=1` makes the evaluator say which read
or region no longer holds.

## Step 4, second half, measured: values across revisions

`values-across-revisions.patch`. Names are attribute paths from a flake's
outputs: an attribute set gets a name, and so does every attribute in it,
by the address of its value in the set, so a value is named however it is
reached (`config.x.y` in a module, `mapAttrs` in the module system). The
outputs are named by the checkout, not the revision. Forcing a named value
in a new revision takes its kept value when its set holds; the set's events
name an earlier revision's sources, so they are checked against the source
mounted now for the same checkout.

Two more things made it pay. The evaluator cleared Nix's whole file cache
on every request, so every NixOS module of nixpkgs was imported and
evaluated again; it now keeps the values of files in the store other than
local sources, which cannot change. And when an attribute of a taken set no
longer holds, the set's real value is named too, so what it evaluates can
take kept values of its own.

One host of the two-host flake, a setting changed before each build, every
answer compared with a fresh evaluation (all identical):

| | evaluation after the edit |
|---|---|
| before | 1.0–1.1 s |
| keeping the values of files that cannot change | 0.63–0.66 s |
| and values across revisions | 0.40–0.49 s |

The replay over history found two ways it was wrong at first, both fixed
before it was turned on:

- A record only depends on local sources; the remote inputs it used are
  part of its world but not of its set. A commit that bumped a remote input
  in the lock file reused values computed with the old one. The outputs are
  now named by the checkout and by the locked versions of every input that
  is not local, so nothing is taken across a change to the lock, and what
  was kept under the old lock is dropped.
- Events named the store path of the revision they were recorded in, and
  were checked against the source mounted now for the same checkout. The
  key that matched them still included the revision, so every event
  matched its own revision and held. Events now name the checkout itself:
  an unchanged read or region is the same event in every revision. That
  also stopped dependency sets from growing with history (kept values
  carried their revision's events into the next one), which had made
  evaluation slower with every request, to over a minute after 40.

Names are by address (an attribute set's storage, an attribute's value), so
the named sets of a request are rooted until the next request, when the
names are dropped: an address cannot be freed and reused while it carries a
name. Kept values are copied onto the collected heap and rooted.

What is still evaluated after an edit is what changed, what depends on it,
and the module system's skeleton: about 12,000 named values per request are
functions (option declarations, types, `apply`), which are never taken
because a function closes over the revision it was created in.

Replaying the 40 commits with values kept across revisions: every answer
matched a fresh evaluation, and evaluation took 1.5–3.6 s per commit with no
growth over the replay (1.7–8 s without values kept).

### Found later: values can reach data their set does not cover

Taking values is off by default (`PNIX_KEEP_VALUES=1` turns it on).
After an edit to the value of an option in a module file, `nix eval` of
that option, through one resident evaluator, kept returning the value from
before the edit, and so did the `/etc` derivation built from it; the system
derivation was right only because its answer was reused from its own,
complete set.

A value's set is what its thunk forced while it ran. A thunk can also reach
data through pointers captured when it was made, without forcing anything
that carries their dependencies. In the module system, `mapAttrs (n: v:
v.value) …` makes each option's thunk inside a forcing that read the edited
file, with a pointer to the definition; the option's thunk later follows
the pointer, and the file's region event is in its maker's set, not its
own. Answers are not affected: they take every event their request
collected.

The sound rule is that a thunk's evaluation starts from its creation
context, what its maker had collected when it made it: everything a thunk
can reach was reachable then. That needs a set per thunk. A thunk's two
words are a garbage-collected environment and an expression; the
environment's pointer cannot carry bits the collector does not understand,
so the set goes on the environment (the collector of the forcing that
created it: an environment's contents are fixed when it is made), and an
application thunk made by a primop with a non-empty context becomes a
closure over a two-value environment. Both cost memory on every
environment, which has to be measured, and granularity has to be measured
too: values made inside large forcings depend on more.

`creation-context.patch` does this. An environment records the collector
of the forcing that made it (8 bytes more per environment: plain evaluation
of a nix-darwin system with Home Manager went from 2,370 to 2,530 MiB
resident), forcing a closure starts from its environment's context and its
region, and an application a primop makes while something has been used is
a closure over a two-value environment. On that nix-darwin system,
`path-info` of the system after a settings edit takes 1.32 s with values
taken and 3.22 s without (medians of five); the 0.4–0.5 s measured before
came partly from what the records missed.

It stays off by default, because on real history it costs more than it
saves. Replaying the 40 commits of a multi-host flake, evaluation took
2.1–3.5 s per commit with values kept and 1.5–2.2 s without, and the
evaluator held about 1 GiB more. In 8 commits of 10 nothing was taken: the
commit moved the lock of a remote input, and values are named by the lock of
every remote input, so all of them were dropped. Values pay off only when a
remote input that a value did not use stops dropping it, which needs records
of what each value used from remote inputs.

`nix run .#edit-oracle` is now the gate: it builds a NixOS flake from
pnix's nixpkgs, edits it in generated ways (change a value, add a
definition, wrap it in `mkDefault`, rename the file, edit a file that is
copied to the store), and after each edit asks the evaluator four
questions, in a rotating order, comparing each answer with a fresh
evaluation. Without creation contexts it finds the stale values; with them,
48 answers of 48 are identical, as are 48 of 48 on a nix-darwin system and
on a host of a private multi-host flake, and the 40-commit replay.

What would have caught it is the test this document planned before taking
values by default: generated edits to modules (change a value, add a
definition, rename a file), each followed by evaluating every option and
system, compared with a fresh evaluation. The replay over history compares
only the system's derivation, which is answered from its complete set.

### Found later: a copy from a cache reads nothing

`copies-of-local-files.patch`. Building `.#nix` after `.#pnix` in this
repository, with a patch file edited in between, gave the derivation of the
patch two edits earlier. `fetchToStore` keeps every copy in memory (by
accessor and path) and in its SQLite cache (by fingerprint), and answers a
repeated copy from them without reading. When the first copy of a local
file was made by another request (another installable, another host in the
same revision), the answer that hit the cache read nothing, so it did not
depend on the file, and was reused after the file changed. Plain Nix is
not affected: its process ends with the request.

Files of a source whose reads are recorded are now copied without either
cache, so the reads happen and are recorded; everything else keeps the
caches. Answers moved to store format `v3`, so that none written before is
reused. The replay over history could not see this: it builds one host,
and its commits are clean, so each revision is mounted at its own path.
The test that finds it asks one question that copies a file, then another
that copies the same file, then edits the file and asks the second first.

### Found later: old builds for new sources (2026-12-24)

`record-the-whole-request.patch`. `nix run` of a clean commit ran a program
built from the sources of the day before. Three mistakes, each enough for a
wrong answer:

- **Reads named after another checkout.** Sources are mounted at the store
  path of their content, and the log of what is read there was named after
  the checkout mounted first. An answer for a second checkout with the same
  content (a worktree, a clone) looked for reads under its own name, found
  none, and said it was computed from nothing. It then held for every later
  revision, and was written as the exact answer of each. After a garbage
  collection a few events were there after all: values at reused addresses
  had sets left from earlier requests ("which only adds dependencies", as
  above), and those can be of the second checkout. An answer that named
  only one file of twenty was one of these.
- **A checkout read from another one's working tree.** The accessor mounted
  at a store path stayed there when the path was mounted again
  (`mounts.emplace`), and that of a dirty checkout reads its working tree.
  Once it was edited, another checkout with the old content was evaluated
  from the new files. This needs no reuse: the evaluation itself was wrong.
- **Metadata never recorded.** `call-flake.nix` asked for
  `builtins.__pnixRecordingReads`, a name `builtins` does not have, so no use
  of `rev`, `lastModified` or `narHash` was an event.

**What replaces it.** Answers no longer depend on what values carry. A
request starts with nothing remembered of any local source
(`EvalState::pnixBegin`: work left over from the last request has ended, the
caches of files and values of files are empty, the logs too), and everything
read from the flake's source until the answer is there belongs to the answer,
whichever value it was read for. What stays between requests is what a key
determines: files of the store, and inputs shared under a key made of their
locked references. The use of a shared input is recorded per request; the
other inputs count by their references, used or not.

A flake can also depend on its source without reading it, because it sees the
store path, a hash of all of it. Repeating the path is found where it comes
out (derivations, files, the answer). A use that need not leave it in the
result, such as hashing it, cutting through it or sorting by it, makes the
answer depend on the whole tree (`EvalState::pnixObserve`). A primop counts as
such a use unless it is on the list of those that are not, so one added later
is safe until somebody looks at it. Matching is allowed where it cannot tell
one hash from another: every character and class in the expression accepts all
the characters of a hash or none.

What cannot be said is not kept: no `flake.nix` among the reads, an input
that nothing identifies, something fetched without a lock, lazy trees, values
taken across revisions. The store on disk checks the first by itself, when it
writes and when it reads. A reused answer is not written as the exact answer
of the new revision.

Nor may an answer depend on what an earlier request was allowed. A fresh
evaluation may read the store paths it made or fetched, and no others; an
evaluator that stays has those of earlier requests too, since shared values
lead to them. A path that is only named, by a string without context, a
literal, `..` or a link, is looked up among those of this request
(`EvalState::pnixNamed`). When only an earlier one is known to have been
allowed it, the evaluator does not answer, and the command evaluates itself.

The price is grain. An answer depends on files, not on the regions of their
expressions, so a comment in a file that was read evaluates again. Regions,
sets per value and values across revisions (`PNIX_KEEP_VALUES=1`) are gone:
nothing used the first two but the third, and that had a known wrong answer.

What it costs, `nix path-info --derivation` of a NixOS host of a multi-host
flake (medians of three edits, cold of four; nix-darwin laptop, loaded):

| | plain Nix | before (`17c1424`) | no reuse (`0a03456`) | now |
|---|---|---|---|---|
| cold | 11.6 s | 10.7 s | 10.6 s | 9.9 s |
| an edit to a file it does not read | 10.9 s | 2.3 s | 2.8 s | 0.13 s |
| a comment in a file it reads | 11.1 s | 2.8 s | 3.7 s | 2.3 s |
| an edit to a setting | 13.1 s | 3.1 s | 2.8 s | 2.0 s |

On a small flake with one app a comment in `flake.nix` costs 0.5 s where it
was 0.1 s; every other row is as fast or faster. Without sets per value there
is less to do for each one.

**Why no test saw it.** The edit oracle and the replays had one checkout, in
which no content came twice, and compared no metadata. `nix run .#history`
(`doc/harness.md`) is made of what they left out.

## Step 5: one code path

`one-code-path.patch`. pnix's `nix` used to be `pnix-nix`, a front end in
Rust that recognized some commands and flags, resolved installables
through the evaluator with its own reimplementation of Nix's attribute
path rules, and ran the real `nix` on the result; anything else went to the
real `nix`. Two implementations of what an installable means had to agree,
and every flag and command was a case to keep in step with Nix.

Now `bin/nix` is Nix. `InstallableFlake::toDerivedPaths`, `toApp` (moved
from the `nix` command into libcmd) and `nix eval`'s value first ask the
evaluator, sending what Nix computed for the installable: the flake
reference, fragment, outputs, roles, input overrides and the caller's
settings. The evaluator builds the same `InstallableFlake` and calls the
same function (`nix_pnix_serve` in the C API), with the evaluation cache
off so that evaluation records what an answer depends on. Anything it does
not answer, the command evaluates itself, so errors, lock file updates and
every flag are Nix's own.

Settings are compared by name: a request carries the caller's settings,
and the evaluator answers only when each setting it has is the caller's.
Settings only the `nix` command registers (prompts, telemetry) cannot
change an evaluation that runs without them, so there is no list of
neutral settings to keep in step, apart from those that only shape fetching
and building.

The outputs of a flake are named in `callFlake`; a request may call more
than one flake (Determinate's default flake schemas), so names are cleared
where a request starts, not there. Under `sudo`, `nix` runs again as the
user who ran `sudo` (`nix __pnix-exchange`) to ask that user's evaluator.

`pnix-nix` (818 lines) is gone, and the evaluator lost the requests and the
resolution code only it used (from 1,726 lines to 818).

A nix-darwin system with Home Manager, `nix path-info --derivation` of the
system, five runs each (median), values not taken:

| | unchanged | after an edit to one setting |
|---|---|---|
| plain Nix | 0.12 s (its evaluation cache) | 6.25 s |
| the front end, as deployed before (`36a1d74`) | 0.12 s | 6.05 s |
| one code path | 0.11 s | 2.78 s |

The front end as deployed predates keeping the values of files that cannot
change (step 4), which is most of the difference after an edit.

Answers are kept on disk in format `v2`: answers written by an evaluator
that took values (format `v1`, before taking became opt-in) can depend on
more than they say and are never read, and an evaluator that takes values
keeps its answers apart (`v2-values`), so opting in cannot affect anyone
who does not.

## Step 4C: dependencies per input, and sets that scale

`dependencies-per-input.patch`. An answer depended on every node of the
lock file: a commit that moved any pin, eight in ten commits of a real
configuration, dropped every answer. `callFlake` now computes each node's
share key (its locked attributes and the keys of the nodes its inputs
resolve to; `call-flake.nix` used to compute them for sharing) and gives
each shared input's result an event naming the node and the digest of its
key. An answer records a shared input only if its value carries that
event, and holds while the node's key is the same.

Replaying the same 40 commits of a multi-host flake with values not
taken: 40 answers identical to a fresh evaluation, none different.

Two changes came first, found by the edit oracle, which takes nixpkgs as
a `path:` input. `large-sets-are-unions.patch`: sets were sorted lists
copied on every union, so a value forced over a large local source left
lists behind quadratic in its events, and the evaluator passed 8 GiB on a
small NixOS system (0.8 GiB evaluated plainly); a union past 64 events is
now a node naming its two parts, flattened only where read.
`regions-for-the-locked-flake.patch`: only the flake being locked gets an
event per expression region; any other local source, such as a nixpkgs
checkout, is used as a whole, one event recorded by its store path.

Values across revisions stay opt-in. With them on, the replay took the
system's Nix package from before a commit that moved the pin of the input
that provides it: some kept value that led to the package did not carry
that input's event.

## The test: an oracle over history

The last 40 commits of a private multi-host NixOS flake, replayed in order
against one resident evaluator, building one host's system after each
commit and comparing with a fresh evaluation by plain `nix`: 40 identical,
none different. Commits that did not touch what that host read were
answered in about 0.8 s, the others evaluated in 4–8 s (a commit that bumps
an input changes the lock file, and nothing is reused across that). With
regions, the same 40 commits again matched fresh evaluation, and more of
them were reused (0.5 s instead of 3.7–4 s for commits that touched files
the host reads only in places it does not look at).

For many revisions of real flakes (this repository, public multi-host NixOS
flakes) and generated edits to their modules (change a value, add an option
definition, edit a comment, rename a file), an incremental evaluation must
produce the same `drvPath`s as a fresh one, for every NixOS system and
package. It runs before any of this is turned on by default.

## Order

1. Collectors, dependency sets and indirections in the evaluator, behind a
   setting, recording only. Measure the overhead on nixpkgs and a NixOS
   system, on one core and all.
2. Records on disk for named values, without using them; the oracle checks
   that every record that claims to be valid matches a fresh evaluation.
3. Use the records: answer reuse moves onto them, and the per-source union is
   removed.
4. Use stored results inside evaluation (incremental evaluation), with early
   cutoff; measure a NixOS rebuild after an edit.
5. In-memory values become a bounded cache, and the evaluator stops exiting
   at its memory limit.
