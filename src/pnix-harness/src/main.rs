mod bench;
mod fixture;
mod history;
mod oracle;
mod run;
mod stats;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use run::Nix;

const USAGE: &str = "\
usage: pnix-harness <command> [options]

commands:
  oracle   evaluate nixpkgs and NixOS with the reference and candidate Nix
           and compare every .drv
  bench    time the benchmark suite with the reference and candidate Nix
  history  edit small flakes at random and compare every answer of the
           candidate's resident evaluator with a fresh evaluation by the
           reference

common options:
  --nixpkgs PATH      nixpkgs source tree            (env PNIX_HARNESS_NIXPKGS)
  --reference DIR     bin directory of the reference  (env PNIX_HARNESS_REFERENCE)
  --candidate DIR     bin directory of the candidate  (env PNIX_HARNESS_CANDIDATE)
  --out DIR           output directory (default: pnix-harness-out)

oracle options:
  --systems LIST      comma-separated systems (default: nixpkgs' release systems)
  --chunk-size N      attributes per evaluation chunk (default: 5000)
  --max-chunks N      chunks per system (default: 2; all with --full)
  --full              evaluate every chunk of every system
  --jobs N            parallel evaluations (default: one per 6 GiB of memory)
  --no-nixos          skip the NixOS configurations

bench options:
  --only LIST         comma-separated benchmark names
  --runs N            runs per benchmark, overriding each default
  --full              more runs, larger inputs, and the slow benchmarks
  --offline           skip benchmarks that download from cache.nixos.org
  --substitute ATTR   attribute the substitute benchmark downloads (default: python3)
  --nixpkgs-url URL   locked tarball URL of the nixpkgs tree (env PNIX_HARNESS_NIXPKGS_URL)
  --nixpkgs-narhash H its narHash (env PNIX_HARNESS_NIXPKGS_NARHASH)
  --list              print the benchmarks and exit

history options:
  --steps N           edits, each followed by up to five questions (default: 2000)
  --seed N            the seed; the same one gives the same history (default: 1)
  --jobs N            independent histories at once (default: 4)
";

const COMMON: [&str; 4] = ["nixpkgs", "reference", "candidate", "out"];

pub struct Common {
    pub nixpkgs: PathBuf,
    pub reference: Nix,
    pub candidate: Nix,
    pub out: PathBuf,
}

fn pick(flags: &Flags, flag: &str, env: &str) -> Result<PathBuf, String> {
    flags
        .get(flag)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(env).map(PathBuf::from))
        .ok_or_else(|| format!("--{flag} or {env} is required"))
}

fn out_dir(flags: &Flags) -> Result<PathBuf, String> {
    let out = PathBuf::from(flags.get("out").unwrap_or("pnix-harness-out"));
    let error = |e: std::io::Error| format!("{}: {e}", out.display());
    fs::create_dir_all(&out).map_err(error)?;
    out.canonicalize().map_err(error)
}

impl Common {
    fn from_flags(flags: &Flags) -> Result<Self, String> {
        let pick = |flag: &str, env: &str| pick(flags, flag, env);
        let nixpkgs = pick("nixpkgs", "PNIX_HARNESS_NIXPKGS")?;
        if !nixpkgs.join("ci/eval/chunk.nix").is_file() {
            return Err(format!(
                "{} is not a nixpkgs tree with ci/eval",
                nixpkgs.display()
            ));
        }
        Ok(Self {
            nixpkgs,
            reference: Nix::new("reference", pick("reference", "PNIX_HARNESS_REFERENCE")?)?,
            candidate: Nix::new("candidate", pick("candidate", "PNIX_HARNESS_CANDIDATE")?)?,
            out: out_dir(flags)?,
        })
    }

    pub fn nixes(&self) -> [&Nix; 2] {
        [&self.reference, &self.candidate]
    }
}

pub struct Flags {
    values: HashMap<String, String>,
    switches: HashSet<String>,
}

impl Flags {
    fn parse(args: &[String], valued: &[&str], switches: &[&str]) -> Result<Self, String> {
        let mut flags = Self {
            values: HashMap::new(),
            switches: HashSet::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let name = arg
                .strip_prefix("--")
                .ok_or_else(|| format!("unexpected argument '{arg}'"))?;
            if switches.contains(&name) {
                flags.switches.insert(name.to_owned());
            } else if valued.contains(&name) || COMMON.contains(&name) {
                let value = args
                    .next()
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                flags.values.insert(name.to_owned(), value.clone());
            } else {
                return Err(format!("unknown option --{name}"));
            }
        }
        Ok(flags)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn value_or_env(&self, name: &str, env: &str) -> Option<String> {
        self.get(name)
            .map(str::to_owned)
            .or_else(|| std::env::var(env).ok().filter(|v| !v.is_empty()))
    }

    fn has(&self, name: &str) -> bool {
        self.switches.contains(name)
    }

    fn number(&self, name: &str) -> Result<Option<usize>, String> {
        self.get(name)
            .map(|v| match v.parse::<usize>() {
                Ok(n) if n > 0 => Ok(n),
                _ => Err(format!("--{name} needs a positive integer, got '{v}'")),
            })
            .transpose()
    }

    fn list(&self, name: &str) -> Option<Vec<String>> {
        self.get(name).map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("pnix-harness: {e}");
            ExitCode::from(2)
        }
    }
}

fn dispatch(args: &[String]) -> Result<bool, String> {
    let Some((command, rest)) = args.split_first() else {
        eprint!("{USAGE}");
        return Err("missing command".into());
    };
    match command.as_str() {
        "oracle" => {
            let flags = Flags::parse(
                rest,
                &["systems", "chunk-size", "max-chunks", "jobs"],
                &["no-nixos", "full"],
            )?;
            let common = Common::from_flags(&flags)?;
            let systems = match flags.list("systems") {
                Some(systems) => systems,
                None => oracle::release_systems(&common.nixpkgs)?,
            };
            oracle::run(
                &common,
                &oracle::Options {
                    systems,
                    chunk_size: flags.number("chunk-size")?.unwrap_or(5000),
                    max_chunks: match flags.number("max-chunks")? {
                        Some(n) => Some(n),
                        None if flags.has("full") => None,
                        None => Some(2),
                    },
                    jobs: flags.number("jobs")?.unwrap_or_else(run::default_jobs),
                    nixos: !flags.has("no-nixos"),
                },
            )
        }
        "bench" => {
            let flags = Flags::parse(
                rest,
                &[
                    "only",
                    "runs",
                    "substitute",
                    "nixpkgs-url",
                    "nixpkgs-narhash",
                ],
                &["full", "offline", "list"],
            )?;
            if flags.has("list") {
                bench::list();
                return Ok(true);
            }
            let common = Common::from_flags(&flags)?;
            bench::run(
                &common,
                &bench::Options {
                    only: flags.list("only"),
                    runs: flags.number("runs")?,
                    full: flags.has("full"),
                    offline: flags.has("offline"),
                    substitute: flags.get("substitute").unwrap_or("python3").to_owned(),
                    nixpkgs_tarball: flags
                        .value_or_env("nixpkgs-url", "PNIX_HARNESS_NIXPKGS_URL")
                        .zip(flags.value_or_env("nixpkgs-narhash", "PNIX_HARNESS_NIXPKGS_NARHASH")),
                },
            )
        }
        "history" => {
            let flags = Flags::parse(rest, &["steps", "seed", "jobs"], &[])?;
            history::run(&history::Options {
                steps: flags.number("steps")?.unwrap_or(2000),
                seed: flags.number("seed")?.unwrap_or(1) as u64,
                jobs: flags.number("jobs")?.unwrap_or(4),
                out: out_dir(&flags)?,
                reference: Nix::new(
                    "reference",
                    pick(&flags, "reference", "PNIX_HARNESS_REFERENCE")?,
                )?,
                candidate: Nix::new(
                    "candidate",
                    pick(&flags, "candidate", "PNIX_HARNESS_CANDIDATE")?,
                )?,
            })
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(true)
        }
        other => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}
