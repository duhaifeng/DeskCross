mod app;
mod clipboard;
mod config;
mod discovery;
mod engine;
mod i18n;
mod input;
mod layout;
mod layout_canvas;
mod net;
mod platform;
mod protocol;
mod style;
mod tls;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "deskcross", about = "Share one keyboard and mouse across computers")]
struct Args {
    #[arg(long)]
    server: bool,
    #[arg(long)]
    connect: Option<String>,
    #[arg(long)]
    pair: Option<String>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args = Args::parse();
    if args.server || args.connect.is_some() {
        return run_headless(args);
    }
    iced::application(app::DeskCross::boot, app::DeskCross::update, app::DeskCross::view)
        .title("DeskCross")
        .subscription(app::DeskCross::subscription)
        .theme(|_: &app::DeskCross| style::theme())
        .antialiasing(true)
        .window_size((1120.0, 740.0))
        .run()?;
    Ok(())
}

fn run_headless(args: Args) -> anyhow::Result<()> {
    let mut config = config::Config::load_or_create()?;
    if let Some(pair) = args.pair {
        config.pair_code = pair;
    }
    let lang = config.language.resolve();
    let handle = if args.server {
        engine::start_server(config)?
    } else {
        engine::start_client(config, args.connect.unwrap())?
    };
    println!("{}", crate::i18n::status(lang, &handle.status.borrow().message));
    println!(
        "{} {}",
        crate::i18n::t(lang, crate::i18n::Key::PairCodePrint),
        handle.status.borrow().pair_code
    );
    let mut last = handle.status.borrow().message.clone();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let status = handle.status.borrow().clone();
        if status.message != last {
            println!("{}", crate::i18n::status(lang, &status.message));
            last = status.message.clone();
        }
        if !status.running {
            break;
        }
    }
    Ok(())
}
