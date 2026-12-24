//! The daemon must answer as a run without it would, whatever changed since the
//! last request.
#![cfg(unix)]

use std::fs;
use std::path::{
    Path,
    PathBuf,
};
use std::process::{
    Command,
    Stdio,
};
use std::time::{
    Duration,
    Instant,
};

const MACROS: &str = r#"
use proc_macro::TokenStream;
use std::sync::atomic::{AtomicU32, Ordering};

static CALLS: AtomicU32 = AtomicU32::new(0);

/// Depends on a file nobody is told about, and on the state of the process.
#[proc_macro]
pub fn template(_: TokenStream) -> TokenStream {
    let text = std::fs::read_to_string(
        concat!(env!("CARGO_MANIFEST_DIR"), "/template.txt"),
    )
    .unwrap();
    while text.trim() == "hang" {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let calls = CALLS.fetch_add(1, Ordering::SeqCst);
    format!("const TEMPLATE: &str = \"{} v1 call{calls}\";", text.trim())
        .parse()
        .unwrap()
}
"#;

const MAIN: &str = r#"
#[macro_use]
mod rules;
include!(concat!(env!("OUT_DIR"), "/generated.rs"));

macros::template!();
rule!();
generated!();
extra!();
config!();
fn main() {}
"#;

struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        _ = fs::remove_dir_all(&dir);
        let project = Project { dir };
        project.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"macros\"]\nresolver = \"3\"\n",
        );
        project.manifest("");
        project.write(
            "app/build.rs",
            r#"fn main() {
    println!("cargo::rerun-if-changed=input.txt");
    println!("cargo::rustc-check-cfg=cfg(from_config)");
    let input = std::fs::read_to_string("input.txt").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(
        format!("{out}/generated.rs"),
        format!(
            "macro_rules! generated {{ () => {{ const GENERATED: &str = \"{}\"; }} }}",
            input.trim(),
        ),
    )
    .unwrap();
}
"#,
        );
        project.write("app/input.txt", "input1");
        project.write("app/src/main.rs", MAIN);
        project.rules("rule1");
        project.write(
            "macros/Cargo.toml",
            "[package]\nname = \"macros\"\nedition = \"2024\"\n\
             [lib]\nproc-macro = true\n",
        );
        project.write("macros/src/lib.rs", MACROS);
        project.write("macros/template.txt", "template1");
        return project;
    }

    fn write(
        &self,
        path: &str,
        contents: &str,
    ) {
        let path = self.dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn manifest(
        &self,
        default_features: &str,
    ) {
        self.write(
            "app/Cargo.toml",
            &format!(
                "[package]\nname = \"app\"\nedition = \"2024\"\n\
                 [dependencies]\nmacros = {{ path = \"../macros\" }}\n\
                 [features]\ndefault = [{default_features}]\nextra = []\n",
            ),
        );
    }

    fn rules(
        &self,
        value: &str,
    ) {
        self.write(
            "app/src/rules.rs",
            &format!(
                r#"
macro_rules! rule {{ () => {{ const RULE: &str = "{value}"; }} }}
#[cfg(feature = "extra")]
macro_rules! extra {{ () => {{ const EXTRA: bool = true; }} }}
#[cfg(not(feature = "extra"))]
macro_rules! extra {{ () => {{ const EXTRA: bool = false; }} }}
#[cfg(from_config)]
macro_rules! config {{ () => {{ const CONFIG: bool = true; }} }}
#[cfg(not(from_config))]
macro_rules! config {{ () => {{ const CONFIG: bool = false; }} }}
"#,
            ),
        );
    }

    fn command(
        &self,
        args: &[&str],
    ) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_expandem"));
        command
            .args(args)
            .current_dir(&self.dir)
            .env("XDG_RUNTIME_DIR", &self.dir)
            .env("CARGO_NET_OFFLINE", "true")
            .env_remove("RUSTFLAGS")
            .stdin(Stdio::null());
        return command;
    }

    fn sockets(&self) -> usize {
        return fs::read_dir(self.dir.join("expandem")).map_or(0, |it| {
            it.filter(|it| {
                let path = it.as_ref().unwrap().path();
                path.extension().is_some_and(|it| it == "sock")
            })
            .count()
        });
    }

    /// Expands the main file with and without the daemon.
    fn expand(&self) -> String {
        let source = "app/src/main.rs";
        let warm = self.command(&["--daemon", source]).output().unwrap();
        let cold = self.command(&[source]).output().unwrap();
        // The client logs an error there if the daemon did not answer.
        assert_eq!(
            String::from_utf8_lossy(&warm.stderr),
            String::from_utf8_lossy(&cold.stderr),
        );
        assert_eq!(
            String::from_utf8_lossy(&warm.stdout),
            String::from_utf8_lossy(&cold.stdout),
        );
        assert_eq!(warm.status, cold.status);
        return String::from_utf8(warm.stdout).unwrap();
    }

    fn assert_expands_to(
        &self,
        expected: &[&str],
    ) {
        let output = self.expand();
        for it in expected {
            assert!(output.contains(it), "missing {it:?} in:\n{output}");
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        _ = self.command(&["--stop-daemon"]).status();
    }
}

#[test]
fn sees_every_change_since_the_last_request() {
    let project = Project::new("changes");
    project.assert_expands_to(&[
        "\"template1 v1 call0\"",
        "\"rule1\"",
        "\"input1\"",
        "EXTRA: bool = false",
        "CONFIG: bool = false",
    ]);

    // Nothing changed, but a new process expands the procedural macros.
    project.assert_expands_to(&["\"template1 v1 call0\"", "\"rule1\""]);

    // Same size, same modification time.
    let rules = project.dir.join("app/src/rules.rs");
    let modified = fs::metadata(&rules).unwrap().modified().unwrap();
    project.rules("rule2");
    fs::File::options()
        .write(true)
        .open(&rules)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    project.assert_expands_to(&["\"rule2\""]);

    // Read by the procedural macro only.
    project.write("macros/template.txt", "template2");
    project.assert_expands_to(&["\"template2 v1 call0\""]);

    // Read by the build script only.
    project.write("app/input.txt", "input2");
    project.assert_expands_to(&["\"input2\""]);

    project.write("macros/src/lib.rs", &MACROS.replace("v1", "v2"));
    project.assert_expands_to(&["\"template2 v2 call0\""]);

    // A module that is missing at first, and again later.
    project.write(
        "app/src/main.rs",
        &format!("{MAIN}\nmod late;\nlate::late!();\n"),
    );
    assert_eq!(project.expand(), "");
    project.write(
        "app/src/late.rs",
        "macro_rules! late { () => { const LATE: &str = \"late\"; } }\n\
         pub(crate) use late;\n",
    );
    project.assert_expands_to(&["\"late\""]);
    fs::remove_file(project.dir.join("app/src/late.rs")).unwrap();
    assert_eq!(project.expand(), "");
    project.write("app/src/main.rs", MAIN);

    project.manifest("\"extra\"");
    project.assert_expands_to(&["EXTRA: bool = true"]);

    project.write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"--cfg\", \"from_config\"]\n",
    );
    project.assert_expands_to(&["CONFIG: bool = true"]);

    // A failing request must not spoil the next one.
    let manifest = fs::read_to_string(project.dir.join("Cargo.toml")).unwrap();
    project.write("Cargo.toml", "[workspace");
    project.rules("rule3");
    assert_eq!(project.expand(), "");
    project.write("Cargo.toml", &manifest);
    project.assert_expands_to(&["\"rule3\"", "\"template2 v2 call0\""]);

    assert_eq!(project.sockets(), 1);
}

#[test]
fn takes_limits_from_the_environment() {
    let project = Project::new("limits");
    let expand = |name: &str, value: &str| {
        return project
            .command(&["--daemon", "app/src/main.rs"])
            .env(name, value)
            .output()
            .unwrap();
    };
    for name in ["EXPANDEM_DAEMON_IDLE_SECS", "EXPANDEM_DAEMON_MAX_REQUESTS"] {
        for value in ["", "-1", "ten"] {
            let output = expand(name, value);
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr).contains(name));
        }
    }
    assert_eq!(project.sockets(), 0);

    for name in ["EXPANDEM_DAEMON_IDLE_SECS", "EXPANDEM_DAEMON_MAX_REQUESTS"] {
        assert!(expand(name, "1").status.success());
        let started = Instant::now();
        while project.sockets() != 0 {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    assert!(expand("EXPANDEM_DAEMON_IDLE_SECS", "0").status.success());
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(project.sockets(), 1);
}

#[test]
fn replaces_the_daemon_of_another_executable() {
    let project = Project::new("executables");
    let copy = project.dir.join("copy");
    fs::copy(env!("CARGO_BIN_EXE_expandem"), &copy).unwrap();
    let expand = |executable: &Path| {
        let output = Command::new(executable)
            .args(["--daemon", "app/src/main.rs"])
            .current_dir(&project.dir)
            .env("XDG_RUNTIME_DIR", &project.dir)
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(project.sockets(), 1);
        return String::from_utf8(output.stderr).unwrap();
    };
    let original = Path::new(env!("CARGO_BIN_EXE_expandem"));
    assert_eq!(expand(original), "");
    let message = expand(&copy);
    assert!(message.contains("replacing the daemon"), "{message}");
    assert!(message.contains("executable path: `"), "{message}");
    assert!(!message.contains("without the daemon"), "{message}");
    assert_eq!(expand(&copy), "");
}

#[test]
fn uses_the_environment_of_each_client() {
    let project = Project::new("environments");
    let expand = |flags: &str| {
        let output = project
            .command(&["--daemon", "app/src/main.rs"])
            .env("RUSTFLAGS", flags)
            .env(format!("UNRELATED_{}", flags.len()), "1")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        return String::from_utf8(output.stdout).unwrap();
    };
    assert!(expand("").contains("CONFIG: bool = false"));
    assert!(expand("--cfg from_config").contains("CONFIG: bool = true"));
    assert!(expand("").contains("CONFIG: bool = false"));
    assert_eq!(project.sockets(), 1);

    assert!(
        project
            .command(&["--stop-daemon"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(project.sockets(), 0);
}

#[test]
fn survives_an_interrupted_client() {
    let project = Project::new("interrupted");
    project.write("macros/template.txt", "hang");
    let mut client = project
        .command(&["--daemon", "app/src/main.rs"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while project.sockets() == 0 {
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    // Long enough to reach the macro; the test passes earlier than that, too.
    std::thread::sleep(Duration::from_secs(5));
    assert!(client.try_wait().unwrap().is_none());
    client.kill().unwrap();
    client.wait().unwrap();

    project.write("macros/template.txt", "resumed");
    project.assert_expands_to(&["\"resumed v1 call0\""]);
}
