//! RHD CLI - Command-line interface for rhd_chat_server

use clap::Parser;

use rhd_app::cli::{Cli, Command};
use rhd_app::commands;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Command::Chats { subcommand } => {
            commands::chats::execute(subcommand).await?;
        }
        Command::Messages { chat_id, all } => {
            commands::messages::execute(chat_id, all).await?;
        }
        Command::Queue { subcommand } => {
            commands::queue::execute(subcommand).await?;
        }
        Command::CreateChat { title, tags } => {
            commands::create_chat::execute(title, tags).await?;
        }
        Command::Plugins { subcommand } => {
            commands::plugins::execute(subcommand).await?;
        }
        Command::Start { config_path } => {
            commands::start::execute(config_path).await?;
        }
    }

    Ok(())
}
