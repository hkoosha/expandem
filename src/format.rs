//! Formats results with the rustfmt, and the configuration, of their workspace.

use ra_ap_ide::Edition;
use ra_ap_ide_db::syntax_helpers::LexedStr;
use ra_ap_syntax::SyntaxKind::{
    COMMENT,
    WHITESPACE,
};
use std::env;
use std::io::Write;
use std::path::Path;
use std::process::{
    Command,
    Output,
    Stdio,
};
use std::thread;

/// Ends the warning of a stable rustfmt for each option it ignores.
const NIGHTLY_ONLY: &str = "only available in nightly channel";

/// Formats `source` as rustfmt does a file in `dir`. Never fails, but returns a
/// warning if the result is not formatted as configured.
pub(crate) fn format(
    source: &str,
    dir: &Path,
    edition: Edition,
) -> (String, Option<String>) {
    // rustfmt leaves expressions that it cannot fit into the maximum width as
    // they are, including their trailing blanks.
    let source = drop_trailing_blanks(source);

    let rustfmt = env::var_os("RUSTFMT")
        .filter(|it| !it.is_empty())
        .unwrap_or_else(|| "rustfmt".into());
    let output = run(Command::new(rustfmt), &source, dir, edition);
    let needs_nightly = output.as_ref().is_ok_and(|it| {
        String::from_utf8_lossy(&it.stderr).contains(NIGHTLY_ONLY)
    });
    let formatted = output.and_then(text_of);
    if !needs_nightly {
        return match formatted {
            Ok(it) => (it, None),
            Err(err) => (source, Some(format!("not formatted: {err}"))),
        };
    }

    let mut nightly = Command::new("rustup");
    nightly.args(["run", "nightly", "rustfmt"]);
    let nightly = run(nightly, &source, dir, edition).and_then(text_of);
    return match (nightly, formatted) {
        (Ok(it), _) => (it, None),
        (Err(err), Ok(it)) => {
            let warning = format!(
                "formatted without the options that require a nightly rustfmt: {err}"
            );
            (it, Some(warning))
        }
        (Err(err), Err(_)) => (source, Some(format!("not formatted: {err}"))),
    };
}

fn run(
    mut rustfmt: Command,
    source: &str,
    dir: &Path,
    edition: Edition,
) -> Result<Output, String> {
    // rustfmt searches its configuration, and rustup the toolchain, from the
    // current directory upwards.
    let mut child = rustfmt
        .arg("--edition")
        .arg(edition.to_string())
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            format!("cannot run {}: {err}", rustfmt.get_program().display())
        })?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    return thread::scope(|scope| {
        // Fails if rustfmt exits early; its output tells why.
        scope.spawn(move || _ = stdin.write_all(source.as_bytes()));
        return child.wait_with_output().map_err(|err| err.to_string());
    });
}

fn text_of(output: Output) -> Result<String, String> {
    // rustfmt also exits with 1 if it formatted the source, but something in it
    // violates the configuration, such as `error_on_line_overflow`.
    let is_formatted = output.status.success()
        || output.status.code() == Some(1) && !output.stdout.is_empty();
    if is_formatted {
        return String::from_utf8(output.stdout).map_err(|it| it.to_string());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    return Err(match message.trim() {
        "" => format!("rustfmt failed: {}", output.status),
        it => it.to_owned(),
    });
}

/// Drops spaces and tabs at the end of each line, except in literals and
/// documentation, where they have a meaning.
pub(crate) fn drop_trailing_blanks(source: &str) -> String {
    let lexed = LexedStr::new(Edition::CURRENT, source);
    let mut output = String::with_capacity(source.len());
    for index in 0..lexed.len() {
        let text = lexed.text(index);
        let ends_line = match lexed.kind(index) {
            WHITESPACE => index + 1 == lexed.len(),
            COMMENT => text.starts_with("//"),
            _ => {
                output.push_str(text);
                continue;
            }
        };
        for line in text.split_inclusive('\n') {
            let content = line.trim_end_matches(['\r', '\n']);
            let line_end = &line[content.len()..];
            if ends_line || !line_end.is_empty() {
                output.push_str(content.trim_end_matches([' ', '\t']));
            }
            else {
                output.push_str(content);
            }
            output.push_str(line_end);
        }
    }
    return output;
}
