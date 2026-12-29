use expandem::{
    Action,
    parse_options,
};
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let started = Instant::now();

    // env_logger::Builder::new()
    //     .parse_write_style("RUST_LOG_STYLE")
    //     .filter_level(log::LevelFilter::Trace)
    //     .init();

    // Replacing a daemon makes a run slow; tell why without being asked.
    let filter = env_logger::Env::default()
        .default_filter_or("error,expandem::daemon=warn");
    env_logger::init_from_env(filter);

    let options = match parse_options(std::env::args_os()) {
        Ok(Action::Expand(it)) => it,
        Ok(Action::StopDaemons) => return finish(expandem::stop_daemons()),
        Ok(Action::ServeDaemon(socket)) => {
            return finish(expandem::serve_daemon(&socket));
        }
        Ok(Action::Autocomplete(script)) => {
            print!("{script}");
            return ExitCode::SUCCESS;
        }
        Err(err) => err.exit(),
    };

    let mut exit_code = ExitCode::SUCCESS;
    let unmatched = expandem::expand(&options, |source, expansion| {
        let path = source.path.display();
        let written = expansion.and_then(|it| {
            if options.timed {
                eprintln!("time: {path}: {:.1?}", it.elapsed);
            }
            if let Some(warning) = &it.warning {
                eprintln!("warning: {path}: {warning}");
            }
            return source.write(&it.output);
        });
        if let Err(err) = written {
            eprintln!("{path}: {err}");
            exit_code = ExitCode::FAILURE;
        }
    });
    for selector in unmatched {
        eprintln!("warning: no macro matches `{selector}`");
    }
    if options.timed {
        eprintln!("time: total: {:.1?}", started.elapsed());
    }
    return exit_code;
}

fn finish(result: Result<(), expandem::ExpandemError>) -> ExitCode {
    if let Err(err) = result {
        eprintln!("{err}");
        return ExitCode::FAILURE;
    }
    return ExitCode::SUCCESS;
}
