//! Signing in and out, as `pdfs login` and `pdfs logout` do on Linux. The
//! session goes to the system keyring: Credential Manager on Windows.

use std::io::Write as _;

use anyhow::{Context as _, Result};
use pdfs_core::auth::{self, Mailbox};
use pdfs_core::config::AppDirs;
use pdfs_core::server::Server;
use zeroize::Zeroizing;

fn prompt_line(what: &str) -> std::io::Result<String> {
    print!("{what}: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// What a sign-in may ask on the way. Each is asked only when the account or
/// Proton needs it, and an `Err` gives the sign-in up.
pub trait Ask {
    fn totp(&self) -> pdfs_core::Result<String>;
    /// The mailbox password; `attempt` counts earlier wrong answers.
    fn mailbox(&self, attempt: u32) -> pdfs_core::Result<Mailbox>;
    /// Have the user solve the CAPTCHA at `url` in their browser.
    fn captcha(&self, url: &str) -> pdfs_core::Result<()>;
}

/// Sign in, keep the session, and remember the server for the next start.
pub fn sign_in(
    dirs: &AppDirs,
    server: Option<&Server>,
    username: &str,
    password: &str,
    ask: &impl Ask,
) -> pdfs_core::Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(auth::login_interactive(
        server,
        username,
        password,
        || ask.totp(),
        |attempt| ask.mailbox(attempt),
        |hv| {
            ask.captcha(&auth::browser_verification_url(&hv))?;
            Ok(auth::browser_verified(&hv))
        },
    ))?;
    let chosen = server.map(|server| server.base_url().to_owned());
    let mut config = dirs.load_config();
    if config.server_url != chosen {
        config.server_url = chosen;
        if let Err(error) = dirs.save_config(&config) {
            tracing::warn!(%error, "signed in, but the server choice was not saved");
        }
    }
    Ok(())
}

/// Asks on the console.
struct Console;

impl Ask for Console {
    fn totp(&self) -> pdfs_core::Result<String> {
        prompt_line("2FA code").map_err(|e| pdfs_core::Error::Other(format!("read 2FA code: {e}")))
    }

    fn mailbox(&self, attempt: u32) -> pdfs_core::Result<Mailbox> {
        if attempt == 0 {
            eprintln!("This account has a separate mailbox password.");
        } else {
            eprintln!("That mailbox password did not unlock the account. Try again.");
        }
        let password = rpassword::prompt_password("Mailbox password: ")
            .map_err(|e| pdfs_core::Error::Other(format!("read mailbox password: {e}")))?;
        Ok(Mailbox {
            password: Zeroizing::new(password),
            remember: true,
        })
    }

    fn captcha(&self, url: &str) -> pdfs_core::Result<()> {
        println!(
            "Proton is asking for a CAPTCHA before it will accept this sign-in.\n\
             Open this page in your browser and complete it:\n\n  {url}\n"
        );
        prompt_line("Press Enter once the page says you are verified")
            .map_err(|e| pdfs_core::Error::Other(format!("read verification answer: {e}")))?;
        Ok(())
    }
}

pub fn login(dirs: &AppDirs, server: Option<String>, username: Option<String>) -> Result<()> {
    let server = match &server {
        Some(url) => Server::parse(url)?,
        None => dirs.load_config().resolved_server()?,
    };
    if let Some(server) = &server {
        println!("Signing in to {server}");
        if server.is_plaintext() {
            eprintln!("warning: {}", plaintext_warning(server));
        }
    }
    let username = match username {
        Some(username) => username,
        None if server.is_some() => prompt_line("Email or username")?,
        None => prompt_line("Proton email")?,
    };
    let password =
        Zeroizing::new(rpassword::prompt_password("Password: ").context("read password")?);
    sign_in(dirs, server.as_ref(), &username, &password, &Console).context("login failed")?;
    println!("Logged in as {username}.");
    crate::start_host();
    Ok(())
}

/// What a sign-in over plain http gives away.
pub fn plaintext_warning(server: &Server) -> String {
    format!(
        "{server} is plain http, so the session tokens cross the network unencrypted. Your files \
         stay end-to-end encrypted, but anyone on the way can use the session. Put the server \
         behind https."
    )
}

pub fn logout() -> Result<()> {
    if auth::logout()? {
        println!("Logged out.");
    } else {
        println!("Not logged in.");
    }
    Ok(())
}
