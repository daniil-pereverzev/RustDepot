//! Interactive CLI authorization for the importer's Telegram user client
//! (feature `importer-telegram`).
//!
//! Run as `rustdepot import-auth` (add `--logout` to delete the session).
//! The flow happens entirely in the terminal — codes and 2FA passwords are
//! NEVER requested through the bot chat, the 2FA password is never stored,
//! and nothing secret is printed or logged. A dedicated Telegram account for
//! the importer is strongly recommended (see docs/importer.md).

use std::io::Write;
use std::sync::Arc;

use grammers_client::{Client, SenderPool, SignInError};

use crate::config::Config;
use crate::error::{AppError, Result};
use crate::modules::importer::sources::session::{FileSession, session_path};
use crate::modules::importer::sources::telegram::map_invocation_error;

const MAX_ATTEMPTS: u32 = 3;

/// Entry point for the `import-auth` subcommand.
pub async fn run(config: &Config, logout: bool) -> Result<()> {
    let path = session_path(&config.data_dir);
    if logout {
        return run_logout(config, &path).await;
    }

    let api_id = config.telegram_api_id.ok_or_else(|| {
        AppError::Config(
            "TELEGRAM_API_ID is required for import-auth (from my.telegram.org)".into(),
        )
    })?;
    let api_hash = config.telegram_api_hash.clone().ok_or_else(|| {
        AppError::Config(
            "TELEGRAM_API_HASH is required for import-auth (from my.telegram.org)".into(),
        )
    })?;

    let (session, _existed) = FileSession::open(path.clone())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let pool = SenderPool::new(session.clone(), api_id);
    let SenderPool { runner, handle, .. } = pool;
    let client = Client::new(handle);
    let runner_handle = tokio::spawn(runner.run());

    let result = auth_flow(&client, &session, &api_hash, &path).await;

    runner_handle.abort();
    result
}

async fn auth_flow(
    client: &Client,
    session: &Arc<FileSession>,
    api_hash: &str,
    path: &std::path::Path,
) -> Result<()> {
    if client
        .is_authorized()
        .await
        .map_err(|e| AppError::Internal(map_invocation_error(e).to_string()))?
    {
        print_account(client).await?;
        println!("\nAlready authorized. Session file: {}", path.display());
        return Ok(());
    }

    println!("Telegram importer authorization");
    println!("Use a DEDICATED Telegram account for the importer (recommended).");
    println!("The session file will be stored at: {}", path.display());
    println!("Keep it secret: it grants full access to this account.\n");

    let phone = prompt("Phone number (international format, e.g. +1234567890): ")?;
    let token = client
        .request_login_code(phone.trim(), api_hash)
        .await
        .map_err(map_invocation_error)
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let mut attempts = 0u32;
    loop {
        let code = prompt("Login code from Telegram: ")?;
        match client.sign_in(&token, code.trim()).await {
            Ok(_) => break,
            Err(SignInError::PasswordRequired(password_token)) => {
                let hint = password_token.hint().unwrap_or("").to_string();
                let mut token = password_token;
                let mut password_attempts = 0u32;
                loop {
                    let password = prompt_password(&hint)?;
                    match client.check_password(token, password.trim()).await {
                        Ok(_) => break,
                        Err(SignInError::InvalidPassword(next_token)) => {
                            password_attempts += 1;
                            if password_attempts >= MAX_ATTEMPTS {
                                return Err(AppError::Validation(
                                    "too many invalid 2FA password attempts".into(),
                                ));
                            }
                            eprintln!("Invalid password, try again.");
                            token = next_token;
                        }
                        Err(err) => {
                            return Err(AppError::Internal(format!("2FA failed: {err}")));
                        }
                    }
                }
                break;
            }
            Err(SignInError::InvalidCode) => {
                attempts += 1;
                if attempts >= MAX_ATTEMPTS {
                    return Err(AppError::Validation(
                        "too many invalid code attempts".into(),
                    ));
                }
                eprintln!("Invalid code, try again.");
            }
            Err(err) => return Err(AppError::Internal(format!("sign-in failed: {err}"))),
        }
    }

    session
        .flush()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    print_account(client).await?;
    println!("\nAuthorized successfully.");
    println!("Session saved to: {}", path.display());
    println!("Next steps: set TELEGRAM_API_ID/TELEGRAM_API_HASH in the bot environment");
    println!("and enable the Importer module in the admin panel (Modules section).");
    Ok(())
}

async fn print_account(client: &Client) -> Result<()> {
    let user = client
        .get_me()
        .await
        .map_err(map_invocation_error)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let name = [user.first_name(), user.last_name()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    println!(
        "Authorized account: {} (id {}, phone {})",
        name,
        user.id().bare_id_unchecked(),
        user.phone().unwrap_or("unknown")
    );
    Ok(())
}

/// Log out of the importer's Telegram account and remove the local session.
///
/// Semantics: the server-side session is terminated through `auth.logOut`
/// when the stored credentials still allow it (best effort — a revoked key
/// or offline host must not prevent the local logout), and the session file
/// is then deleted. NOTE: stop the bot (or disable the Importer module)
/// before logging out — a running process holds the session in memory and
/// would re-persist the file on its next flush.
async fn run_logout(config: &Config, path: &std::path::Path) -> Result<()> {
    // sign_out only needs the api id; the auth key lives in the session file.
    if let Some(api_id) = config.telegram_api_id
        && path.exists()
    {
        let (session, _existed) = FileSession::open(path.to_path_buf())
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let pool = SenderPool::new(session.clone(), api_id);
        let SenderPool { runner, handle, .. } = pool;
        let client = Client::new(handle);
        let runner_handle = tokio::spawn(runner.run());
        // Best effort: terminate the server-side session so it no longer
        // appears among the account's active sessions.
        match client.sign_out().await {
            Ok(_) => println!("Telegram server-side session terminated (auth.logOut)."),
            Err(err) => {
                eprintln!(
                    "warning: server-side logout failed ({}); removing the local session anyway",
                    map_invocation_error(err)
                );
            }
        }
        runner_handle.abort();
        let _ = session.flush();
    }
    match std::fs::remove_file(path) {
        Ok(()) => println!("Session file removed: {}", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            println!("No session file at {}", path.display());
        }
        Err(err) => return Err(AppError::Internal(format!("cannot remove session: {err}"))),
    }
    println!("Note: stop the bot (or disable the Importer module) before logging out;");
    println!("a running process would re-persist the session file on its next flush.");
    Ok(())
}

/// Read one line from stdin (blocking read moved off the async executor).
fn prompt(message: &str) -> Result<String> {
    print!("{message}");
    std::io::stdout()
        .flush()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let read = std::thread::spawn(move || {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map(|_| line)
            .map_err(|e| e.to_string())
    });
    read.join()
        .map_err(|_| AppError::Internal("input thread panicked".into()))?
        .map_err(AppError::Internal)
}

/// Read a 2FA password with terminal echo disabled. The password is used
/// once for `check_password` and never stored or logged.
fn prompt_password(hint: &str) -> Result<String> {
    if hint.is_empty() {
        eprint!("2FA password: ");
    } else {
        eprint!("2FA password (hint: {hint}): ");
    }
    std::io::stderr()
        .flush()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let read = std::thread::spawn(|| rpassword::read_password().map_err(|e| e.to_string()));
    read.join()
        .map_err(|_| AppError::Internal("input thread panicked".into()))?
        .map_err(AppError::Internal)
}
