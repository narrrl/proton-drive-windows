//! Signing in and out, as `pdfs login` and `pdfs logout` do on Linux. The
//! session goes to the system keyring: Credential Manager on Windows.

use std::io::Write as _;

use anyhow::{Context as _, Result};
use pdfs_core::auth;
use pdfs_core::config::AppDirs;

fn prompt_line(what: &str) -> std::io::Result<String> {
    print!("{what}: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

pub fn login(dirs: &AppDirs, server: Option<String>, username: Option<String>) -> Result<()> {
    let mut config = dirs.load_config();
    let server = match &server {
        Some(url) => pdfs_core::server::Server::parse(url)?,
        None => config.resolved_server()?,
    };
    if let Some(server) = &server {
        println!("Signing in to {server}");
        if server.is_plaintext() {
            eprintln!(
                "warning: {server} is plain http, so the session tokens cross the network \
                 unencrypted. Your files stay end-to-end encrypted, but anyone on the way \
                 can use the session. Put the server behind https."
            );
        }
    }
    let username = match username {
        Some(username) => username,
        None if server.is_some() => prompt_line("Email or username")?,
        None => prompt_line("Proton email")?,
    };
    let password = rpassword::prompt_password("Password: ").context("read password")?;
    let get_totp = || -> pdfs_core::Result<String> {
        prompt_line("2FA code").map_err(|e| pdfs_core::Error::Other(format!("read 2FA code: {e}")))
    };
    let get_mailbox = |attempt: u32| -> pdfs_core::Result<auth::Mailbox> {
        if attempt == 0 {
            eprintln!("This account has a separate mailbox password.");
        } else {
            eprintln!("That mailbox password did not unlock the account. Try again.");
        }
        let password = rpassword::prompt_password("Mailbox password: ")
            .map_err(|e| pdfs_core::Error::Other(format!("read mailbox password: {e}")))?;
        Ok(auth::Mailbox {
            password: zeroize::Zeroizing::new(password),
            remember: true,
        })
    };
    let get_hv = |hv: pdfs_core::proton_sdk::api::HumanVerification| {
        println!(
            "Proton is asking for a CAPTCHA before it will accept this sign-in.\n\
             Open this page in your browser and complete it:\n\n  {}\n",
            auth::browser_verification_url(&hv)
        );
        prompt_line("Press Enter once the page says you are verified")
            .map_err(|e| pdfs_core::Error::Other(format!("read verification answer: {e}")))?;
        Ok(auth::browser_verified(&hv))
    };
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(auth::login_interactive(
        server.as_ref(),
        &username,
        &password,
        get_totp,
        get_mailbox,
        get_hv,
    ))
    .context("login failed")?;

    let chosen = server.as_ref().map(|server| server.base_url().to_owned());
    if config.server_url != chosen {
        config.server_url = chosen;
        if let Err(e) = dirs.save_config(&config) {
            eprintln!("warning: signed in, but the server choice was not saved: {e}");
        }
    }
    println!("Logged in as {username}. Start pdfs-host to serve the Proton Drive folder.");
    Ok(())
}

pub fn logout() -> Result<()> {
    if auth::logout()? {
        println!("Logged out.");
    } else {
        println!("Not logged in.");
    }
    Ok(())
}
