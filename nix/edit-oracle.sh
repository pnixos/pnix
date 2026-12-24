set -euo pipefail

if [ $# -gt 1 ]; then
  echo "usage: pnix-edit-oracle [EDITS]" >&2
  exit 2
fi
edits=${1:-12}

work=$(mktemp -d)
cleanup() {
  pkill -f "$work/run" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$work/run" "$work/flake/modules"
cd "$work/flake"

# Two inputs that are not local, as tarballs: a pin bump moves one of them.
release() {
  mkdir -p "$work/releases/$1-$2"
  printf '{ outputs = _: { value = "%s"; }; }\n' "$1-$2" > "$work/releases/$1-$2/flake.nix"
  tar -C "$work/releases" -czf "$work/releases/$1-$2.tar.gz" "$1-$2"
}
for version in 1 2 3; do release a "$version"; release b "$version"; done
pin() {
  sed -i.bak "s|releases/$1-[0-9]*.tar.gz|releases/$1-$2.tar.gz|" flake.nix
  rm -f flake.nix.bak
  git add -A
  PNIX_EVALD=0 "$PNIX_EDIT_ORACLE_REFERENCE" flake update "$1" 2>/dev/null
  git add -A
}

cat > flake.nix <<EOF
{
  inputs.nixpkgs.url = "path:$PNIX_EDIT_ORACLE_NIXPKGS";
  inputs.a.url = "file://$work/releases/a-1.tar.gz";
  inputs.b.url = "file://$work/releases/b-1.tar.gz";
  outputs = { nixpkgs, a, b, ... }: {
    nixosConfigurations.machine = nixpkgs.lib.nixosSystem {
      specialArgs = { inherit a b; };
      modules = [
        ./modules/edit.nix
        ./modules/copy.nix
        ./modules/inputs.nix
        {
          nixpkgs.hostPlatform = "x86_64-linux";
          boot.loader.grub.enable = false;
          fileSystems."/" = { device = "none"; fsType = "tmpfs"; };
          system.stateVersion = "26.05";
        }
      ];
    };
  };
}
EOF
printf '{ environment.etc."pnix-copy".source = ./copied.txt; }\n' > modules/copy.nix
printf '{ a, b, ... }: { environment.variables.PNIX_A = a.value; environment.etc."pnix-b".text = b.value; }\n' > modules/inputs.nix
echo 0 > modules/copied.txt
printf '{ imports = [ ./a.nix ]; }\n' > modules/edit.nix
printf '{ environment.variables.PNIX_EDIT = "0"; }\n' > modules/a.nix
git init -q
git add -A
PNIX_EVALD=0 "$PNIX_EDIT_ORACLE_REFERENCE" flake lock 2>/dev/null
git add -A

config=.#nixosConfigurations.machine.config
questions=(
  "$config.environment.variables.PNIX_EDIT"
  "$config.environment.variables"
  "$config.environment.variables.PNIX_A"
  "$config.environment.etc.\"pnix-b\".text"
  "$config.system.build.etc.drvPath"
  "$config.system.build.toplevel.drvPath"
)

# As it is used: answers kept and reused. PNIX_KEEP_VALUES=1 in the
# environment checks values kept across revisions instead.
export XDG_RUNTIME_DIR=$work/run PNIX_EVALD_CACHE=$work/run/cache
same=0 different=0
for i in $(seq 1 "$edits"); do
  if [ -f modules/a.nix ]; then current=a; other=b; else current=b; other=a; fi
  if [ $((i % 4)) = 0 ]; then
    rm "modules/$current.nix"
    current=$other
  fi
  printf '{ imports = [ ./%s.nix ]; }\n' "$current" > modules/edit.nix
  case $((i % 3)) in
    0) printf '{ environment.variables.PNIX_EDIT = "%s"; }\n' "$i" ;;
    1) printf '{ environment.variables.PNIX_EDIT = "%s"; environment.variables.PNIX_OTHER = "o"; }\n' "$i" ;;
    2) printf '{ lib, ... }: { environment.variables.PNIX_EDIT = lib.mkDefault "%s"; }\n' "$i" ;;
  esac > "modules/$current.nix"
  if [ $((i % 2)) = 0 ]; then echo "$i" > modules/copied.txt; fi
  git add -A
  case $((i % 5)) in
    1) pin a $((i % 3 + 1)) ;;
    3) pin b $((i % 3 + 1)) ;;
  esac

  rotate=$((i % ${#questions[@]}))
  for question in "${questions[@]:rotate}" "${questions[@]:0:rotate}"; do
    got=$("$PNIX_EDIT_ORACLE_CANDIDATE" eval --json "$question" 2>&1 | tail -1) || true
    want=$(PNIX_EVALD=0 "$PNIX_EDIT_ORACLE_REFERENCE" eval --json "$question" 2>&1 | tail -1) || true
    if [ "$got" = "$want" ]; then
      same=$((same + 1))
    else
      different=$((different + 1))
      echo "edit $i: ${question#"$config".}: pnix $got, fresh evaluation $want" >&2
    fi
  done
done

echo "edit-oracle: $same answers identical to a fresh evaluation, $different different"
[ "$different" = 0 ]
