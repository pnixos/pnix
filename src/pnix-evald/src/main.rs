#[allow(dead_code)]
mod client;
mod ffi;
mod store;

use std::ffi::{CStr, CString, c_char, c_uint, c_void};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::ExitCode;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use client::{request, socket_path};
use ffi::*;

const USAGE: &str = "\
usage: pnix-evald <command>

  eval INSTALLABLE   print the .drv path of a flake attribute, evaluated by the
                     resident evaluator (started on demand)
  serve [SOCKET]     run the resident evaluator in the foreground
  stop               stop the resident evaluator

The evaluator keeps one evaluation state alive, so values shared with
`builtins.pnixShare KEY VALUE` (unchanged flake inputs, PnixOS's package
set) are evaluated once and reused by later evaluations.
";

/// How long an evaluator stays after its last answer: long enough for the next
/// command of somebody at work, who would wait for a cold evaluation, and no
/// longer, since what it holds is memory that others need.
const IDLE_EXIT: Duration = Duration::from_secs(60);
const IDLE_CHECK: Duration = Duration::from_secs(5);
/// What an answer says for the flake's locked reference (pnix.hh).
const LOCKED_REF: &str = "@pnix-locked-ref@";
static BUSY: AtomicBool = AtomicBool::new(false);
static LAST_ACTIVITY: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

unsafe extern "C" fn collect_string(start: *const c_char, n: c_uint, user_data: *mut c_void) {
    let bytes = unsafe { std::slice::from_raw_parts(start.cast::<u8>(), n as usize) };
    let out = unsafe { &mut *user_data.cast::<String>() };
    out.push_str(&String::from_utf8_lossy(bytes));
}

unsafe fn read_string(ctx: *mut nix_c_context, value: *const nix_value) -> Option<String> {
    let mut out = String::new();
    let rc =
        unsafe { nix_get_string(ctx, value, collect_string, (&mut out as *mut String).cast()) };
    (rc == NIX_OK).then_some(out)
}

struct Evaluator {
    ctx: *mut nix_c_context,
    store: *mut Store,
    state: *mut EvalState,
    fetch_settings: *mut nix_fetchers_settings,
    flake_settings: *mut nix_flake_settings,
    /// Answers that may hold for other revisions of their flake, with what
    /// they were computed from (nix_locked_flake_pnix_deps), newest first.
    kept: store::Store,
}

fn cstring(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| format!("'{s}' contains a NUL byte"))
}

impl Evaluator {
    fn error(&self) -> String {
        unsafe {
            let scratch = nix_c_context_create();
            let msg = nix_err_msg(scratch, self.ctx, ptr::null_mut());
            let text = if msg.is_null() {
                "unknown Nix error".to_owned()
            } else {
                CStr::from_ptr(msg).to_string_lossy().into_owned()
            };
            nix_c_context_free(scratch);
            nix_clear_err(self.ctx);
            text
        }
    }

    fn check(&self, rc: nix_err) -> Result<(), String> {
        if rc == NIX_OK {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    fn nonnull<T>(&self, p: *mut T) -> Result<*mut T, String> {
        if p.is_null() {
            Err(self.error())
        } else {
            Ok(p)
        }
    }

    fn new() -> Result<Self, String> {
        unsafe {
            let ctx = nix_c_context_create();
            let mut ev = Evaluator {
                ctx,
                store: ptr::null_mut(),
                state: ptr::null_mut(),
                fetch_settings: ptr::null_mut(),
                flake_settings: ptr::null_mut(),
                kept: store::Store::none(),
            };
            ev.check(nix_libutil_init(ctx))?;
            ev.check(nix_libstore_init(ctx))?;
            ev.check(nix_libexpr_init(ctx))?;
            let key = cstring("extra-experimental-features")?;
            let value = cstring("nix-command flakes")?;
            ev.check(nix_setting_set(ctx, key.as_ptr(), value.as_ptr()))?;

            let daemon = cstring("daemon")?;
            ev.store = nix_store_open(ctx, daemon.as_ptr(), ptr::null_mut());
            if ev.store.is_null() {
                nix_clear_err(ctx);
                ev.store = ev.nonnull(nix_store_open(ctx, ptr::null(), ptr::null_mut()))?;
            }
            ev.fetch_settings = ev.nonnull(nix_fetchers_settings_new(ctx))?;
            ev.flake_settings = ev.nonnull(nix_flake_settings_new(ctx))?;
            let builder = ev.nonnull(nix_eval_state_builder_new(ctx, ev.store))?;
            ev.check(nix_eval_state_builder_load(ctx, builder))?;
            ev.check(nix_flake_settings_add_to_eval_state_builder(
                ctx,
                ev.flake_settings,
                builder,
            ))?;
            ev.state = ev.nonnull(nix_eval_state_build(ctx, builder))?;
            ev.check(nix_eval_state_pnix_record_reads(ctx, ev.state))?;
            /* Values taken from another revision are not recorded, so no
            answer computed with them is kept. */
            if !nix_pnix_keep_values() {
                ev.kept = store::Store::new(&client::settings_fingerprint());
            }
            Ok(ev)
        }
    }

    fn eval(&mut self, cwd: &str, installable: &str) -> Result<String, String> {
        self.with_flake(
            cwd,
            installable,
            Lock::Virtual,
            &[],
            |ev, outputs, fragment, _| unsafe {
                let mut names = attr_path(fragment)?;
                names.push("drvPath".to_owned());
                let value = ev.select(outputs, &names)?;
                let drv = read_string(ev.ctx, value).ok_or_else(|| ev.error());
                nix_value_decref(ev.ctx, value);
                drv
            },
        )
    }

    /// What the answer just computed was computed from, or an error when
    /// that cannot be said.
    fn deps(&self, locked: *mut nix_locked_flake) -> Result<String, String> {
        let mut out = String::new();
        self.check(unsafe {
            nix_locked_flake_pnix_deps(
                self.ctx,
                self.fetch_settings,
                self.state,
                locked,
                collect_string,
                (&mut out as *mut String).cast(),
            )
        })?;
        Ok(out)
    }

    fn deps_hold(&self, locked: *mut nix_locked_flake, deps: &str) -> bool {
        let Ok(deps) = cstring(deps) else {
            return false;
        };
        let mut holds = false;
        let rc = unsafe {
            nix_locked_flake_pnix_deps_hold(
                self.ctx,
                self.fetch_settings,
                self.state,
                locked,
                deps.as_ptr(),
                &mut holds,
            )
        };
        if rc != NIX_OK {
            unsafe { nix_clear_err(self.ctx) };
            return false;
        }
        holds
    }

    /// What Nix's own code says an installable evaluates to
    /// (nix_pnix_serve), with this evaluator's answers kept and reused as
    /// for every other request: per locked flake, and across revisions
    /// while everything the answer was computed from is the same. Also says
    /// how it was answered.
    fn serve(
        &mut self,
        cwd: &str,
        installable: &str,
        overrides: &[(String, String)],
        request: &str,
    ) -> Result<(&'static str, String), String> {
        self.with_flake(
            cwd,
            installable,
            Lock::Check,
            overrides,
            |ev, _, _, flake| unsafe {
                if flake.nix_config {
                    return Ok((
                        "passed",
                        r#"{"pass":"the flake sets nixConfig"}"#.to_owned(),
                    ));
                }
                let mut locked_ref = String::new();
                ev.check(nix_locked_flake_pnix_ref(
                    ev.ctx,
                    flake.locked,
                    collect_string,
                    (&mut locked_ref as *mut String).cast(),
                ))?;
                let for_this_revision = |answer: &str| {
                    answer.replace(&json_string(LOCKED_REF), &json_string(&locked_ref))
                };
                let kind = "installable";
                if let Some(fp) = &flake.fingerprint
                    && let Some(answer) = ev.kept.exact(fp, kind, request)
                    && ev.still_valid_text(&answer)
                {
                    return Ok(("kept", for_this_revision(&answer)));
                }
                /* A reused answer is not written as this revision's own: if
                it ever were wrong, it would be so for good. */
                for (deps, answer) in ev.kept.reusable(kind, request) {
                    if ev.deps_hold(flake.locked, &deps) && ev.still_valid_text(&answer) {
                        return Ok(("reused", for_this_revision(&answer)));
                    }
                }
                let c_request = cstring(request)?;
                let mut answer = String::new();
                ev.check(nix_pnix_serve(
                    ev.ctx,
                    ev.state,
                    flake.locked,
                    c_request.as_ptr(),
                    collect_string,
                    (&mut answer as *mut String).cast(),
                ))?;
                if !answer.starts_with(r#"{"ok""#) {
                    return Ok(("passed", answer));
                }
                if let Some(fp) = &flake.fingerprint {
                    ev.kept.put_exact(fp, kind, request, &answer);
                }
                match ev.deps(flake.locked) {
                    Ok(deps) => ev.kept.put_reusable(kind, request, &deps, &answer),
                    Err(why) => eprintln!("pnix-evald: {why}"),
                }
                Ok(("evaluated", for_this_revision(&answer)))
            },
        )
    }

    /// Whether everything an answer needs is still in the store: the paths
    /// it requires, and every derivation it names.
    fn still_valid_text(&self, answer: &str) -> bool {
        let store_dir = "/nix/store/";
        let required = answer.rfind("\"requires\":").unwrap_or(answer.len());
        let mut rest = answer;
        while let Some(i) = rest.find(store_dir) {
            let path: String = rest[i..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || "/+-._?=".contains(*c))
                .collect();
            let base: String = path.splitn(5, '/').take(4).collect::<Vec<_>>().join("/");
            let required = answer.len() - rest.len() + i >= required;
            if (required || base.ends_with(".drv")) && !self.still_valid(&base) {
                return false;
            }
            rest = &rest[i + path.len().max(1)..];
        }
        true
    }

    fn still_valid(&self, drv: &str) -> bool {
        let Ok(drv) = cstring(drv) else {
            return false;
        };
        unsafe {
            let path = nix_store_parse_path(self.ctx, self.store, drv.as_ptr());
            if path.is_null() {
                nix_clear_err(self.ctx);
                return false;
            }
            let valid = nix_store_is_valid_path(self.ctx, self.store, path);
            nix_store_path_free(path);
            nix_clear_err(self.ctx);
            valid
        }
    }

    fn with_flake<T>(
        &mut self,
        cwd: &str,
        installable: &str,
        lock: Lock,
        overrides: &[(String, String)],
        f: impl FnOnce(&mut Self, *mut nix_value, &str, FlakeInfo) -> Result<T, String>,
    ) -> Result<T, String> {
        unsafe {
            let flags = self.nonnull(nix_flake_reference_parse_flags_new(
                self.ctx,
                self.flake_settings,
            ))?;
            let result = self.with_flake_flags(flags, cwd, installable, lock, overrides, f);
            nix_flake_reference_parse_flags_free(flags);
            result
        }
    }

    unsafe fn with_flake_flags<T>(
        &mut self,
        flags: *mut nix_flake_reference_parse_flags,
        cwd: &str,
        installable: &str,
        lock: Lock,
        overrides: &[(String, String)],
        f: impl FnOnce(&mut Self, *mut nix_value, &str, FlakeInfo) -> Result<T, String>,
    ) -> Result<T, String> {
        unsafe {
            self.check(nix_flake_reference_parse_flags_set_base_directory(
                self.ctx,
                flags,
                cwd.as_ptr().cast(),
                cwd.len(),
            ))?;
            let mut reference: *mut nix_flake_reference = ptr::null_mut();
            let mut fragment = String::new();
            self.check(nix_flake_reference_and_fragment_from_string(
                self.ctx,
                self.fetch_settings,
                self.flake_settings,
                flags,
                installable.as_ptr().cast(),
                installable.len(),
                &mut reference,
                collect_string,
                (&mut fragment as *mut String).cast(),
            ))?;
            let lock_flags = nix_flake_lock_flags_new(self.ctx, self.flake_settings);
            let result = self.nonnull(lock_flags).and_then(|lock_flags| {
                self.check(match lock {
                    Lock::Virtual => nix_flake_lock_flags_set_mode_virtual(self.ctx, lock_flags),
                    Lock::Check => nix_flake_lock_flags_set_mode_check(self.ctx, lock_flags),
                })?;
                for (input, flake) in overrides {
                    let mut reference: *mut nix_flake_reference = ptr::null_mut();
                    let mut fragment = String::new();
                    self.check(nix_flake_reference_and_fragment_from_string(
                        self.ctx,
                        self.fetch_settings,
                        self.flake_settings,
                        flags,
                        flake.as_ptr().cast(),
                        flake.len(),
                        &mut reference,
                        collect_string,
                        (&mut fragment as *mut String).cast(),
                    ))?;
                    let input = cstring(input)?;
                    let added = self.check(nix_flake_lock_flags_add_input_override(
                        self.ctx,
                        lock_flags,
                        input.as_ptr(),
                        reference,
                    ));
                    nix_flake_reference_free(reference);
                    added?;
                }
                let locked = self.nonnull(nix_flake_lock(
                    self.ctx,
                    self.fetch_settings,
                    self.flake_settings,
                    self.state,
                    lock_flags,
                    reference,
                ))?;
                let outputs = self.nonnull(nix_locked_flake_get_output_attrs(
                    self.ctx,
                    self.flake_settings,
                    self.state,
                    locked,
                ));
                let result = outputs.and_then(|outputs| {
                    let mut fingerprint = String::new();
                    let known = nix_locked_flake_get_fingerprint(
                        self.ctx,
                        self.fetch_settings,
                        self.state,
                        locked,
                        collect_string,
                        (&mut fingerprint as *mut String).cast(),
                    ) == NIX_OK;
                    if !known {
                        nix_clear_err(self.ctx);
                    }
                    let mut flake_nix = String::new();
                    let nix_config = if nix_locked_flake_read_path(
                        self.ctx,
                        locked,
                        c"flake.nix".as_ptr(),
                        collect_string,
                        (&mut flake_nix as *mut String).cast(),
                    ) == NIX_OK
                    {
                        flake_nix.contains("nixConfig")
                    } else {
                        nix_clear_err(self.ctx);
                        true
                    };
                    let info = FlakeInfo {
                        fingerprint: known.then_some(fingerprint),
                        nix_config,
                        locked,
                    };
                    let result = f(self, outputs, &fragment, info);
                    nix_value_decref(self.ctx, outputs);
                    result
                });
                nix_locked_flake_free(locked);
                result
            });
            if !lock_flags.is_null() {
                nix_flake_lock_flags_free(lock_flags);
            }
            nix_flake_reference_free(reference);
            result
        }
    }

    unsafe fn attr(&mut self, value: *mut nix_value, name: &str) -> Result<*mut nix_value, String> {
        let c = cstring(name)?;
        let next = unsafe { nix_get_attr_byname(self.ctx, value, self.state, c.as_ptr()) };
        if next.is_null() {
            Err(format!("while selecting '{name}': {}", self.error()))
        } else {
            Ok(next)
        }
    }

    unsafe fn select(
        &mut self,
        root: *mut nix_value,
        path: &[String],
    ) -> Result<*mut nix_value, String> {
        unsafe {
            let mut value = root;
            for name in path {
                let next = self.attr(value, name);
                if value != root {
                    nix_value_decref(self.ctx, value);
                }
                value = next?;
            }
            if value == root {
                return Err("empty attribute path".into());
            }
            Ok(value)
        }
    }
}

#[derive(Clone, Copy)]
enum Lock {
    Virtual,
    Check,
}

struct FlakeInfo {
    fingerprint: Option<String>,
    nix_config: bool,
    locked: *mut nix_locked_flake,
}

fn attr_path(fragment: &str) -> Result<Vec<String>, String> {
    if fragment.is_empty() {
        return Err("the installable needs an attribute path after '#'".into());
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in fragment.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if quoted {
        return Err(format!("unbalanced quote in attribute path '{fragment}'"));
    }
    parts.push(current);
    if parts.iter().any(String::is_empty) {
        return Err(format!("empty attribute name in '{fragment}'"));
    }
    Ok(parts)
}

fn config_files() -> Vec<std::path::PathBuf> {
    let mut files = vec![
        "/etc/nix/nix.conf".into(),
        "/etc/nix/nix.custom.conf".into(),
    ];
    if let Some(dir) = std::env::var_os("NIX_CONF_DIR") {
        files.push(Path::new(&dir).join("nix.conf"));
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        files.push(Path::new(&dir).join("nix/nix.conf"));
    } else if let Some(home) = std::env::var_os("HOME") {
        files.push(Path::new(&home).join(".config/nix/nix.conf"));
    }
    files
}

fn config_stamp() -> Vec<Option<SystemTime>> {
    config_files()
        .iter()
        .map(|file| std::fs::metadata(file).and_then(|m| m.modified()).ok())
        .collect()
}

fn handle(
    ev: &mut Evaluator,
    stamp: &[Option<SystemTime>],
    stream: UnixStream,
) -> Result<Next, String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let line = line.trim_end_matches('\n');
    let fields: Vec<&str> = line.split('\t').collect();
    let mut keep_going = true;
    let reply = match fields.as_slice() {
        ["quit"] => {
            let _ = (&stream).write_all(b"ok\tbye\n");
            return Ok(Next::Leave);
        }
        // Another version's answers are its own; it asks its own evaluator.
        ["ask" | "eval", version, ..] if *version != client::version() => {
            send(&stream, format!("err\t{}\n", client::OTHER_VERSION))?;
            return Ok(Next::Refused);
        }
        ["ask", _, cwd, installable, count, rest @ ..] => {
            let started = Instant::now();
            let count: usize = count.parse().unwrap_or(usize::MAX);
            let (how, reply) = if rest.len() != count * 2 + 1 {
                ("passed", r#"{"pass":"a malformed request"}"#.to_owned())
            } else if config_stamp() != stamp {
                keep_going = false;
                (
                    "passed",
                    r#"{"pass":"the Nix configuration changed"}"#.to_owned(),
                )
            } else {
                let overrides: Vec<(String, String)> = rest[..count * 2]
                    .chunks(2)
                    .map(|pair| (pair[0].to_owned(), pair[1].to_owned()))
                    .collect();
                ev.serve(cwd, installable, &overrides, rest[count * 2])
                    .unwrap_or_else(|e| {
                        if e.contains(UNFINISHED) {
                            keep_going = false;
                        }
                        ("passed", format!(r#"{{"pass":{}}}"#, json_string(&e)))
                    })
            };
            eprintln!(
                "pnix-evald: {installable} in {:.3} s: {how}{}",
                started.elapsed().as_secs_f64(),
                if how == "passed" {
                    format!(": {reply}")
                } else {
                    String::new()
                }
            );
            format!("ok\t{reply}\n")
        }
        ["eval", _, cwd, installable @ ..] => {
            let installable = &installable.join("\t");
            let started = Instant::now();
            let result = ev.eval(cwd, installable);
            eprintln!(
                "pnix-evald: {installable} in {:.3} s: {}",
                started.elapsed().as_secs_f64(),
                if result.is_ok() { "ok" } else { "error" }
            );
            match result {
                Ok(drv) => format!("ok\t{drv}\n"),
                Err(e) => format!("err\t{}\n", e.replace('\n', "\u{1f}")),
            }
        }
        _ => format!("err\tunknown request '{line}'\n"),
    };
    send(&stream, reply)?;
    Ok(if keep_going { Next::Stay } else { Next::Leave })
}

/// What an evaluator does after a request.
#[derive(PartialEq)]
enum Next {
    Stay,
    /// It stays, but that was no use of it: it leaves when nobody it can
    /// answer has asked for long enough.
    Refused,
    Leave,
}

/// Said by EvalState::pnixBegin when work of an earlier request does not end.
const UNFINISHED: &str = "work of an earlier request is still going on";

fn send(mut stream: &UnixStream, text: String) -> Result<(), String> {
    stream.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

/// The listening socket systemd passed (socket activation), if any.
fn activated_listener() -> Option<UnixListener> {
    let pid: u32 = std::env::var("LISTEN_PID").ok()?.parse().ok()?;
    let fds: u32 = std::env::var("LISTEN_FDS").ok()?.parse().ok()?;
    if pid != std::process::id() || fds != 1 {
        return None;
    }
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }
    Some(unsafe { UnixListener::from_raw_fd(3) })
}

/// This process's resident memory, in bytes.
#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * u64::try_from(page).ok()?)
}

#[cfg(target_os = "macos")]
fn resident_bytes() -> Option<u64> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            std::process::id() as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    (n == size).then_some(info.pti_resident_size)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident_bytes() -> Option<u64> {
    None
}

/// Collects garbage, returning freed memory to the system, and returns the
/// bytes the evaluator's heap still holds. Nix sizes its heap up front and
/// hardly collects during an evaluation, so most of what is resident after a
/// request is that request's garbage.
fn collect_garbage() -> Option<u64> {
    let symbol = |name: &std::ffi::CStr| unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    let force_unmap = symbol(c"GC_set_force_unmap_on_gcollect");
    if !force_unmap.is_null() {
        let force_unmap: extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(force_unmap) };
        force_unmap(1);
    }
    unsafe { ffi::nix_gc_now() };
    let heap_size = symbol(c"GC_get_heap_size");
    let free_bytes = symbol(c"GC_get_free_bytes");
    if heap_size.is_null() || free_bytes.is_null() {
        return None;
    }
    let heap_size: extern "C" fn() -> usize = unsafe { std::mem::transmute(heap_size) };
    let free_bytes: extern "C" fn() -> usize = unsafe { std::mem::transmute(free_bytes) };
    u64::try_from(heap_size().saturating_sub(free_bytes())).ok()
}

/// How large an evaluator may stay between requests: PNIX_EVALD_MAX_RESIDENT_MIB,
/// or a quarter of the machine's memory, between 2 and 4 GiB. Above it, the
/// evaluator collects garbage once it has answered, and exits only if what it
/// still holds is above it too; answers it kept are on disk.
fn resident_limit() -> u64 {
    const GIB: u64 = 1 << 30;
    if let Some(mib) = std::env::var("PNIX_EVALD_MAX_RESIDENT_MIB")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        return mib << 20;
    }
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let total = u64::try_from(pages).unwrap_or(0) * u64::try_from(page).unwrap_or(0);
    (total / 4).clamp(2 * GIB, 4 * GIB)
}

fn serve(socket: &Path) -> Result<(), String> {
    let activated = activated_listener();
    if activated.is_none() && socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            return Err(format!(
                "an evaluator is already listening on {}",
                socket.display()
            ));
        }
        std::fs::remove_file(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let mut config = std::env::var("NIX_CONFIG").unwrap_or_default();
    config.push_str(&format!("\npure-eval = true\neval-cores = {cores}\n"));
    unsafe { std::env::set_var("NIX_CONFIG", config) };
    let stamp = config_stamp();
    let mut ev = Evaluator::new()?;
    let owns_socket = activated.is_none();
    let listener = match activated {
        Some(listener) => listener,
        None => {
            let listener =
                UnixListener::bind(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
            std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", socket.display()))?;
            listener
        }
    };
    let idle_exit = std::env::var("PNIX_EVALD_IDLE_EXIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(IDLE_EXIT, Duration::from_secs);
    let limit = resident_limit();
    LAST_ACTIVITY.store(now_secs(), Ordering::SeqCst);
    let watched = socket.to_owned();
    // With zero it leaves after its first answer, which it still has to be asked for.
    let patience = if idle_exit.is_zero() {
        IDLE_EXIT.as_secs()
    } else {
        idle_exit.as_secs()
    };
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(IDLE_CHECK);
            // An evaluation may take longer than an evaluator may be idle.
            if !BUSY.load(Ordering::SeqCst)
                && now_secs().saturating_sub(LAST_ACTIVITY.load(Ordering::SeqCst)) >= patience
            {
                if owns_socket {
                    let _ = std::fs::remove_file(&watched);
                }
                unsafe { libc::_exit(0) };
            }
        }
    });
    eprintln!("pnix-evald: listening on {}", socket.display());
    for stream in listener.incoming() {
        BUSY.store(true, Ordering::SeqCst);
        let next = match stream {
            Ok(stream) => handle(&mut ev, &stamp, stream).unwrap_or_else(|e| {
                eprintln!("pnix-evald: {e}");
                Next::Stay
            }),
            Err(e) => {
                eprintln!("pnix-evald: accept: {e}");
                Next::Stay
            }
        };
        if next == Next::Leave || idle_exit.is_zero() {
            break;
        }
        if resident_bytes().is_some_and(|bytes| bytes > limit) {
            let live = collect_garbage();
            if live.is_none_or(|bytes| bytes > limit) {
                eprintln!(
                    "pnix-evald: above {} MiB after collecting garbage, exiting",
                    limit >> 20
                );
                break;
            }
            eprintln!(
                "pnix-evald: collected garbage; {} MiB in use, {} MiB resident",
                live.unwrap_or(0) >> 20,
                resident_bytes().unwrap_or(0) >> 20
            );
        }
        if next != Next::Refused {
            LAST_ACTIVITY.store(now_secs(), Ordering::SeqCst);
        }
        BUSY.store(false, Ordering::SeqCst);
    }
    if owns_socket {
        let _ = std::fs::remove_file(socket);
    }
    unsafe { libc::_exit(0) }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["eval", installable] => client::eval(installable).map(|drv| println!("{drv}")),
        ["serve"] => serve(&socket_path()),
        ["serve", socket] => serve(Path::new(socket)),
        ["stop"] => {
            let alive = UnixStream::connect(socket_path()).is_ok();
            if alive {
                request(&socket_path(), "quit\n").map(|_| ())
            } else {
                Ok(())
            }
        }
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pnix-evald: {e}");
            ExitCode::from(1)
        }
    }
}

/// A JSON string with these contents.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::attr_path;

    #[test]
    fn attr_path_splits_on_dots_outside_quotes_and_rejects_empty_names() {
        assert_eq!(
            attr_path("nixosConfigurations.\"my.host\".config").unwrap(),
            ["nixosConfigurations", "my.host", "config"]
        );
        assert!(attr_path("").is_err());
        assert!(attr_path("a..b").is_err());
        assert!(attr_path("a.\"b").is_err());
    }
}
