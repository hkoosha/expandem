use expandem::{
    Action,
    parse_options,
};

fn main() {
    // env_logger::Builder::new()
    //     .parse_write_style("RUST_LOG_STYLE")
    //     .filter_level(log::LevelFilter::Trace)
    //     .init();

    // Replacing a daemon makes a run slow; tell why without being asked.
    let filter = env_logger::Env::default()
        .default_filter_or("error,expandem::daemon=warn");
    env_logger::init_from_env(filter);

    let mut args = std::env::args();
    let bin = args.next();

    let options = match parse_options(bin.as_deref(), args) {
        Ok(Action::Expand(it)) => it,
        Ok(Action::StopDaemons) => return finish(expandem::stop_daemons()),
        Ok(Action::ServeDaemon(socket)) => {
            return finish(expandem::serve_daemon(&socket));
        }
        Err((stderr, exit_code)) => {
            eprintln!("{stderr}");
            std::process::exit(exit_code);
        }
    };

    let mut failed = false;
    expandem::expand(&options, |source, output| {
        let written =
            output.and_then(|it| expandem::write_output(&options, source, &it));
        if let Err(err) = written {
            eprintln!("{}: {err}", source.display());
            failed = true;
        }
    });
    if failed {
        std::process::exit(1);
    }
}

fn finish(result: Result<(), expandem::ExpandemError>) {
    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
