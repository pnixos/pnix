//! The oracle over random histories: small flakes in several checkouts are
//! edited at random, and every answer of the resident evaluator is compared
//! with a fresh, plain evaluation. Contents are drawn from small sets, so
//! that the same content comes back, in another checkout or later, which is
//! when an evaluator can mistake one source for another.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::run::{Nix, write_conf};

pub struct Options {
    pub steps: usize,
    pub seed: u64,
    pub jobs: usize,
    pub out: PathBuf,
    pub reference: Nix,
    pub candidate: Nix,
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap_or(0)
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

/// What a flake computes, by name: each reads its source in another way.
/// All are strings, asked for as values and as derivations.
const FACTS: &[(&str, &str)] = &[
    ("constant", "constant"),
    ("file", "builtins.readFile ./value.txt"),
    ("fileOfSelf", r#"builtins.readFile (self + "/value.txt")"#),
    ("fileOfString", r#"builtins.readFile "${self}/value.txt""#),
    ("hashOfFile", r#"builtins.hashFile "sha256" ./value.txt"#),
    ("copied", r#""${./proto}""#),
    ("copiedFile", r#""${./value.txt}""#),
    (
        "filtered",
        r#""${builtins.path { path = ./proto; name = "filtered"; filter = p: _: baseNameOf p != "y"; }}""#,
    ),
    (
        "filteredByFile",
        r#""${builtins.path { path = ./dir; name = "by-file"; filter = p: _: baseNameOf p != "a" || builtins.readFile ./value.txt == "v1\n"; }}""#,
    ),
    (
        "filterSource",
        r#""${builtins.filterSource (p: t: t != "directory" && baseNameOf p != "b") ./dir}""#,
    ),
    ("directory", "builtins.toJSON (builtins.readDir ./dir)"),
    ("root", "builtins.toJSON (builtins.readDir ./.)"),
    ("exists", "builtins.toJSON (builtins.pathExists ./dir/a)"),
    ("kind", "builtins.readFileType ./odd"),
    ("linked", "builtins.readFile ./link"),
    ("module", "common.value"),
    ("moduleLazy", "common.other"),
    ("moduleAgain", "(import ./nix/mod.nix).value"),
    ("scoped", "scopedImport { given = \"g\"; } ./nix/scoped.nix"),
    (
        "json",
        "(builtins.fromJSON (builtins.readFile ./data.json)).x",
    ),
    (
        "tried",
        "builtins.toJSON (builtins.tryEval (import ./nix/maybe.nix))",
    ),
    ("triedAgain", "builtins.toJSON maybe.success"),
    ("whole", r#""${self}""#),
    ("wholeAgain", r#""${./.}""#),
    ("outPath", "self.outPath"),
    ("text", "toString ./value.txt"),
    (
        "discarded",
        r#"builtins.unsafeDiscardStringContext "${self}/x""#,
    ),
    ("cut", "builtins.substring 11 8 here"),
    ("cutAfter", "builtins.substring 43 100 (toString ./dir)"),
    ("hashed", r#"builtins.hashString "sha256" here"#),
    (
        "matched",
        r#"builtins.toJSON (builtins.match "/nix/store/(.).*" here)"#,
    ),
    ("split", r#"builtins.toJSON (builtins.split "a" here)"#),
    (
        "replaced",
        r#"builtins.replaceStrings [ "a" "b" "c" ] [ "" "" "" ] here"#,
    ),
    (
        "matchedAny",
        r#"builtins.toJSON (builtins.match "/.{3}/.{5}/.{32}-(.*)" here)"#,
    ),
    (
        "matchedPart",
        r#"builtins.toJSON (builtins.match ".{14}(.{4}).*" here)"#,
    ),
    (
        "beginsWithSlash",
        r#"builtins.toJSON (builtins.substring 0 1 (baseNameOf here) == "/")"#,
    ),
    (
        "beginsElsewhere",
        r#"builtins.toJSON (builtins.substring 0 20 here == "/usr/share/dictionary")"#,
    ),
    (
        "firstOfHash",
        r#"builtins.toJSON (builtins.filter (c: builtins.substring 11 1 here == c) [ "0" "1" "2" "3" "4" "5" "6" "7" "8" "9" "a" "b" "c" "d" "f" "g" ])"#,
    ),
    (
        "secondIsNot",
        r#"builtins.toJSON (builtins.filter (c: c != builtins.substring 12 1 here) [ "h" "i" "j" "k" "l" "m" "n" "p" "q" "r" "s" "v" "w" "x" "y" "z" ])"#,
    ),
    (
        "splitPath",
        r#"builtins.toJSON (builtins.length (builtins.split "/" here))"#,
    ),
    (
        "splitPart",
        r#"builtins.toJSON (builtins.head (builtins.split "[0-9a-z]{20}" (toString ./proto)))"#,
    ),
    (
        "replacedSlash",
        r#"builtins.toJSON (builtins.stringLength (builtins.replaceStrings [ "/" ] [ "" ] here))"#,
    ),
    (
        "replacedEmpty",
        r#"builtins.substring 11 9 (builtins.replaceStrings [ "" ] [ "." ] here)"#,
    ),
    (
        "contextNames",
        r#"builtins.hashString "sha256" (builtins.toJSON (builtins.attrNames (builtins.getContext (builtins.substring 0 0 "${self}"))))"#,
    ),
    (
        "order",
        r#"builtins.concatStringsSep " " (map (p: if p == here then "here" else p) (builtins.sort builtins.lessThan [ here "/nix/store/9" "/nix/store/h" "/nix/store/q" ]))"#,
    ),
    (
        "names",
        r#"builtins.concatStringsSep " " (builtins.attrValues { ${here} = "here"; "/nix/store/9" = "9"; "/nix/store/h" = "h"; "/nix/store/q" = "q"; })"#,
    ),
    (
        "listed",
        r#"builtins.concatStringsSep " " (builtins.attrValues (builtins.listToAttrs (map (name: { inherit name; value = if name == here then "here" else name; }) [ here "/nix/store/9" "/nix/store/h" "/nix/store/q" ])))"#,
    ),
    (
        "context",
        r#"builtins.toJSON (builtins.getContext "${self}")"#,
    ),
    (
        "named",
        r#""${builtins.path { path = ./proto; name = "n-" + builtins.substring 11 5 here; }}""#,
    ),
    (
        "namedWhole",
        r#""${builtins.path { path = ./proto; name = baseNameOf here; }}""#,
    ),
    ("rev", r#"self.rev or "none""#),
    (
        "shortRev",
        r#"self.shortRev or (self.dirtyShortRev or "none")"#,
    ),
    ("clean", "builtins.toJSON (self ? rev)"),
    ("modified", "builtins.toJSON self.lastModified"),
    ("narHash", "self.sourceInfo.narHash"),
    (
        "infoNames",
        "builtins.toJSON (builtins.attrNames self.sourceInfo)",
    ),
    (
        "position",
        r#"builtins.toJSON (builtins.unsafeGetAttrPos "value" common).line"#,
    ),
    ("ownPosition", "builtins.toJSON __curPos.line"),
    (
        "written",
        r#""${builtins.toFile "written" (builtins.readFile ./value.txt)}""#,
    ),
    ("writtenText", r#""${builtins.toFile "written" here}""#),
    (
        "closure",
        r#"builtins.toJSON (map (x: baseNameOf x.key) (builtins.genericClosure { startSet = [ { key = toString ./nix/mod.nix; } ]; operator = x: map (n: { key = toString (./dir + "/${n}"); }) (builtins.attrNames (builtins.readDir ./dir)); }))"#,
    ),
    ("dep", "dep.value"),
    ("depSource", r#""${dep}""#),
    ("depRev", r#"dep.rev or "none""#),
    ("depInputs", "builtins.toJSON inputs.dep.lastModified"),
    ("follower", "follower.value"),
    ("sub", "sub.value"),
    ("subUp", "sub.source"),
    ("plain", r#"builtins.readFile (plain + "/x")"#),
    ("plainSource", r#""${plain}""#),
    ("far", "far.value"),
    (
        "joined",
        "constant + common.value + dep.value + builtins.readFile ./value.txt",
    ),
    ("isDep", "builtins.toJSON (self.outPath == dep.outPath)"),
    ("isPlain", "builtins.toJSON (here == \"${plain}\")"),
];

/// Outputs of the flake in `inner/`, which reads above itself, and names
/// the source of an input it does not have: an evaluation that did not fetch
/// it may not read it, though the evaluator did for another flake.
const INNER: &[(&str, &str)] = &[
    ("own", "builtins.readFile ./v"),
    ("above", "builtins.readFile ../value.txt"),
    ("copy", r#""${../proto}""#),
    (
        "foreignExists",
        r#"builtins.toJSON (builtins.pathExists "FOREIGN/x")"#,
    ),
    ("foreignRead", r#"builtins.readFile "FOREIGN/x""#),
    (
        "foreignLiteral",
        "builtins.toJSON (builtins.pathExists FOREIGN/x)",
    ),
    (
        "foreignAppended",
        r#"builtins.toJSON (builtins.pathExists (/. + "FOREIGN/x"))"#,
    ),
    (
        "foreignLinked",
        "builtins.toJSON (builtins.pathExists ./foreign/x)",
    ),
    (
        "foreignCopied",
        r#""${builtins.path { path = "FOREIGN"; name = "foreign"; }}""#,
    ),
    (
        "foreignContext",
        r#"builtins.readFile (builtins.appendContext "FOREIGN/x" { "FOREIGN".path = true; })"#,
    ),
];

const DEFAULT_KINDS: &[&str] = &["packages", "checks", "devShells"];

fn system() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-darwin",
        ("x86_64", "macos") => "x86_64-darwin",
        ("aarch64", _) => "aarch64-linux",
        _ => "x86_64-linux",
    }
}

/// Files that change, each with the contents it can have; "" is no file, and
/// "->x" a link to x.
const FILES: &[(&str, &[&str])] = &[
    ("value.txt", &["v1\n", "v2\n", "v3\n"]),
    ("proto/x", &["one\n", "two\n", "three\n"]),
    ("proto/y", &["one\n", "two\n", ""]),
    ("dir/a", &["", "a\n"]),
    ("dir/b", &["", "b\n", "bb\n"]),
    ("dir/c/d", &["", "d\n"]),
    ("odd", &["file\n", "->dir", "->value.txt"]),
    ("link", &["->value.txt", "->proto/x"]),
    (
        "data.json",
        &["{\"x\":\"1\"}", "{\"x\":\"2\"}", "{ \"x\": \"1\" }"],
    ),
    (
        "nix/mod.nix",
        &[
            "{ value = \"m1\"; other = import ./other.nix; }\n",
            "{ value = \"m2\"; other = import ./other.nix; }\n",
            "# a comment\n{ value = \"m1\"; other = import ./other.nix; }\n",
            "{ other = \"here\"; value = builtins.readFile ../value.txt; }\n",
        ],
    ),
    (
        "nix/other.nix",
        &["\"o1\"\n", "\"o2\"\n", "builtins.readFile ../proto/x\n"],
    ),
    ("nix/scoped.nix", &["given + \"1\"\n", "given + \"2\"\n"]),
    (
        "nix/maybe.nix",
        &[
            "\"fine\"\n",
            "throw \"no\"\n",
            "\"fine too\"\n",
            "assert builtins.readFile ../value.txt == \"v1\\n\"; \"v1\"\n",
        ],
    ),
    ("sub/v", &["s1", "s2"]),
    ("inner/v", &["i1", "i2"]),
    (
        "bin/run.sh",
        &["#!/bin/sh\necho 1 \"$0\"\n", "#!/bin/sh\necho 2 \"$0\"\n"],
    ),
    ("README", &["", "read\n", "me\n"]),
];

const CONSTANTS: usize = 3;
const COMMENTS: usize = 3;

type Content = BTreeMap<String, String>;

struct Tree {
    dir: PathBuf,
    /// How a command names it.
    reference: String,
    git: bool,
    content: Content,
}

pub struct Outcome {
    pub asked: usize,
    pub different: usize,
    pub how: BTreeMap<String, usize>,
}

struct World<'a> {
    options: &'a Options,
    label: String,
    random: Random,
    base: PathBuf,
    conf: PathBuf,
    trees: Vec<Tree>,
    outcome: Outcome,
    done: Vec<String>,
    /// Questions that are asked again and again, so that their answers are
    /// there to be reused.
    usual: Vec<Question>,
}

#[derive(Clone)]
struct Question {
    tree: usize,
    /// The command line after `nix`.
    line: Vec<String>,
    /// Where `truth` has the answer, unless it has to be asked for.
    place: Option<Vec<&'static str>>,
}

/// Listens where evaluators of other versions do, as one that is still there
/// after an update, and answers every request wrongly.
fn impostor(run: &Path) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let path = run.join(format!("pnix-evald-{}.sock", unsafe { libc::getuid() }));
    let listener = std::os::unix::net::UnixListener::bind(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = BufReader::new(&stream).read_line(&mut String::new());
            let _ =
                (&stream).write_all(b"ok\t{\"ok\":{\"json\":\"\\\"an older evaluator\\\"\"}}\n");
        }
    });
    Ok(())
}

fn is_impostor(path: &Path) -> bool {
    path.file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.matches('-').count() == 2)
}

fn text(command: &mut Command) -> Result<String, String> {
    let shown = format!("{command:?}");
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{shown}: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    } else {
        Err(format!(
            "{shown}: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        ))
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    text(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=oracle",
                "-c",
                "user.email=oracle@localhost",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null"),
    )
}

fn write(dir: &Path, name: &str, contents: &str) -> Result<(), String> {
    let path = dir.join(name);
    let error = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.is_dir() {
            fs::remove_dir_all(&path).map_err(error)?;
        } else {
            fs::remove_file(&path).map_err(error)?;
        }
    }
    if contents.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(error)?;
    }
    if let Some(target) = contents.strip_prefix("->") {
        return symlink(target, &path).map_err(error);
    }
    fs::write(&path, contents).map_err(error)?;
    if name.ends_with(".sh") {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(error)?;
    }
    Ok(())
}

impl World<'_> {
    fn flake(&self, constant: usize, comment: usize, far: usize) -> String {
        let base = self.base.display();
        let system = system();
        let comments = "    # a line that means nothing\n".repeat(comment);
        let facts: String = FACTS
            .iter()
            .map(|(name, body)| format!("      {name} = {body};\n"))
            .collect();
        format!(
            r##"{{
  inputs.dep.url = "git+file://{base}/dep";
  inputs.follower.url = "git+file://{base}/follower";
  inputs.follower.inputs.dep.follows = "dep";
  inputs.sub.url = "path:./sub";
  inputs.plain = {{ url = "path:{base}/plain"; flake = false; }};
  inputs.far.url = "file://{base}/far-{far}.tar.gz";
  outputs = inputs@{{ self, dep, follower, sub, plain, far }}: let
{comments}    constant = "k{constant}";
    here = toString ./.;
    common = import ./nix/mod.nix;
    maybe = builtins.tryEval (import ./nix/maybe.nix);
    facts = {{
{facts}    }};
    derivations = kind: {{
      {system} = builtins.mapAttrs (name: value: derivation {{
        name = "${{kind}}-${{name}}";
        system = "{system}";
        builder = "/bin/sh";
        inherit value;
      }}) facts;
    }};
    kinds = {{
      packages = derivations "packages";
      checks = derivations "checks";
      devShells = derivations "devShells";
    }};
  in kinds // {{
    values = facts;
    apps.{system}.copied = {{ type = "app"; program = "${{./bin}}/run.sh"; }};
    apps.{system}.ofSelf = {{ type = "app"; program = "${{self}}/bin/run.sh"; }};
    truth = {{
      values = facts;
      apps = builtins.mapAttrs (_: app: app.program) self.apps.{system};
    }} // builtins.mapAttrs (_: kind: builtins.mapAttrs (_: d: d.drvPath) kind.{system}) kinds;
  }};
}}
"##
        )
    }

    fn nix(&self, nix: &Nix, plain: bool) -> Command {
        let cache = self.base.join(if plain { "cache-plain" } else { "cache" });
        let mut command = nix.command("nix", &self.conf, &cache);
        command
            .current_dir(&self.base)
            .env("XDG_RUNTIME_DIR", self.base.join("run"))
            .env("TMPDIR", self.base.join("run"))
            .env("PNIX_EVALD_CACHE", self.base.join("run/answers"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        if plain {
            command
                .env("PNIX_EVALD", "0")
                .args(["--option", "eval-cache", "false"]);
        } else {
            command.env_remove("PNIX_EVALD");
        }
        command
    }

    fn new(options: &Options, number: usize) -> Result<World<'_>, String> {
        // Short, since a socket's path has to be.
        let base = std::env::temp_dir()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let base = if base.as_os_str().len() > 40 {
            PathBuf::from("/tmp")
                .canonicalize()
                .map_err(|e| e.to_string())?
        } else {
            base
        };
        let base = base.join(format!("pnix-h{}-{number}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("run")).map_err(|e| format!("{}: {e}", base.display()))?;
        let conf = write_conf(&base)?;
        let seed = options.seed.wrapping_add(number as u64);
        let mut world = World {
            options,
            label: format!("seed {seed}"),
            random: Random(seed),
            base,
            conf,
            trees: Vec::new(),
            outcome: Outcome {
                asked: 0,
                different: 0,
                how: BTreeMap::new(),
            },
            done: Vec::new(),
            usual: Vec::new(),
        };
        world.prepare()?;
        impostor(&world.base.join("run"))?;
        Ok(world)
    }

    fn prepare(&mut self) -> Result<(), String> {
        let base = self.base.clone();
        for n in 1..=3 {
            let name = format!("far-{n}");
            write(
                &base,
                &format!("{name}/flake.nix"),
                &format!("{{ outputs = _: {{ value = \"far {n}\"; }}; }}\n"),
            )?;
            text(
                Command::new("tar")
                    .arg("-C")
                    .arg(&base)
                    .arg("-czf")
                    .arg(base.join(format!("{name}.tar.gz")))
                    .arg(&name),
            )?;
        }
        write(&base, "plain/x", "plain 1\n")?;
        write(
            &base,
            "dep/flake.nix",
            "{ outputs = { self }: { value = builtins.readFile ./v; }; }\n",
        )?;
        write(&base, "dep/v", "dep 1\n")?;
        write(
            &base,
            "follower/flake.nix",
            &format!(
                "{{ inputs.dep.url = \"git+file://{}/dep\"; outputs = {{ self, dep }}: {{ value = \"follows \" + dep.value + builtins.readFile ./v; }}; }}\n",
                base.display()
            ),
        )?;
        write(&base, "follower/v", "follower 1\n")?;
        for repository in ["dep", "follower"] {
            let dir = base.join(repository);
            git(&dir, &["init", "-q", "-b", "main"])?;
            git(&dir, &["add", "-A"])?;
            if repository == "dep" {
                git(&dir, &["commit", "-qm", "1"])?;
            }
        }
        let options = self.options;
        text(
            self.nix(&options.reference, true)
                .args(["flake", "lock"])
                .arg(base.join("follower")),
        )?;
        git(&base.join("follower"), &["add", "-A"])?;
        git(&base.join("follower"), &["commit", "-qm", "1"])?;

        let mut content: Content = FILES
            .iter()
            .map(|(name, contents)| ((*name).to_owned(), contents[0].to_owned()))
            .collect();
        content.insert("flake.nix".into(), self.flake(0, 0, 1));
        content.insert(
            "sub/flake.nix".into(),
            "{ outputs = { self }: { value = builtins.readFile ./v; source = \"${self}\"; }; }\n"
                .into(),
        );
        let first = base.join("t0");
        for (name, contents) in &content {
            write(&first, name, contents)?;
        }
        git(&first, &["init", "-q", "-b", "main"])?;
        git(&first, &["add", "-A"])?;
        text(
            self.nix(&options.reference, true)
                .args(["flake", "lock"])
                .arg(&first),
        )?;
        let lock = fs::read_to_string(first.join("flake.lock")).map_err(|e| e.to_string())?;
        content.insert("flake.lock".into(), lock);
        let mut source = self.nix(&options.reference, true);
        source.args(["eval", "--raw"]);
        source.arg(format!("{}#values.plainSource", first.display()));
        let foreign = text(&mut source)?;
        let values: String = INNER
            .iter()
            .map(|(name, body)| format!("    {name} = {};\n", body.replace("FOREIGN", &foreign)))
            .collect();
        for (name, contents) in [
            (
                "inner/flake.nix",
                format!("{{ outputs = {{ self }}: {{ values = {{\n{values}  }}; }}; }}\n"),
            ),
            ("inner/foreign", format!("->{foreign}")),
        ] {
            write(&first, name, &contents)?;
            content.insert(name.into(), contents);
        }
        git(&first, &["add", "-A"])?;
        git(&first, &["commit", "-qm", "1"])?;
        git(&first, &["worktree", "add", "-q", "../t1"])?;
        git(&base, &["clone", "-q", "t0", "t2"])?;
        git(&base, &["clone", "-q", "t0", "t3"])?;
        fs::remove_dir_all(base.join("t3/.git")).map_err(|e| e.to_string())?;
        self.trees = (0..4)
            .map(|n| {
                let dir = base.join(format!("t{n}"));
                Tree {
                    reference: match n {
                        0 | 1 => dir.display().to_string(),
                        2 => format!("git+file://{}", dir.display()),
                        _ => format!("path:{}", dir.display()),
                    },
                    git: n < 3,
                    dir,
                    content: content.clone(),
                }
            })
            .collect();
        Ok(())
    }

    fn put(&mut self, tree: usize, content: Content) -> Result<(), String> {
        let old = &self.trees[tree];
        // Links and directories take each other's place, so all goes first.
        for (name, contents) in &old.content {
            if content.get(name) != Some(contents) {
                write(&old.dir, name, "")?;
            }
        }
        for (name, contents) in &content {
            if old.content.get(name) != Some(contents) {
                write(&old.dir, name, contents)?;
            }
        }
        if old.git {
            git(&old.dir, &["add", "-A"])?;
        }
        self.trees[tree].content = content;
        Ok(())
    }

    fn update_lock(&mut self, tree: usize, inputs: &[&str]) -> Result<(), String> {
        let options = self.options;
        let mut command = self.nix(&options.reference, true);
        command.args(["flake", "update"]).args(inputs);
        command.arg("--flake").arg(&self.trees[tree].reference);
        text(&mut command)?;
        let t = &mut self.trees[tree];
        let lock = fs::read_to_string(t.dir.join("flake.lock")).map_err(|e| e.to_string())?;
        t.content.insert("flake.lock".into(), lock);
        if t.git {
            git(&t.dir, &["add", "-A"])?;
        }
        Ok(())
    }

    fn edit(&mut self) -> Result<String, String> {
        let tree = self.random.below(self.trees.len());
        let content = self.trees[tree].content.clone();
        let clean = |trees: &[Tree]| -> Result<bool, String> {
            Ok(git(&trees[tree].dir, &["status", "--porcelain"])?.is_empty())
        };
        Ok(match self.random.below(100) {
            0..=44 => {
                let (name, contents) = *self.random.pick(FILES);
                let contents = *self.random.pick(contents);
                let mut content = content;
                content.insert(name.to_owned(), contents.to_owned());
                self.put(tree, content)?;
                format!("t{tree}: {name} = {contents:?}")
            }
            45..=56 => {
                let (constant, comment) =
                    (self.random.below(CONSTANTS), self.random.below(COMMENTS));
                let far = 1 + self.random.below(3);
                let mut content = content;
                content.insert("flake.nix".into(), self.flake(constant, comment, far));
                self.put(tree, content)?;
                self.update_lock(tree, &["far"])?;
                format!("t{tree}: flake.nix {constant} {comment} {far}")
            }
            57..=72 => {
                let from = self.random.below(self.trees.len());
                let content = self.trees[from].content.clone();
                self.put(tree, content)?;
                format!("t{tree}: the content of t{from}")
            }
            73..=84 if self.trees[tree].git => {
                if clean(&self.trees)? {
                    return Ok(format!("t{tree}: nothing to commit"));
                }
                git(&self.trees[tree].dir, &["commit", "-qm", "step"])?;
                format!("t{tree}: committed")
            }
            85..=88 => {
                let input = *self.random.pick(&["dep", "follower", "plain"]);
                let n = 1 + self.random.below(3);
                let base = self.base.clone();
                if input == "plain" {
                    write(&base, "plain/x", &format!("plain {n}\n"))?;
                } else {
                    let dir = base.join(input);
                    write(&dir, "v", &format!("{input} {n}\n"))?;
                    git(&dir, &["add", "-A"])?;
                    if !git(&dir, &["status", "--porcelain"])?.is_empty() {
                        git(&dir, &["commit", "-qm", "step"])?;
                    }
                }
                self.update_lock(tree, &[input])?;
                format!("t{tree}: {input} moved to {n}")
            }
            89..=91 => {
                self.stop()?;
                "the evaluator stopped".into()
            }
            _ => "nothing".into(),
        })
    }

    /// Stops the evaluator, after noting how it answered.
    fn stop(&mut self) -> Result<(), String> {
        let run = self.base.join("run");
        for entry in fs::read_dir(&run).map_err(|e| e.to_string())?.flatten() {
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("sock") if is_impostor(&path) => {}
                Some("sock") => {
                    use std::io::{Read, Write};
                    let mut refusal = String::new();
                    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&path) {
                        let _ = stream.write_all(b"ask\tanother-version\t/\t.\t0\t{}\n");
                        let _ = stream.read_to_string(&mut refusal);
                        if !refusal.starts_with("err\t") {
                            self.outcome.different += 1;
                            eprintln!(
                                "{}: a request of another version was answered: {refusal}",
                                self.label
                            );
                        }
                    }
                    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&path) {
                        let _ = stream.write_all(b"quit\n");
                        let _ = stream.read_to_end(&mut Vec::new());
                    }
                    for _ in 0..200 {
                        if !path.exists() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                Some("log") => {
                    let log = fs::read_to_string(&path).unwrap_or_default();
                    for line in log
                        .lines()
                        .filter(|l| l.contains(" s: ") || l.ends_with(" s"))
                    {
                        let how = line
                            .rsplit_once(" s: ")
                            .map_or("answered", |(_, how)| how.split(':').next().unwrap_or(how));
                        *self.outcome.how.entry(how.to_owned()).or_default() += 1;
                    }
                    self.done.extend(
                        log.lines()
                            .filter(|l| l.contains(": passed"))
                            .map(str::to_owned),
                    );
                    let _ = fs::remove_file(&path);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn truth(&self, tree: usize) -> Option<serde_json::Value> {
        let mut command = self.nix(&self.options.reference, true);
        command.args(["eval", "--json"]);
        command.arg(format!("{}#truth", self.trees[tree].reference));
        serde_json::from_str(&text(&mut command).ok()?).ok()
    }

    /// The question's command line after `nix`.
    fn ask(&self, plain: bool, question: &[String]) -> Result<String, String> {
        let nix = if plain {
            &self.options.reference
        } else {
            &self.options.candidate
        };
        text(self.nix(nix, plain).args(question))
    }

    fn question(&mut self) -> Question {
        let tree = self.random.below(self.trees.len());
        let reference = self.trees[tree].reference.clone();
        let own = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        let fact = self.random.pick(FACTS).0;
        let system = system();
        let (line, place) = match self.random.below(100) {
            0..=39 => (
                own(&["eval", "--json", &format!("{reference}#values.{fact}")]),
                Some(vec!["values", fact]),
            ),
            40..=79 => {
                let kind = *self.random.pick(DEFAULT_KINDS);
                let attribute = if kind == "packages" {
                    fact.to_owned()
                } else {
                    format!("{kind}.{system}.{fact}")
                };
                (
                    own(&[
                        "path-info",
                        "--derivation",
                        &format!("{reference}#{attribute}"),
                    ]),
                    Some(vec![kind, fact]),
                )
            }
            80..=84 => {
                let app = *self.random.pick(&["copied", "ofSelf"]);
                (own(&["run", &format!("{reference}#{app}")]), None)
            }
            85..=94 => {
                let output = self.random.pick(INNER).0;
                (
                    own(&[
                        "eval",
                        "--json",
                        &format!("{reference}?dir=inner#values.{output}"),
                    ]),
                    None,
                )
            }
            _ => {
                let far = format!(
                    "path:{}/far-{}",
                    self.base.display(),
                    1 + self.random.below(3)
                );
                let of = format!("{reference}#values.{fact}");
                (
                    own(&["eval", "--json", "--override-input", "far", &far, &of]),
                    None,
                )
            }
        };
        Question { tree, line, place }
    }

    fn next_question(&mut self) -> Question {
        const USUAL: usize = 12;
        if self.usual.len() < USUAL || self.random.below(100) < 35 {
            let question = self.question();
            if self.usual.len() < USUAL {
                self.usual.push(question.clone());
            } else if self.random.below(100) < 15 {
                let replaced = self.random.below(USUAL);
                self.usual[replaced] = question.clone();
            }
            return question;
        }
        let known = self.random.below(USUAL);
        self.usual[known].clone()
    }

    fn step(&mut self, number: usize) -> Result<(), String> {
        let edited = self.edit()?;
        self.done.push(format!("{number}: {edited}"));
        let mut truths: BTreeMap<usize, Option<serde_json::Value>> = BTreeMap::new();
        for _ in 0..=self.random.below(5) {
            let Question {
                tree,
                line: question,
                place,
            } = self.next_question();
            let got = self.ask(false, &question);
            let known = place.as_ref().and_then(|place| {
                let truth = truths
                    .entry(tree)
                    .or_insert_with(|| self.truth(tree))
                    .as_ref()?;
                let value = truth.get(place[0])?.get(place[1])?;
                Some(if place[0] == "values" {
                    value.to_string()
                } else {
                    value.as_str()?.to_owned()
                })
            });
            let want = match known {
                Some(want) => Ok(want),
                None => self.ask(true, &question),
            };
            let normal = |answer: &str| {
                serde_json::from_str::<serde_json::Value>(answer)
                    .map_or_else(|_| answer.to_owned(), |v| v.to_string())
            };
            self.outcome.asked += 1;
            let shown = question.join(" ");
            let same = match (&got, &want) {
                (Ok(got), Ok(want)) => normal(got) == normal(want),
                (Err(_), Err(_)) => true,
                _ => false,
            };
            self.done.push(format!("{number}:   {shown}"));
            if !same {
                self.outcome.different += 1;
                eprintln!(
                    "{}, step {number}: nix {shown}\n  pnix:  {}\n  fresh: {}",
                    self.label,
                    got.unwrap_or_else(|e| e),
                    want.unwrap_or_else(|e| e)
                );
            }
        }
        Ok(())
    }

    fn run(&mut self, steps: usize) -> Result<(), String> {
        for number in 1..=steps {
            self.step(number)?;
            if number % 250 == 0 {
                eprintln!(
                    "{}: {number} steps, {} answers, {} different",
                    self.label, self.outcome.asked, self.outcome.different
                );
            }
            if self.outcome.different >= 25 {
                eprintln!("{}: stopped at step {number}", self.label);
                break;
            }
        }
        Ok(())
    }
}

pub fn run(options: &Options) -> Result<bool, String> {
    let each = options.steps.div_ceil(options.jobs);
    let outcomes: Vec<Result<Outcome, String>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..options.jobs)
            .map(|number| {
                scope.spawn(move || {
                    let mut world = World::new(options, number)?;
                    let result = world.run(each);
                    let _ = world.stop();
                    let log = options.out.join(format!("history-{number}.log"));
                    let _ = fs::write(&log, world.done.join("\n"));
                    if result.is_ok() && world.outcome.different == 0 {
                        let _ = fs::remove_dir_all(&world.base);
                    } else {
                        eprintln!(
                            "{}: see {} and {}",
                            world.label,
                            world.base.display(),
                            log.display()
                        );
                    }
                    result.map(|()| world.outcome)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap_or_else(|_| Err("a worker panicked".into())))
            .collect()
    });
    let (mut asked, mut different) = (0, 0);
    let mut how: BTreeMap<String, usize> = BTreeMap::new();
    for outcome in outcomes {
        let outcome = outcome?;
        asked += outcome.asked;
        different += outcome.different;
        for (name, n) in outcome.how {
            *how.entry(name).or_default() += n;
        }
    }
    let how: Vec<String> = how.iter().map(|(name, n)| format!("{n} {name}")).collect();
    println!(
        "history (seed {}, {} steps): {asked} answers compared with a fresh evaluation, {different} different; the evaluator: {}",
        options.seed,
        each * options.jobs,
        how.join(", ")
    );
    Ok(different == 0)
}
