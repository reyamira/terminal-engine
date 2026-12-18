//! Run a literal command without a display or interactive shell.
use std::{process::Command, time::Duration};
use terminal_engine::automation::{ExecuteOptions, execute};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut command = Command::new("printf");
    command.args(["%s\n", "hello from a PTY"]);
    let result = execute(command, {
        let mut options: ExecuteOptions = Default::default();
        options.timeout = Duration::from_secs(5);
        options.max_output_bytes = 4096;
        options
    })?;

    // Escape control characters instead of sending raw PTY output to our terminal.
    println!("output: {:?}", String::from_utf8_lossy(&result.output));
    if !result.success() {
        return Err(format!("command did not succeed: {:?}", result.status).into());
    }
    if result.truncated {
        return Err("command succeeded but exceeded the capture limit".into());
    }
    Ok(())
}
