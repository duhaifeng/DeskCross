mod app;
mod clipboard;
mod config;
mod discovery;
mod engine;
mod i18n;
mod input;
mod keymap;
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
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    tls::install_crypto_provider();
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
    let config = std::sync::Arc::new(parking_lot::Mutex::new(config::Config::load_or_create()?));
    let lang = config.lock().language.resolve();
    // 调用 src/engine.rs 的 start；--server 表示把本机设为主机
    let handle = engine::start(config.clone())?;
    if args.server {
        let id = config.lock().id.clone();
        handle.set_primary(id);
    }
    if let Some(addr) = args.connect {
        handle.connect(addr);
    }
    println!("{}", crate::i18n::status(lang, &handle.status.borrow().message));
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
