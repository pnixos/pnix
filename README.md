# pnix

A faster Nix, and PnixOS: a minimal OS that boots straight into Hyprland.

## Try PnixOS

On x86_64 Linux with KVM (Arch/Omarchy: `sudo pacman -S qemu-desktop edk2-ovmf`):

```
curl -fsSLO https://git.borodutch.com/pnixos/pnix/raw/branch/main/pnixos/vm.sh
sh vm.sh --fresh
```

`vm.sh` downloads the latest image (about 900 MB) from cache.pnix.dev into
`~/.cache/pnixos` and boots it in a window from a 16 GB virtual USB stick.
`--fresh` starts from a blank stick, so you see the first boot; without it the
stick keeps its `/home` and downloaded apps from the last run, and the image is
downloaded again only when a newer one is published. The welcome notification
says how many seconds after the kernel started the desktop was ready.

Click into the window and press Ctrl+Alt+G so SUPER shortcuts reach PnixOS
(press it again to release). SUPER + K lists the keybindings, SUPER + RETURN
opens a terminal, and SUPER + SHIFT + B starts LibreWolf, which is downloaded
the first time. If the window stays black, replace `virtio-vga-gl` with
`virtio-vga` and `gl=on` with `gl=off` at the end of `vm.sh`.

pnix builds Determinate's Nix (`nix-src`, a flake input) with its own patches.
Its `nix` hands flake builds and raw evaluations to a resident evaluator,
`pnix-evald`, which reuses unchanged flake inputs and package sets between
commands, and its store asks binary caches about everything a build needs at
once instead of one dependency level at a time. Every change is checked by an
oracle that compares `.drv` files against upstream Nix across nixpkgs, so the
binary cache stays usable.

```
nix build .#pnix                pnix's Nix (bin/nix through the evaluator)
nix build .#nix                  pnix's Nix without the evaluator
nix run .#oracle                 compare .drv files against upstream Nix
nix run .#history                compare the evaluator's answers over random edits with fresh ones
nix run .#bench                  benchmark against upstream Nix
nix run .#cache-push -- DIR      sign pnix's packages into a static binary cache
nix flake check                  build, test, lint and format checks
```

`nixosModules.fast` (and `darwinModules.fast` for nix-darwin) shares a
system's package set with every other system that imports the same nixpkgs
with the same platform, `nixpkgs.config` and named overlays, in one
evaluation or across evaluations in the resident evaluator; it also builds
systemd unit trees in one process. The system is the same as without it.

`nixosModules.evaluator` keeps warm evaluators for services and CI jobs.

PnixOS: `lib.pnixos.nixosSystem { system; modules; }`, with the modules
`nixosModules.pnixos` (all of the below), `pnixos-slim`, `pnixos-fast`,
`pnixos-desktop` and `pnixos-cache`; `pnixos-image` and
`pnixos-installer` build an installable disk image and the ISO that writes it.
`pnixos-rebuild` rebuilds a PnixOS machine from `/etc/pnixos`.

[pnix.dev](https://pnix.dev) is `site/`: static pages over an ASCII swarm that
`site/swarm/` draws in WebAssembly (`site/build.sh` builds it), published to
GitHub Pages by `.github/workflows/pages.yml`.

Bare PnixOS (`pnixos/bare/`) drops the NixOS module system and systemd: the
whole OS is one attrset ([desktop.nix](pnixos/bare/desktop.nix)), booted as a
unified kernel image, a busybox-only initrd and busybox init, with the store as
a squashfs partition. On first boot it turns the rest of the stick into a
`pnix-data` partition that keeps a writable layer over the store, Nix's
database and `/home`. To put it on a USB stick (UEFI, Secure Boot off):

```
nix build .#packages.x86_64-linux.image   or aarch64-linux
pnixos/flash.sh                          list external disks
pnixos/flash.sh result disk4             write it (macOS disk4, Linux sdb)
pnixos/vm.sh [--fresh] [IMAGE]           or try it in QEMU/KVM on x86_64 Linux;
                                          without IMAGE it downloads the latest one
```

It boots into Hyprland set up like Omarchy: its keybindings (SUPER + K lists
them), a top bar and web apps (SUPER + SHIFT + Y for YouTube, A for ChatGPT,
...) that each get their own LibreWolf profile. LibreWolf isn't in the image:
the first time it starts, Nix (upstream Nix for now, not pnix's) downloads it
from cache.pnix.dev. Wired networks connect on their own; for Wi-Fi press
SUPER + CTRL + N. The welcome notification says how many seconds after the
kernel started the desktop was ready, and whether this was the first boot;
`dmesg | grep pnix:` shows each boot stage.

Decisions and measurements: [doc/design.md](doc/design.md),
[doc/research.md](doc/research.md), [doc/phase1.md](doc/phase1.md),
[doc/phase2.md](doc/phase2.md), [doc/phase3.md](doc/phase3.md),
[doc/harness.md](doc/harness.md).
