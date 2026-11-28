use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let environment = pdrive::Environment {
        session_file: std::env::var_os("PDRIVE_SESSION_FILE"),
        api_url: std::env::var_os("PDRIVE_API_URL"),
        state_home: std::env::var_os("XDG_STATE_HOME"),
        data_home: std::env::var_os("XDG_DATA_HOME"),
        home: std::env::var_os("HOME"),
        notify_socket: std::env::var_os("NOTIFY_SOCKET"),
        daemon_timings: std::env::var_os("PDRIVE_DAEMON_TIMINGS"),
        runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
        systemctl: std::env::var_os("PDRIVE_SYSTEMCTL"),
    };
    match pdrive::run(
        &args,
        &environment,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ) {
        Ok(pdrive::Exit::Success) => ExitCode::SUCCESS,
        // An output error has nothing left to report to: stdout or stderr itself failed.
        Ok(pdrive::Exit::Failure) | Err(pdrive::RunError::Output(_)) => ExitCode::FAILURE,
        Ok(pdrive::Exit::Usage) => ExitCode::from(2),
        Ok(pdrive::Exit::NotRunning) => ExitCode::from(3),
    }
}
