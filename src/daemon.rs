//! Keeps the analysis of a workspace in a background process, for the next run.
//!
//! The daemon never decides whether an old result is still valid. It refreshes
//! its [`Workspace`] on every request, see there for what is reused. Whatever
//! goes wrong, the client expands the sources itself.

use crate::internal::{
    Expansion,
    expand_next,
};
use crate::workspace::Workspace;
use crate::{
    ExpandemError,
    Options,
};
use log::warn;
use ra_ap_vfs::AbsPathBuf;
use serde::{
    Deserialize,
    Serialize,
};
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::env;
use std::ffi::OsString;
use std::fs::{
    self,
    DirBuilder,
    File,
    Permissions,
};
use std::hash::{
    DefaultHasher,
    Hash,
    Hasher,
};
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
    Write,
};
use std::net::Shutdown;
use std::os::unix::fs::{
    DirBuilderExt,
    MetadataExt,
    PermissionsExt,
};
use std::os::unix::net::{
    UnixListener,
    UnixStream,
};
use std::os::unix::process::CommandExt;
use std::path::{
    Path,
    PathBuf,
};
use std::process::{
    Command,
    Stdio,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::sync::mpsc;
use std::thread;
use std::time::{
    Duration,
    Instant,
};

/// Makes the executable run [`serve`]. The name of an option, without dashes.
pub(crate) const SERVE_FLAG: &str = "serve-daemon";

const START_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Read from the environment of the latest client.
pub(crate) struct Limits {
    /// Time without requests after which the daemon exits.
    idle_timeout: Duration,

    /// Requests after which the daemon exits. rust-analyzer keeps some data of
    /// outdated results, even when its database is dropped.
    max_requests: u64,
}

impl Limits {
    pub(crate) fn from_env() -> Result<Self, String> {
        return Ok(Limits {
            idle_timeout: Duration::from_secs(limit(
                "EXPANDEM_DAEMON_IDLE_SECS",
            )?),
            max_requests: limit("EXPANDEM_DAEMON_MAX_REQUESTS")?,
        });
    }
}

/// Unset and zero mean no limit.
fn limit(name: &str) -> Result<u64, String> {
    let Some(value) = env::var_os(name)
    else {
        return Ok(u64::MAX);
    };
    return match value.to_str().and_then(|it| it.parse().ok()) {
        Some(0) => Ok(u64::MAX),
        Some(it) => Ok(it),
        None => {
            Err(format!("{name} must be a non-negative integer: {value:?}"))
        }
    };
}

/// Sent as one line of JSON.
#[derive(Serialize, Deserialize)]
enum Request {
    Expand {
        identity: Identity,
        env: Vec<(OsString, OsString)>,
        cwd: PathBuf,
        sources: Vec<PathBuf>,
        options: Box<Options>,
    },
    Stop,
}

/// Results by index into the requested sources. Sources that the workspace of
/// the first one does not own are missing.
pub(crate) type Response = Vec<(usize, Result<Expansion, String>)>;

/// Expands the first of `sources`, and every other one its workspace owns, in
/// the daemon of that workspace. Starts the daemon if there is none.
pub(crate) fn request(
    sources: Vec<PathBuf>,
    options: &Options,
) -> io::Result<Response> {
    let identity = identity()?;
    let mut hasher = DefaultHasher::new();
    workspace_dir(&sources[0]).hash(&mut hasher);
    let socket = runtime_dir()?.join(format!("{:016x}.sock", hasher.finish()));

    let mut stream = connect_or_start(&socket, &identity)?;
    let count = sources.len();
    let request = Request::Expand {
        identity,
        env: env::vars_os().collect(),
        cwd: env::current_dir()?,
        sources,
        options: Box::new(options.clone()),
    };
    send(&mut stream, &request)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    // An incomplete response is not valid JSON.
    let response = serde_json::from_slice::<Response>(&response)?;
    if response.is_empty() || response.iter().any(|(it, _)| *it >= count) {
        return Err(io::Error::other("invalid response"));
    }
    return Ok(response);
}

/// Stops every daemon of the user, after the request it is working on.
pub(crate) fn stop() -> Result<(), ExpandemError> {
    let dir = runtime_dir().map_err(ExpandemError::wrap)?;
    for entry in fs::read_dir(dir).map_err(ExpandemError::wrap)? {
        let path = entry.map_err(ExpandemError::wrap)?.path();
        if path.extension().is_none_or(|it| it != "sock") {
            continue;
        }
        // Fails for the socket of a daemon that was killed.
        if let Ok(stream) = UnixStream::connect(&path) {
            stop_peer(stream).map_err(ExpandemError::wrap)?;
        }
    }
    return Ok(());
}

/// Returns once the daemon has removed its socket.
fn stop_peer(mut stream: UnixStream) -> io::Result<()> {
    send(&mut stream, &Request::Stop)?;
    stream.read_to_end(&mut Vec::new())?;
    return Ok(());
}

/// Runs the daemon until it is stopped or reaches one of its [`Limits`].
pub(crate) fn serve(socket: &Path) -> Result<(), ExpandemError> {
    let mut limits = Limits::from_env().map_err(ExpandemError::of_string)?;
    let identity = identity().map_err(ExpandemError::wrap)?;
    let Some(listener) =
        bind(socket, &identity).map_err(ExpandemError::wrap)?
    else {
        return Ok(());
    };
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if sender.send(stream).is_err() {
                return;
            }
        }
    });

    let mut workspace = Workspace::new();
    let mut requests = 0;
    // Closing the stream that asked to stop tells the client it is done.
    let mut stopped_by = None;
    loop {
        // Past the limit, only answer clients that are waiting already.
        let timeout = if requests < limits.max_requests {
            limits.idle_timeout
        }
        else {
            Duration::ZERO
        };
        let Ok(mut stream) = receiver.recv_timeout(timeout)
        else {
            break;
        };
        match receive(&stream) {
            Ok(Request::Stop) => {
                stopped_by = Some(stream);
                break;
            }
            Ok(Request::Expand {
                identity: client,
                env,
                cwd,
                sources,
                options,
            }) if client == identity && env::set_current_dir(&cwd).is_ok() => {
                let Ok(finished) = abort_with_client(&stream, socket)
                else {
                    continue;
                };
                requests += 1;
                set_env(env);
                // The client refuses to run with invalid limits.
                if let Ok(it) = Limits::from_env() {
                    limits = it;
                }
                let response = expand(&mut workspace, sources, &options);
                finished.store(true, Ordering::SeqCst);
                // The client may be gone by now. Dropping `stream` alone would
                // not hang up: the thread watching the client has it, too.
                _ = send(&mut stream, &response);
                _ = stream.shutdown(Shutdown::Both);
            }
            // The client notices the missing response.
            _ => {}
        }
    }

    _ = fs::remove_file(identity_file(socket));
    fs::remove_file(socket).map_err(ExpandemError::wrap)?;
    drop(stopped_by);
    return Ok(());
}

/// Replaces the environment, which Cargo and the proc-macro server inherit.
/// Both start anew on every request, so nothing of the previous one remains.
fn set_env(vars: Vec<(OsString, OsString)>) {
    // SAFETY: no other thread accesses the environment outside of `std::env`,
    // which synchronizes: those of this module do not use it, and those of
    // rust-analyzer are idle between requests.
    unsafe {
        for (name, _) in env::vars_os() {
            if !vars.iter().any(|(it, _)| *it == name) {
                env::remove_var(name);
            }
        }
        for (name, value) in vars {
            env::set_var(name, value);
        }
    }
}

fn expand(
    workspace: &mut Workspace,
    sources: Vec<PathBuf>,
    options: &Options,
) -> Response {
    let mut pending = sources
        .into_iter()
        .map(AbsPathBuf::assert_utf8)
        .enumerate()
        .collect();
    let mut response = Response::new();
    expand_next(workspace, &mut pending, options, &mut |index, result| {
        response.push((index, result.map_err(|it| it.to_string())));
    });
    return response;
}

/// Kills this process and its children once the client of `stream` goes away,
/// unless the returned flag is set. Otherwise a build script or procedural
/// macro that hangs would block every later client.
fn abort_with_client(
    stream: &UnixStream,
    socket: &Path,
) -> io::Result<Arc<AtomicBool>> {
    let finished = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&finished);
    let mut stream = stream.try_clone()?;
    let socket = socket.to_owned();
    thread::spawn(move || {
        // The client sends nothing more, so this waits for it to hang up.
        _ = stream.read(&mut [0]);
        if !flag.load(Ordering::SeqCst) {
            // Make the next client start a daemon instead of reaching this one.
            _ = fs::remove_file(socket);
            // SAFETY: `kill` has no memory safety requirements. Process group
            // 0 is the group of the caller, created in `connect_or_start`.
            unsafe { libc::kill(0, libc::SIGKILL) };
        }
    });
    return Ok(finished);
}

fn send(
    stream: &mut UnixStream,
    message: &impl Serialize,
) -> io::Result<()> {
    let mut message = serde_json::to_vec(message)?;
    message.push(b'\n');
    return stream.write_all(&message);
}

fn receive(stream: &UnixStream) -> io::Result<Request> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    let mut request = Vec::new();
    BufReader::new(stream).read_until(b'\n', &mut request)?;
    stream.set_read_timeout(None)?;
    return Ok(serde_json::from_slice(&request)?);
}

/// Replaces a daemon that this client cannot use.
fn connect_or_start(
    socket: &Path,
    identity: &Identity,
) -> io::Result<UnixStream> {
    match UnixStream::connect(socket) {
        Ok(stream) => {
            let running = fs::read(identity_file(socket))
                .ok()
                .and_then(|it| serde_json::from_slice(&it).ok())
                .unwrap_or_default();
            if running == *identity {
                return Ok(stream);
            }
            warn!(
                "replacing the daemon of this project, because it differs in {}",
                differences(&running, identity),
            );
            // Another client may have stopped it already.
            _ = stop_peer(stream);
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        // A daemon that exits by itself removes its socket.
        Err(_) => warn!(
            "starting a new daemon, because the previous one was killed or crashed"
        ),
    }

    let mut command = Command::new(env::current_exe()?);
    command.arg(format!("--{SERVE_FLAG}")).arg(socket);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Interrupting the client must not signal the daemon.
        .process_group(0)
        .spawn()?;

    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(err) if Instant::now() > deadline => return Err(err),
            Err(_) => thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Returns nothing if another daemon serves `socket` already.
fn bind(
    socket: &Path,
    identity: &Identity,
) -> io::Result<Option<UnixListener>> {
    // Held until the file is dropped.
    let lock = File::create(socket.with_file_name("lock"))?;
    lock.lock()?;
    if UnixStream::connect(socket).is_ok() {
        return Ok(None);
    }
    match fs::remove_file(socket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    fs::write(identity_file(socket), serde_json::to_vec(identity)?)?;
    return UnixListener::bind(socket).map(Some);
}

/// A directory only the user can access.
fn runtime_dir() -> io::Result<PathBuf> {
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .filter(|it| !it.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|it| it.join(".cache")))
        .ok_or_else(|| io::Error::other("no home directory"))?
        .join("expandem");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
    return Ok(dir);
}

/// What a daemon cannot take over from a client, by name. Stored next to the
/// socket, where clients of any version can read it.
type Identity = BTreeMap<String, String>;

fn identity() -> io::Result<Identity> {
    let exe = env::current_exe()?;
    let meta = fs::metadata(&exe)?;
    let file = format!(
        "device {} inode {} changed {}.{:09}",
        meta.dev(),
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec(),
    );
    let mut identity = Identity::from([
        ("version".to_owned(), env!("CARGO_PKG_VERSION").to_owned()),
        ("executable path".to_owned(), exe.display().to_string()),
        ("executable file".to_owned(), file),
    ]);
    if let Ok(it) = fs::read_link("/proc/self/ns/mnt") {
        identity.insert("mounts".to_owned(), it.display().to_string());
    }
    return Ok(identity);
}

fn identity_file(socket: &Path) -> PathBuf {
    return socket.with_extension("json");
}

fn differences(
    running: &Identity,
    wanted: &Identity,
) -> String {
    let names = running.keys().chain(wanted.keys()).collect::<BTreeSet<_>>();
    let value = |of: &Identity, name| {
        of.get(name)
            .map_or("unknown".to_owned(), |it| format!("`{it}`"))
    };
    return names
        .into_iter()
        .filter(|name| running.get(*name) != wanted.get(*name))
        .map(|name| {
            format!(
                "{name}: {} -> {}",
                value(running, name),
                value(wanted, name),
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
}

/// Decides which sources share a daemon. A wrong guess costs time only: the
/// daemon asks Cargo for the workspace on every request.
fn workspace_dir(source: &Path) -> &Path {
    let mut package = None;
    for dir in source.ancestors().skip(1) {
        let Ok(manifest) = fs::read_to_string(dir.join("Cargo.toml"))
        else {
            continue;
        };
        if manifest.contains("[workspace") {
            return dir;
        }
        package = package.or(Some(dir));
    }
    return package.unwrap_or(source);
}
