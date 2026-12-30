use bollard::exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults};
use crossterm::{
    cursor,
    event::{Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::StreamExt;
use std::io;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use crate::docker::connection::DockerHost;

/// Runs an interactive shell session inside a container
/// This function takes over the terminal completely until the shell exits
pub async fn run_shell_session(
    host: &DockerHost,
    container_id: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let result = shell_session(host, container_id).await;

    // Restore the TUI's terminal on every exit path, a failed exec included
    let restored = (|| {
        terminal::disable_raw_mode()?;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            Clear(ClearType::All),
            cursor::Hide
        )?;
        terminal::enable_raw_mode()
    })();

    result?;
    Ok(restored?)
}

async fn shell_session(
    host: &DockerHost,
    container_id: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tracing::debug;

    debug!("Starting shell session for container: {}", container_id);

    // Leave alternate screen so shell output is visible and show cursor
    let mut stdout = io::stdout();
    execute!(stdout, LeaveAlternateScreen, cursor::Show)?;
    terminal::disable_raw_mode()?;

    // Print a message so user knows shell is starting
    println!();
    println!("Connecting to shell in container {container_id}...");
    println!("Press Ctrl+D to exit");
    println!();

    // Get terminal size
    let (cols, rows) = terminal::size()?;

    // Create exec instance with /bin/sh (most containers have this)
    let exec_config = CreateExecOptions {
        cmd: Some(vec![
            "sh",
            "-c",
            "command -v bash >/dev/null 2>&1 && exec bash || exec sh",
        ]),
        attach_stdin: Some(true),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(true),
        env: Some(vec!["TERM=xterm-256color"]),
        ..Default::default()
    };

    let exec_instance = host
        .docker
        .create_exec(container_id, exec_config)
        .await
        .map_err(|e| format!("Failed to create exec: {e}"))?;

    let exec_id = exec_instance.id;
    debug!("Created exec instance: {}", exec_id);

    // Start the exec session
    let start_config = StartExecOptions {
        detach: false,
        tty: true,
        ..Default::default()
    };

    debug!("Starting exec session...");
    let started = std::time::Instant::now();
    let exec_result = host
        .docker
        .start_exec(&exec_id, Some(start_config))
        .await
        .map_err(|e| format!("Failed to start exec: {e}"))?;

    debug!("Exec started, handling attached session");

    // Resize the TTY to match terminal size (after exec starts)
    let resize_options = ResizeExecOptions {
        height: rows,
        width: cols,
    };
    let _ = host.docker.resize_exec(&exec_id, resize_options).await;

    // Handle the attached session
    match exec_result {
        StartExecResults::Attached {
            mut output,
            mut input,
        } => {
            debug!("Got attached session with input/output streams");
            // Enable raw mode for the shell session
            terminal::enable_raw_mode()?;

            // Create channel for input events from blocking thread
            let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(32);

            // Spawn blocking thread for crossterm event reading
            let input_handle = std::thread::spawn(move || {
                loop {
                    // 100ms poll timeout - human input doesn't need 1ms responsiveness
                    if crossterm::event::poll(std::time::Duration::from_millis(100))
                        .unwrap_or(false)
                    {
                        match crossterm::event::read() {
                            Ok(event) => {
                                if input_tx.blocking_send(InputEvent::Event(event)).is_err() {
                                    break; // Channel closed, exit thread
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    // Check if we should shutdown (channel closed)
                    if input_tx.is_closed() {
                        break;
                    }
                }
            });

            // Spawn async task to read from container and write to stdout
            let (shutdown_tx, mut shutdown_rx) = mpsc::channel::<()>(1);
            let output_handle = tokio::spawn(async move {
                let mut stdout = tokio::io::stdout();
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.recv() => break,
                        result = output.next() => {
                            match result {
                                Some(Ok(output)) => {
                                    let bytes = output.into_bytes();
                                    if stdout.write_all(&bytes).await.is_err() {
                                        break;
                                    }
                                    if stdout.flush().await.is_err() {
                                        break;
                                    }
                                }
                                Some(Err(_)) | None => break,
                            }
                        }
                    }
                }
            });

            // Main async loop to process input events and send to container
            let exec_id_clone = exec_id.clone();
            let docker_clone = host.docker.clone();
            loop {
                tokio::select! {
                    biased;
                    // Check if output task finished (shell exited)
                    _ = async {
                        while !output_handle.is_finished() {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    } => {
                        break;
                    }
                    // Process input events from the blocking thread
                    event = input_rx.recv() => {
                        match event {
                            Some(InputEvent::Event(Event::Key(key_event))) => {
                                let Some(bytes) = key_to_bytes(key_event) else {
                                    continue;
                                };

                                if input.write_all(&bytes).await.is_err() {
                                    break;
                                }
                                if input.flush().await.is_err() {
                                    break;
                                }
                            }
                            Some(InputEvent::Event(Event::Resize(cols, rows))) => {
                                let resize_options = ResizeExecOptions {
                                    height: rows,
                                    width: cols,
                                };
                                let _ = docker_clone.resize_exec(&exec_id_clone, resize_options).await;
                            }
                            Some(InputEvent::Event(_)) => {}
                            None => break, // Input channel closed
                        }
                    }
                }
            }

            // Signal output task to shutdown and wait for completion
            let _ = shutdown_tx.send(()).await;
            let _ = output_handle.await;

            // Input thread will exit when channel is dropped
            drop(input_rx);
            let _ = input_handle.join();
        }
        StartExecResults::Detached => {
            return Err("Exec started in detached mode unexpectedly".into());
        }
    }

    // 126/127 right away: the container has no usable shell (e.g. a distroless
    // image), and the runtime's message was already printed as output. A real
    // session can also end with 127 (a missing command, then `exit`), but not
    // within a second of starting
    let exit_code = host
        .docker
        .inspect_exec(&exec_id)
        .await
        .ok()
        .and_then(|exec| exec.exit_code);
    let no_shell = matches!(exit_code, Some(126 | 127))
        && started.elapsed() < std::time::Duration::from_secs(1);

    if no_shell {
        return Err("No shell found in the container".into());
    }
    Ok(())
}

/// Input events from the blocking crossterm thread
enum InputEvent {
    Event(Event),
}

/// Convert a key event to bytes to send to the container, as xterm encodes it
fn key_to_bytes(key_event: KeyEvent) -> Option<Vec<u8>> {
    use KeyCode::*;

    let modifiers = key_event.modifiers;
    // xterm's modifier parameter: 1 for none, plus one bit per key
    let modifier = 1
        + u8::from(modifiers.contains(KeyModifiers::SHIFT))
        + 2 * u8::from(modifiers.contains(KeyModifiers::ALT))
        + 4 * u8::from(modifiers.contains(KeyModifiers::CONTROL));
    // Arrows, Home, End and F1-F4 end in a letter, the others in a number and `~`
    let letter = |prefix: &str, end: char| match modifier {
        1 => format!("\x1b{prefix}{end}").into_bytes(),
        _ => format!("\x1b[1;{modifier}{end}").into_bytes(),
    };
    let tilde = |number: u8| match modifier {
        1 => format!("\x1b[{number}~").into_bytes(),
        _ => format!("\x1b[{number};{modifier}~").into_bytes(),
    };

    let bytes = match key_event.code {
        // Ctrl+\ ] ^ _ send bytes 0x1c-0x1f, which crossterm reports as Ctrl+4 to Ctrl+7
        Char(c @ '4'..='7') if modifiers.contains(KeyModifiers::CONTROL) => {
            vec![c as u8 - b'4' + 0x1c]
        }
        Char(c) if modifiers.contains(KeyModifiers::CONTROL) => vec![(c as u8) & 0x1f],
        Char(c) => c.to_string().into_bytes(),
        Enter => vec![b'\r'],
        Backspace => vec![0x7f],
        Tab => vec![b'\t'],
        BackTab => return Some(b"\x1b[Z".to_vec()),
        Esc => return Some(vec![0x1b]),
        Up => return Some(letter("[", 'A')),
        Down => return Some(letter("[", 'B')),
        Right => return Some(letter("[", 'C')),
        Left => return Some(letter("[", 'D')),
        Home => return Some(letter("[", 'H')),
        End => return Some(letter("[", 'F')),
        Insert => return Some(tilde(2)),
        Delete => return Some(tilde(3)),
        PageUp => return Some(tilde(5)),
        PageDown => return Some(tilde(6)),
        F(n @ 1..=4) => return Some(letter("O", (b'P' + n - 1) as char)),
        F(n @ 5..=12) => {
            return Some(tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n) - 5]));
        }
        _ => return None,
    };

    // Alt+key is Esc, then the key
    Some(if modifiers.contains(KeyModifiers::ALT) {
        [&[0x1b], bytes.as_slice()].concat()
    } else {
        bytes
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_reach_the_shell_as_xterm_sends_them() {
        let sent = |code, modifiers| key_to_bytes(KeyEvent::new(code, modifiers)).unwrap();
        let (none, alt, ctrl) = (KeyModifiers::NONE, KeyModifiers::ALT, KeyModifiers::CONTROL);

        assert_eq!(sent(KeyCode::Char('é'), none), "é".as_bytes());
        assert_eq!(sent(KeyCode::Char('c'), ctrl), [3]);
        assert_eq!(sent(KeyCode::Char('d'), ctrl), [4]);
        assert_eq!(sent(KeyCode::Char(' '), ctrl), [0]);
        assert_eq!(sent(KeyCode::Char('7'), ctrl), [0x1f]); // Ctrl+_
        assert_eq!(sent(KeyCode::Char('b'), alt), b"\x1bb");
        assert_eq!(sent(KeyCode::Backspace, alt), b"\x1b\x7f");
        assert_eq!(sent(KeyCode::BackTab, KeyModifiers::SHIFT), b"\x1b[Z");
        assert_eq!(sent(KeyCode::Left, none), b"\x1b[D");
        assert_eq!(sent(KeyCode::Left, ctrl), b"\x1b[1;5D");
        assert_eq!(sent(KeyCode::PageUp, none), b"\x1b[5~");
        assert_eq!(sent(KeyCode::F(1), none), b"\x1bOP");
        assert_eq!(sent(KeyCode::F(12), none), b"\x1b[24~");
    }
}
