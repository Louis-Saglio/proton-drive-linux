use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match pdrive::run(&args, &mut std::io::stdout(), &mut std::io::stderr()) {
        Ok(pdrive::Exit::Success) => ExitCode::SUCCESS,
        Ok(pdrive::Exit::Usage) => ExitCode::from(2),
        // Nothing left to report to: stdout or stderr itself is what failed.
        Err(pdrive::RunError::Output(_)) => ExitCode::FAILURE,
    }
}
