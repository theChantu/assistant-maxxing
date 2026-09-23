use std::{
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
};

use assistant_maxxing::cli::{
    ApiClient, ChatArgs, Cli, CliCommand, CliConfig, CliError, ExitClass, read_user_data_archive,
    write_commands, write_execute_response, write_me, write_user_data_archive,
};
use clap::Parser;
use uuid::Uuid;

#[tokio::main]
async fn main() -> ExitCode {
    dotenvy::dotenv().ok();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            return ExitCode::from(u8::try_from(code).unwrap_or(ExitClass::Local.code()));
        }
    };
    let result = run(cli).await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(error.class().code())
        }
    }
}

async fn run(cli: Cli) -> Result<(), CliError> {
    let client = ApiClient::new(CliConfig::from_env()?)?;
    let stdout = io::stdout();
    let mut output = stdout.lock();
    match cli.command {
        CliCommand::Exec(args) => {
            let key = args
                .idempotency_key
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let response = client
                .execute(args.input.join(" "), args.delivery_transport, &key)
                .await?;
            write_execute_response(&response, args.output.as_deref(), args.force, &mut output)
        }
        CliCommand::Chat(args) => {
            let stdin = io::stdin();
            let interactive = stdin.is_terminal();
            let mut input = stdin.lock();
            run_chat(&client, args, interactive, &mut input, &mut output).await
        }
        CliCommand::Commands => {
            let response = client.commands().await?;
            write_commands(&response, &mut output)
        }
        CliCommand::Me => {
            let response = client.me().await?;
            write_me(&response, &mut output)
        }
        CliCommand::DataExport(args) => {
            let archive = client.export_user_data().await?;
            write_user_data_archive(&archive, &args.output, args.force)?;
            writeln!(output, "Exported user data to {}", args.output.display())
                .map_err(|_| CliError::unexpected("failed to write command output"))
        }
        CliCommand::DataRestore(args) => {
            let archive = read_user_data_archive(&args.input)?;
            let key = args
                .idempotency_key
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let response = client.restore_user_data(archive, &key).await?;
            writeln!(
                output,
                "Restored {} conversations, {} memories, {} reminders, {} todos, and {} automations.",
                response.conversations,
                response.memories,
                response.reminders,
                response.todos,
                response.automations
            )
            .map_err(|_| CliError::unexpected("failed to write command output"))
        }
        CliCommand::AccountDelete(args) => {
            debug_assert!(args.confirm_delete_my_account);
            client.delete_account().await?;
            writeln!(output, "Account permanently deleted.")
                .map_err(|_| CliError::unexpected("failed to write command output"))
        }
    }
}

async fn run_chat(
    client: &ApiClient,
    args: ChatArgs,
    interactive: bool,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<(), CliError> {
    let mut line = String::new();
    loop {
        if interactive {
            write!(output, "> ")
                .and_then(|()| output.flush())
                .map_err(|_| CliError::unexpected("failed to write command output"))?;
        }
        line.clear();
        if input
            .read_line(&mut line)
            .map_err(|_| CliError::unexpected("failed to read standard input"))?
            == 0
        {
            break;
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        if line == "/quit" {
            break;
        }

        let idempotency_key = Uuid::new_v4().to_string();
        let response = client
            .execute(
                line.clone(),
                args.delivery_transport.clone(),
                &idempotency_key,
            )
            .await?;
        write_execute_response(&response, args.output.as_deref(), args.force, output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::{Value, json};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    use super::*;

    #[tokio::test]
    async fn chat_preserves_slash_commands_and_stops_at_quit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/execute"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "api_version": "v1",
                "request_id": "request-1",
                "outcome": "listed",
                "approvals": []
            })))
            .mount(&server)
            .await;
        let client =
            ApiClient::new(CliConfig::new(&server.uri(), "test-token".to_owned()).unwrap())
                .unwrap();
        let mut input = Cursor::new(b"/models\n/quit\nignored\n");
        let mut output = Vec::new();

        run_chat(
            &client,
            ChatArgs {
                delivery_transport: "telegram".to_owned(),
                output: None,
                force: false,
            },
            false,
            &mut input,
            &mut output,
        )
        .await
        .unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["input"], "/models");
        assert_eq!(body["delivery_transport"], "telegram");
        let key = requests[0]
            .headers
            .get("idempotency-key")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(Uuid::parse_str(key).is_ok());
        assert_eq!(String::from_utf8(output).unwrap(), "listed\n");
    }
}
