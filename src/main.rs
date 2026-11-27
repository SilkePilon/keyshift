mod auto;
mod billing;
mod claude;
mod cli;
mod codex;
mod fsutil;
mod http;
mod model;
mod money;
mod secrets;
mod shell;
mod state;
mod switcher;
mod timeutil;
mod ui;
mod usage;

pub const APP_ID: &str = "io.github.SilkePilon.Keyshift";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = cli::run(&args) {
        return code;
    }
    ui::run()
}
