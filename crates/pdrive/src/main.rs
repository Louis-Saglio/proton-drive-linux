use std::process::ExitCode;

use pdrive::secret_store::SecretServiceAccess;

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let api_url = std::env::var_os("PDRIVE_API_URL");
    // Against a test server, the keyring is only ever a private one that the test started and
    // named twice (its bus, and the same address in `PDRIVE_TEST_KEYRING_BUS`): a test that
    // forgets it is refused the keyring instead of reaching the developer's own.
    let secret_service = match (
        &api_url,
        std::env::var_os("PDRIVE_TEST_KEYRING_BUS"),
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS"),
    ) {
        (None, _, _) => SecretServiceAccess::SessionBus,
        (Some(_), Some(private), Some(bus)) if !private.is_empty() && private == bus => {
            SecretServiceAccess::SessionBus
        }
        (Some(_), _, _) => SecretServiceAccess::Refused,
    };
    let environment = pdrive::Environment {
        session_file: std::env::var_os("PDRIVE_SESSION_FILE"),
        api_url,
        state_home: std::env::var_os("XDG_STATE_HOME"),
        data_home: std::env::var_os("XDG_DATA_HOME"),
        home: std::env::var_os("HOME"),
        notify_socket: std::env::var_os("NOTIFY_SOCKET"),
        daemon_timings: std::env::var_os("PDRIVE_DAEMON_TIMINGS"),
        runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
        systemctl: std::env::var_os("PDRIVE_SYSTEMCTL"),
        secret_service,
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
