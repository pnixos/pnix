//! Answers kept on disk, so an evaluator can exit as soon as it is idle or
//! large and the next one still answers from them.
//!
//! Layout under the cache directory, per settings fingerprint:
//! `exact/<hash>` holds an answer for one locked flake (its fingerprint), and
//! `reuse/<hash>/<hash>` the answers for one attribute with what each was
//! computed from (nix_locked_flake_pnix_deps). Each file starts with the
//! full key it was stored under, so a hash collision reads as a miss.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Answers written by an evaluator that took values across revisions
/// (format v1), or that copied local files from a cache without recording
/// the reads (v2), can depend on more than they say. Answers that record
/// only the inputs they used (v4) must not be read by an evaluator that
/// checks every node of the lock file (v3). Answers of v4 were reused across
/// revisions while their dependencies said less than they were computed from,
/// and written as the exact answer for the new revision too. v5 kept none to
/// reuse, and v6 says with an answer everything its request read.
const FORMAT: &str = "v6";
const REUSABLE_PER_KEY: usize = 4;
const EXACT_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub struct Store {
    root: Option<PathBuf>,
}

fn hash(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in part.as_bytes().iter().chain(b"\0") {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PNIX_EVALD_CACHE") {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| crate::client::home_dir().map(|home| home.join(".cache")))
        .map(|dir| dir.join("pnix/evald"))
}

/// Writes `contents` to `path` so that readers see the old file or the new
/// one, never part of it.
fn write_atomically(path: &Path, contents: &str) {
    let Some(dir) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".{}.{}", std::process::id(), hash(&[contents])));
    if std::fs::write(&tmp, contents).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Whether what an answer says it was computed from can be all of it: every
/// answer for a flake was computed from its `flake.nix`. The evaluator does
/// not describe an answer otherwise; this does not take its word for it.
fn plausible(deps: &str) -> bool {
    deps.match_indices("\"F:/").any(|(i, _)| {
        deps[i + 1..]
            .split('"')
            .next()
            .is_some_and(|read| read.ends_with("/flake.nix"))
    })
}

impl Store {
    /// A store that keeps nothing.
    pub fn none() -> Store {
        Store { root: None }
    }

    pub fn new(settings: &str) -> Store {
        let root = cache_dir().map(|dir| dir.join(FORMAT).join(settings));
        if let Some(root) = &root
            && let Ok(entries) = std::fs::read_dir(root.join("exact"))
        {
            for entry in entries.flatten() {
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age > EXACT_LIFETIME);
                if old {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Store { root }
    }

    pub fn exact(&self, fingerprint: &str, mode: &str, key: &str) -> Option<String> {
        let root = self.root.as_ref()?;
        let text =
            std::fs::read_to_string(root.join("exact").join(hash(&[fingerprint, mode, key])))
                .ok()?;
        let (header, answer) = text.split_once('\n')?;
        (header == format!("{fingerprint}\t{mode}\t{key}")).then(|| answer.trim_end().to_owned())
    }

    pub fn put_exact(&self, fingerprint: &str, mode: &str, key: &str, answer: &str) {
        if let Some(root) = &self.root {
            write_atomically(
                &root.join("exact").join(hash(&[fingerprint, mode, key])),
                &format!("{fingerprint}\t{mode}\t{key}\n{answer}\n"),
            );
        }
    }

    /// The answers kept for an attribute, newest first, each with what it
    /// was computed from.
    pub fn reusable(&self, mode: &str, key: &str) -> Vec<(String, String)> {
        let Some(root) = &self.root else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(root.join("reuse").join(hash(&[mode, key]))) else {
            return Vec::new();
        };
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        let header = format!("{mode}\t{key}");
        let mut found = Vec::new();
        for (i, (_, path)) in files.iter().enumerate() {
            if i >= REUSABLE_PER_KEY {
                let _ = std::fs::remove_file(path);
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let mut parts = text.splitn(3, '\n');
            if parts.next() != Some(header.as_str()) {
                continue;
            }
            if let (Some(answer), Some(deps)) = (parts.next(), parts.next())
                && plausible(deps)
            {
                found.push((deps.to_owned(), answer.to_owned()));
            }
        }
        found
    }

    pub fn put_reusable(&self, mode: &str, key: &str, deps: &str, answer: &str) {
        if let Some(root) = &self.root
            && plausible(deps)
        {
            write_atomically(
                &root
                    .join("reuse")
                    .join(hash(&[mode, key]))
                    .join(hash(&[deps, answer])),
                &format!("{mode}\t{key}\n{answer}\n{deps}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Store;

    const DEPS: &str = "{\"reads\":{\"F:/flake.nix\":\"1\"}}\nline";

    #[test]
    fn answers_survive_a_new_store_and_keys_do_not_mix() {
        let dir = std::env::temp_dir().join(format!("pnix-store-test-{}", std::process::id()));
        let store = Store {
            root: Some(dir.clone()),
        };
        store.put_exact("fp", "build", "k", "build\t/nix/store/a.drv\tout");
        store.put_reusable("build", "k", DEPS, "build\t/nix/store/a.drv\tout");
        let again = Store {
            root: Some(dir.clone()),
        };
        assert_eq!(
            again.exact("fp", "build", "k").as_deref(),
            Some("build\t/nix/store/a.drv\tout")
        );
        assert_eq!(again.exact("fp", "build", "other"), None);
        assert_eq!(
            again.reusable("build", "k"),
            vec![(DEPS.to_owned(), "build\t/nix/store/a.drv\tout".to_owned())]
        );
        assert!(again.reusable("develop", "k").is_empty());
        for incomplete in [
            "{}",
            "{\"reads\":{}}",
            "{\"reads\":{\"F:/nix/deps.nix\":\"1\"}}",
            "{\"reads\":{\"S:/flake.nix\":\"1\"}}",
        ] {
            store.put_reusable("build", "incomplete", incomplete, "answer");
            assert!(again.reusable("build", "incomplete").is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
