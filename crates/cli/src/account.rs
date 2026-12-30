//! `scrollrack account …` and `scrollrack sync`

use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rusqlite::Connection;
use scrollrack_core::sync::account::{self, Conflict};
use scrollrack_core::sync::client::{SERVER_ENV, default_server, device_name};
use scrollrack_core::sync::protocol::{Device, ErrorCode, VerifyResponse};
use scrollrack_core::sync::{
    self, ApiError, Client, CollectionChoice, Error, TokenStore, engine, sign_in, sign_out,
};
use scrollrack_core::{decks, friends};

use crate::common::date;

/// Times to ask for the code before giving up.
const CODE_TRIES: usize = 3;

#[derive(Subcommand)]
pub enum AccountCommand {
    /// Sign in with a code sent by email. The first time creates the account.
    Login(LoginArgs),
    /// Sign this device out. Decks and collection stay on it.
    Logout,
    /// Show who is signed in, and when it last synced.
    Status,
    /// List the devices signed in to your account.
    Devices {
        /// Sign this one out (its id, or an unambiguous start of it).
        #[arg(long, value_name = "ID")]
        remove: Option<String>,
    },
    /// Save everything the server keeps for your account, as JSON.
    Export {
        /// Where to write it (default: standard output).
        #[arg(long, short, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Delete your account and everything the server keeps for it. Every
    /// device is signed out; decks and collection stay on them.
    Delete {
        /// Your email address, to confirm without being asked.
        #[arg(long, value_name = "EMAIL")]
        confirm: Option<String>,
    },
}

#[derive(Args)]
pub struct LoginArgs {
    /// Your email address (default: asks for it).
    #[arg(long)]
    email: Option<String>,
    /// The account server (default: $SCROLLRACK_SERVER).
    #[arg(long, value_name = "URL")]
    server: Option<String>,
    /// If this device and the account both have a collection, add them up.
    /// Cards that are in both will count twice.
    #[arg(long, group = "collection")]
    combine: bool,
    /// If this device and the account both have a collection, keep the
    /// account's and drop this device's.
    #[arg(long, group = "collection")]
    use_account: bool,
}

impl LoginArgs {
    fn choice(&self) -> Option<CollectionChoice> {
        if self.combine {
            Some(CollectionChoice::Combine)
        } else if self.use_account {
            Some(CollectionChoice::UseAccount)
        } else {
            None
        }
    }
}

pub fn run(conn: &Connection, tokens: &TokenStore, cmd: &AccountCommand) -> Result<()> {
    match cmd {
        AccountCommand::Login(args) => login(conn, tokens, args),
        AccountCommand::Logout => {
            let Some(link) = account::current(conn)? else {
                println!("not signed in");
                return Ok(());
            };
            sign_out(conn, tokens)?;
            println!(
                "signed out of {}; your decks and collection are still on this device",
                link.email
            );
            Ok(())
        }
        AccountCommand::Status => status(conn, tokens),
        AccountCommand::Devices { remove: None } => {
            list_devices(&connect(conn, tokens)?.devices()?);
            Ok(())
        }
        AccountCommand::Devices { remove: Some(id) } => remove_device(conn, tokens, id),
        AccountCommand::Export { output } => export(conn, tokens, output.as_deref()),
        AccountCommand::Delete { confirm } => delete(conn, tokens, confirm.as_deref()),
    }
}

fn export(conn: &Connection, tokens: &TokenStore, output: Option<&std::path::Path>) -> Result<()> {
    let export = sync::export_account(conn, tokens).map_err(explain)?;
    let json = serde_json::to_string_pretty(&export)? + "\n";
    match output {
        Some(path) => {
            std::fs::write(path, json).with_context(|| format!("writing {}", path.display()))?;
            eprintln!(
                "saved {} decks and {} collection entries to {}",
                export.decks.len(),
                export.collection.len(),
                path.display()
            );
        }
        None => std::io::stdout().write_all(json.as_bytes())?,
    }
    Ok(())
}

fn delete(conn: &Connection, tokens: &TokenStore, confirm: Option<&str>) -> Result<()> {
    let link = account::current(conn)?.ok_or_else(|| explain(Error::SignedOut))?;
    let typed = match confirm {
        Some(email) => email.to_string(),
        None => {
            eprintln!(
                "This deletes the account {} and everything the server keeps for it, on \
                 every device. Decks and collection stay on the devices themselves. It can't \
                 be undone; `scrollrack account export` saves a copy first.",
                link.email
            );
            ask("Type your email address to delete it: ")?.unwrap_or_default()
        }
    };
    if !typed.trim().eq_ignore_ascii_case(&link.email) {
        bail!("that isn't {}; nothing was deleted", link.email);
    }
    sync::delete_account(conn, tokens, &link).map_err(explain)?;
    println!(
        "deleted the account {}; your decks and collection are still on this device",
        link.email
    );
    Ok(())
}

/// `scrollrack sync`
pub fn sync(conn: &Connection, tokens: &TokenStore) -> Result<()> {
    let outcome = sync::sync_account(conn, tokens).map_err(explain)?;
    println!(
        "synced: {} changes sent, {} rows received",
        outcome.sent, outcome.received
    );
    // A public deck's views, likes and comments come with the friends. They
    // can wait: the sync is done.
    if decks::list_decks(conn)?.iter().any(|d| d.deck.public)
        && let Err(e) = friends::refresh_account(conn, tokens)
    {
        eprintln!("warning: couldn't get the views and likes of your public decks: {e}");
    }
    Ok(())
}

pub(crate) fn connect(conn: &Connection, tokens: &TokenStore) -> Result<Client> {
    sync::connect(conn, tokens).map_err(explain)
}

pub(crate) fn explain(e: Error) -> anyhow::Error {
    match e {
        Error::SignedOut => anyhow::anyhow!("not signed in; see `scrollrack account login`"),
        e => e.into(),
    }
}

fn login(conn: &Connection, tokens: &TokenStore, args: &LoginArgs) -> Result<()> {
    if let Some(link) = account::current(conn)? {
        // Unless that is over: the token is lost, or the device was signed
        // out from another one.
        let over = match sync::connect(conn, tokens) {
            Ok(client) => is_signed_out(client.account()),
            Err(Error::SignedOut) => true,
            Err(e) => return Err(e.into()),
        };
        if !over {
            bail!(
                "already signed in as {}; `scrollrack account logout` first to use another account",
                link.email
            );
        }
        sign_out(conn, tokens)?;
    }
    let Some(server) = args.server.clone().or_else(default_server) else {
        bail!("no account server to sign in to; pass --server URL or set {SERVER_ENV}");
    };
    let client = Client::new(&server)?;
    let email = match &args.email {
        Some(email) => email.clone(),
        None => ask("Email: ")?.context("no email address given; pass --email")?,
    };
    client.request_code(&email)?;
    eprintln!("a sign-in code is on its way to {}", email.trim());

    let verified = verify(&client, &email)?;
    let backup = match link(conn, tokens, &client, &verified, args.choice()) {
        Ok(backup) => backup,
        Err(e) => {
            // Don't leave a device on the account that nobody can use.
            if let Err(e) = client.with_token(verified.token).logout() {
                eprintln!("warning: this device may still be listed on the account: {e}");
            }
            return Err(e);
        }
    };
    println!("signed in as {}", verified.account.email);
    if let Some(path) = backup {
        println!("your data from before is kept in {}", path.display());
    }
    sync(conn, tokens).context("signed in, but the first sync failed; run `scrollrack sync` later")
}

fn is_signed_out<T>(result: Result<T, ApiError>) -> bool {
    result.is_err_and(|e| e.code() == Some(ErrorCode::Unauthorized))
}

fn verify(client: &Client, email: &str) -> Result<VerifyResponse> {
    let mut tries = 0;
    loop {
        let code = ask("Code: ")?.context("no code given")?;
        tries += 1;
        match client.verify_code(email, &code, &device_name()) {
            Err(e) if e.code() == Some(ErrorCode::InvalidCode) && tries < CODE_TRIES => {
                eprintln!("{e}");
            }
            result => return Ok(result?),
        }
    }
}

/// Settle what happens to the collection, then tie the database to the
/// account.
fn link(
    conn: &Connection,
    tokens: &TokenStore,
    client: &Client,
    verified: &VerifyResponse,
    choice: Option<CollectionChoice>,
) -> Result<Option<PathBuf>> {
    let choice = match account::needs_choice(conn, &verified.account)? {
        // Whatever the flags say: dropping this device's collection for an
        // account without one would only lose it.
        None => CollectionChoice::Combine,
        Some(conflict) => match choice {
            Some(choice) => choice,
            None => ask_choice(conflict)?,
        },
    };
    Ok(sign_in(conn, tokens, client, verified, choice)?.1)
}

fn ask_choice(conflict: Conflict) -> Result<CollectionChoice> {
    let Conflict {
        local_copies,
        account_copies,
    } = conflict;
    let both = format!(
        "this device has a collection of {local_copies} cards, and the account one of \
         {account_copies}"
    );
    if !std::io::stdin().is_terminal() {
        bail!(
            "{both}; pass --combine to add them up (cards in both count twice) or --use-account \
             to drop this device's. You are not signed in"
        );
    }
    eprintln!(
        "\n{both}.\n\n\
         \x20 combine  add them up. If they are the same cards, you will have each twice!\n\
         \x20 account  keep the account's {account_copies} and drop this device's {local_copies}\n\
         \x20 cancel   don't sign in\n\n\
         Decks are kept from both, and this device's data is backed up first.\n"
    );
    loop {
        match ask("combine, account or cancel? ")?.as_deref() {
            Some("combine") => return Ok(CollectionChoice::Combine),
            Some("account") => return Ok(CollectionChoice::UseAccount),
            Some("cancel") | None => bail!("not signed in"),
            Some(_) => {}
        }
    }
}

/// A line from the user, or from a pipe; `None` at its end. The question goes
/// to stderr, as it isn't output.
fn ask(question: &str) -> Result<Option<String>> {
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    let read = std::io::stdin()
        .read_line(&mut line)
        .context("reading stdin")?;
    if !std::io::stdin().is_terminal() {
        // Nobody pressed Enter on the question's line.
        eprintln!();
    }
    Ok((read > 0).then(|| line.trim().to_string()))
}

fn status(conn: &Connection, tokens: &TokenStore) -> Result<()> {
    let Some(link) = account::current(conn)? else {
        println!("not signed in");
        return Ok(());
    };
    println!("signed in as {} on {}", link.email, link.server_url);
    if let Some(username) = friends::snapshot(conn)?.and_then(|s| s.profile.username) {
        println!("username {username}");
    }
    match link.last_synced_at {
        Some(at) => println!("last synced {}", time(at)),
        None => println!("never synced"),
    }
    if engine::has_local_changes(conn)? {
        println!("there are changes to send; run `scrollrack sync`");
    }
    match connect(conn, tokens).and_then(|client| Ok(client.account()?)) {
        Ok(account) => println!(
            "the account has {} decks and {} cards in its collection",
            account.decks, account.collection_copies
        ),
        // The rest is still worth knowing offline.
        Err(e) => println!("the account can't be checked: {e:#}"),
    }
    Ok(())
}

fn list_devices(devices: &[Device]) {
    for d in devices {
        println!(
            "{}  {:<30} last used {}{}",
            d.id,
            d.name,
            time(d.last_used_at),
            if d.current { "  (this device)" } else { "" }
        );
    }
}

fn remove_device(conn: &Connection, tokens: &TokenStore, id: &str) -> Result<()> {
    let client = connect(conn, tokens)?;
    let devices = client.devices()?;
    let id = id.trim().to_ascii_lowercase();
    let matching: Vec<&Device> = devices.iter().filter(|d| d.id.starts_with(&id)).collect();
    let device = match matching.as_slice() {
        _ if id.is_empty() => bail!("no device given"),
        [] => bail!("no device with id {id}"),
        [device] => device,
        _ => bail!("{} devices have an id starting with {id}", matching.len()),
    };
    if device.current {
        sign_out(conn, tokens)?;
        println!("signed out of this device");
    } else {
        client.remove_device(&device.id)?;
        println!("signed out {}", device.name);
    }
    Ok(())
}

/// `YYYY-MM-DD HH:MM UTC`
pub(crate) fn time(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000).rem_euclid(24 * 60);
    format!("{} {:02}:{:02} UTC", date(ms), minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_readable() {
        assert_eq!(time(0), "1970-01-01 00:00 UTC");
        assert_eq!(time(1_700_000_000_000), "2023-11-14 22:13 UTC");
    }
}
