use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where a system service (pnix's NixOS module) listens for a user.
pub fn service_socket_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let entry = unsafe { libc::getpwuid(uid) };
    let name = if entry.is_null() {
        uid.to_string()
    } else {
        unsafe { std::ffi::CStr::from_ptr((*entry).pw_name) }
            .to_string_lossy()
            .into_owned()
    };
    PathBuf::from(format!("/run/pnix-evald/{name}.sock"))
}

/// The version of this evaluator, the hash in its store path: a command
/// takes answers only from the evaluator it was built with (pnix-client.cc).
pub fn version() -> String {
    std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .ok()
        .and_then(|exe| version_of(&exe))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// What an evaluator says to a command of another version.
pub const OTHER_VERSION: &str = "this evaluator has another version";

fn version_of(exe: &Path) -> Option<String> {
    let name = exe.parent()?.parent()?.file_name()?.to_str()?;
    Some(name.split('-').next().unwrap_or(name).to_owned())
}

/// Settings that never change what an evaluation returns:
/// they only shape fetching and building, which the real nix still does.
pub const NEUTRAL_SETTINGS: &[&str] = &[
    "connect-timeout",
    "stalled-download-timeout",
    "download-attempts",
    "http-connections",
    "max-jobs",
    "cores",
    "max-silent-time",
    "timeout",
    "fallback",
    "keep-going",
    "keep-failed",
    "builders",
    "builders-use-substitutes",
    "log-lines",
];

/// The setting a `nix.conf` line sets, if it sets one.
fn setting_name(line: &str) -> Option<&str> {
    let line = line.split('#').next().unwrap_or_default().trim();
    if line.is_empty() {
        return None;
    }
    Some(line.split('=').next().unwrap_or_default().trim())
}

/// Whether NIX_CONFIG sets only settings in NEUTRAL_SETTINGS.
pub fn neutral_config(config: &str) -> bool {
    config
        .lines()
        .filter_map(setting_name)
        .all(|name| NEUTRAL_SETTINGS.contains(&name))
}

/// HOME, or the passwd entry's home when it is unset, as Nix finds it.
pub fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    let entry = unsafe { libc::getpwuid(libc::getuid()) };
    if entry.is_null() {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;
    let dir = unsafe { std::ffi::CStr::from_ptr((*entry).pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// Identifies the Nix settings this process gets from its environment: the
/// contents of the user configuration files and NIX_CONFIG. An evaluator
/// answers only callers whose settings match its own, whatever the paths.
pub fn settings_fingerprint() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes.iter().chain(b"\0") {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    let config = std::env::var("NIX_CONFIG").unwrap_or_default();
    for line in config.lines() {
        if setting_name(line).is_some_and(|name| !NEUTRAL_SETTINGS.contains(&name)) {
            feed(line.trim().as_bytes());
        }
    }
    let files: Vec<PathBuf> = match std::env::var_os("NIX_USER_CONF_FILES") {
        Some(files) => std::env::split_paths(&files).collect(),
        None => std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|home| home.join(".config")))
            .map(|dir| vec![dir.join("nix/nix.conf")])
            .unwrap_or_default(),
    };
    for file in files {
        if let Ok(contents) = std::fs::read(file) {
            feed(&contents);
        }
    }
    feed(std::env::var("NIX_CONF_DIR").unwrap_or_default().as_bytes());
    format!("{hash:016x}")
}

pub fn socket_path() -> PathBuf {
    let service = service_socket_path();
    if service.exists() {
        service
    } else {
        own_socket_path()
    }
}

/// Where an evaluator this user starts itself listens, by its version.
fn own_socket_path() -> PathBuf {
    const MAX_SOCKET_PATH: usize = 100;
    let uid = unsafe { libc::getuid() };
    let version: String = version().chars().take(8).collect();
    let name = format!("pnix-evald-{uid}-{version}.sock");
    [
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        user_temp_dir(),
        Some(std::env::temp_dir()),
        Some(PathBuf::from("/tmp")),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join(&name))
    .find(|path| path.as_os_str().len() < MAX_SOCKET_PATH)
    .unwrap_or_else(|| PathBuf::from("/tmp").join(name))
}

#[cfg(target_os = "macos")]
fn user_temp_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; 1024];
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n == 0 || n > buf.len() {
        return None;
    }
    buf.truncate(n - 1);
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf)))
}

#[cfg(not(target_os = "macos"))]
fn user_temp_dir() -> Option<PathBuf> {
    None
}

fn server_executable() -> Result<PathBuf, String> {
    if let Some(server) = option_env!("PNIX_EVALD_SERVER") {
        return Ok(PathBuf::from(server));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if exe.file_name().is_some_and(|n| n == "pnix-evald") {
        Ok(exe)
    } else {
        Ok(exe.with_file_name("pnix-evald"))
    }
}

fn connect_or_spawn(socket: &Path) -> Result<UnixStream, String> {
    if let Ok(stream) = UnixStream::connect(socket) {
        return Ok(stream);
    }
    if socket == service_socket_path() {
        return connect_or_spawn(&own_socket_path());
    }
    let log_path = socket.with_extension("log");
    let log =
        std::fs::File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let mut command = Command::new(server_executable()?);
    command
        .arg("serve")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
        .spawn()
        .map_err(|e| format!("starting the evaluator: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(stream) = UnixStream::connect(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!(
        "the evaluator did not start; see {}",
        log_path.display()
    ))
}

pub fn request(socket: &Path, line: &str) -> Result<String, String> {
    let mut stream = connect_or_spawn(socket)?;
    stream
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    stream
        .read_to_string(&mut reply)
        .map_err(|e| e.to_string())?;
    let reply = reply.trim_end_matches('\n');
    match reply.split_once('\t') {
        Some(("ok", value)) => Ok(value.to_owned()),
        Some(("err", message)) => Err(message.replace('\u{1f}', "\n")),
        _ => Err(format!("unexpected reply from the evaluator: '{reply}'")),
    }
}

pub fn eval(installable: &str) -> Result<String, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let cwd = cwd.to_string_lossy();
    let line = format!("eval\t{}\t{cwd}\t{installable}\n", version());
    let socket = socket_path();
    match request(&socket, &line) {
        // A service of another version; this one starts its own.
        Err(e) if e == OTHER_VERSION && socket == service_socket_path() => {
            request(&own_socket_path(), &line)
        }
        answer => answer,
    }
}

#[cfg(test)]
mod tests {
    use super::{neutral_config, version_of};
    use std::path::Path;

    #[test]
    fn a_version_is_the_hash_of_the_store_path() {
        assert_eq!(
            version_of(Path::new("/nix/store/abc-pnix-evald-0.1.0/bin/pnix-evald")).as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn only_build_settings_are_neutral() {
        assert!(neutral_config(""));
        assert!(neutral_config("\nmax-jobs = 4\ncores = 8\n# note\n"));
        assert!(!neutral_config("max-jobs = 4\npure-eval = false"));
        assert!(!neutral_config("allow-import-from-derivation = false"));
    }
}
