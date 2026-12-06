use expandem::parse_options;

fn main() {
    // env_logger::Builder::new()
    //     .parse_write_style("RUST_LOG_STYLE")
    //     .filter_level(log::LevelFilter::Trace)
    //     .init();

    env_logger::init();

    let mut args = std::env::args();
    let bin = args.next();

    let options = match parse_options(bin.as_deref(), args) {
        Ok(it) => it,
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
