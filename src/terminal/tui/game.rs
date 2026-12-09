use super::*;

pub(super) async fn launch_game(
    client: &LocalControlClient,
) -> Result<ExitStatus, GameLaunchError> {
    let executable = game_executable_path(
        &std::env::current_exe().map_err(GameLaunchError::CurrentExecutable)?,
        std::env::var_os("ASSISTANT_MAXXING_GAME_EXECUTABLE"),
    )?;
    if !executable.is_file() {
        return Err(GameLaunchError::NotInstalled);
    }
    let game_session = client
        .create_game_session()
        .await
        .map_err(GameLaunchError::Control)?;
    let mut command = configured_game_command(&executable, &game_session);
    let result = match command.spawn() {
        Ok(mut child) => {
            let mut heartbeat = tokio::time::interval(ATTACHMENT_HEARTBEAT);
            loop {
                tokio::select! {
                    status = child.wait() => break status.map_err(GameLaunchError::Wait),
                    _ = heartbeat.tick() => {
                        if let Err(error) = client.heartbeat().await {
                            break Err(GameLaunchError::Control(error));
                        }
                        if let Err(error) = client
                            .refresh_game_session(&game_session.session_id)
                            .await
                        {
                            break Err(GameLaunchError::Control(error));
                        }
                    },
                }
            }
        }
        Err(error) => Err(GameLaunchError::Start(error)),
    };
    let revoke_result = client
        .revoke_game_session(&game_session.session_id)
        .await
        .map_err(GameLaunchError::Control);
    match (result, revoke_result) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(status), Ok(())) => Ok(status),
    }
}

pub(super) fn configured_game_command(
    executable: &Path,
    game_session: &GameSessionLaunch,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command.env_clear();
    for key in GAME_ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Some(directory) = executable.parent() {
        command.current_dir(directory);
    }
    command
        .env("ASSISTANT_API_URL", &game_session.api_url)
        .env("ASSISTANT_API_TOKEN", &game_session.credential)
        .kill_on_drop(true);
    command
}

pub(super) fn game_executable_path(
    assistant_executable: &Path,
    configured: Option<OsString>,
) -> Result<PathBuf, GameLaunchError> {
    if let Some(configured) = configured {
        let path = PathBuf::from(configured);
        return path
            .is_absolute()
            .then_some(path)
            .ok_or(GameLaunchError::ConfiguredPathNotAbsolute);
    }
    let directory = assistant_executable
        .parent()
        .ok_or(GameLaunchError::MissingExecutableDirectory)?;
    Ok(directory.join(format!("assistant-game{}", std::env::consts::EXE_SUFFIX)))
}

pub(super) fn record_game_result(
    state: &mut WorkspaceState,
    result: Result<ExitStatus, GameLaunchError>,
) {
    let message = match result {
        Ok(status) if status.success() => "Game closed. Welcome back.".to_owned(),
        Ok(status) => format!(
            "The game exited unsuccessfully ({}).",
            status
                .code()
                .map_or_else(|| "terminated".to_owned(), |code| format!("code {code}"))
        ),
        Err(error) => format!("Game launch failed: {error}"),
    };
    state.append_chat(ChatEntry::notice(message));
    state.tab = Tab::Chat;
    state.scroll = 0;
}

#[derive(Debug, Error)]
pub(super) enum GameLaunchError {
    #[error("could not locate the running assistant executable")]
    CurrentExecutable(#[source] io::Error),
    #[error("the configured game executable path must be absolute")]
    ConfiguredPathNotAbsolute,
    #[error("the assistant executable has no parent directory")]
    MissingExecutableDirectory,
    #[error(
        "the game executable is not installed; build or install assistant-game beside assistant-maxxing"
    )]
    NotInstalled,
    #[error("the game process could not be started")]
    Start(#[source] io::Error),
    #[error("the game process could not be observed")]
    Wait(#[source] io::Error),
    #[error("the assistant connection was lost while the game was running")]
    Control(#[source] LocalControlError),
}
